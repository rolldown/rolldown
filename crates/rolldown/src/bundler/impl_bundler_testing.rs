use std::collections::{BTreeMap, BTreeSet};

use arcstr::ArcStr;
use oxc::semantic::NodeId;
use rolldown_common::{EntryPoint, ImportRecordIdx, Module, ModuleIdx, ModuleTable, StmtInfoIdx};

use super::Bundler;

/// An entry point with module ids in place of indices, which differ between the two states.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct EntryKey {
  kind: String,
  module: String,
  name: Option<ArcStr>,
  file_name: Option<ArcStr>,
  related_stmt_infos: BTreeSet<(String, StmtInfoIdx, NodeId, ImportRecordIdx)>,
}

impl Bundler {
  /// Bytes in use in the arenas of the ASTs that the incremental cache holds.
  pub fn cached_ast_arena_bytes(&self) -> usize {
    let asts = &self.cache.get_snapshot().index_ecma_ast;
    asts.iter().flatten().map(|ast| ast.arena_used_bytes()).sum()
  }

  /// Asserts the incremental scan state matches what a fresh full build of
  /// the same inputs produced. Modules only present on the incremental side
  /// are allowed: removed modules currently stay in the state (issue #7416).
  /// Their outgoing importer records stay with them, so importer sets are
  /// compared ignoring importers that do not exist in the fresh build; a
  /// stale importer entry from a module the fresh build *does* have is still
  /// a divergence. Emitted entries also stay after their emit is gone, so
  /// entries, reference ids and `preserveSignature` are checked only for what
  /// the fresh build has.
  ///
  /// # Panics
  /// - if the states diverge, listing every difference
  pub fn assert_scan_state_parity_with(&self, fresh: &Bundler) {
    fn module_id_at(table: &ModuleTable, idx: ModuleIdx) -> String {
      table.modules.get(idx).map_or_else(|| format!("<unknown {idx:?}>"), |m| m.id().to_string())
    }

    if self.options().experimental.is_lazy_barrel_enabled() {
      // Lazy barrel loads import records on demand, so the loaded subset
      // depends on request history and legitimately differs per session.
      return;
    }

    let incremental_cache = &self.cache;
    let fresh_cache = &fresh.cache;
    assert!(
      incremental_cache.has_snapshot() && fresh_cache.has_snapshot(),
      "state parity needs both bundlers to have completed a build with incremental build enabled"
    );
    let incremental = incremental_cache.get_snapshot();
    let fresh_snapshot = fresh_cache.get_snapshot();

    let mut diffs = Vec::new();

    // Orphan modules keep their outgoing importer records (issue #7416);
    // importer entries pointing at modules unknown to the fresh build are
    // exactly those and get filtered out of the comparisons below.
    let fresh_module_ids = fresh_snapshot
      .module_table
      .modules
      .iter()
      .map(|module| module.id().to_string())
      .collect::<BTreeSet<_>>();

    for fresh_module in &fresh_snapshot.module_table.modules {
      let id = fresh_module.id();
      let Some(state) = incremental_cache.module_id_to_idx.get(id) else {
        diffs.push(format!("`{id}` is missing in the incremental state"));
        continue;
      };
      let Some(incremental_module) = incremental.module_table.modules.get(state.idx()) else {
        diffs.push(format!("`{id}` has an idx but no module in the incremental snapshot"));
        continue;
      };
      match (fresh_module, incremental_module) {
        (Module::Normal(fresh_module), Module::Normal(incremental_module)) => {
          let fresh_importers =
            fresh_module.importers.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
          let incremental_importers = incremental_module
            .importers
            .iter()
            .map(ToString::to_string)
            .filter(|importer| fresh_module_ids.contains(importer))
            .collect::<BTreeSet<_>>();
          if fresh_importers != incremental_importers {
            diffs.push(format!(
              "`{id}` importers differ: fresh {fresh_importers:?}, incremental {incremental_importers:?}"
            ));
          }

          let fresh_dynamic_importers =
            fresh_module.dynamic_importers.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
          let incremental_dynamic_importers = incremental_module
            .dynamic_importers
            .iter()
            .map(ToString::to_string)
            .filter(|importer| fresh_module_ids.contains(importer))
            .collect::<BTreeSet<_>>();
          if fresh_dynamic_importers != incremental_dynamic_importers {
            diffs.push(format!(
              "`{id}` dynamic importers differ: fresh {fresh_dynamic_importers:?}, incremental {incremental_dynamic_importers:?}"
            ));
          }

          let fresh_importer_ids = fresh_module
            .importers_idx
            .iter()
            .map(|idx| module_id_at(&fresh_snapshot.module_table, *idx))
            .collect::<BTreeSet<_>>();
          let incremental_importer_ids = incremental_module
            .importers_idx
            .iter()
            .map(|idx| module_id_at(&incremental.module_table, *idx))
            .filter(|importer| fresh_module_ids.contains(importer))
            .collect::<BTreeSet<_>>();
          if fresh_importer_ids != incremental_importer_ids {
            diffs.push(format!(
              "`{id}` importers_idx differ: fresh {fresh_importer_ids:?}, incremental {incremental_importer_ids:?}"
            ));
          }

          if fresh_module.import_records.len() == incremental_module.import_records.len() {
            for (index, (fresh_record, incremental_record)) in
              fresh_module.import_records.iter().zip(&incremental_module.import_records).enumerate()
            {
              let fresh_target = fresh_record
                .resolved_module
                .map(|idx| module_id_at(&fresh_snapshot.module_table, idx));
              let incremental_target = incremental_record
                .resolved_module
                .map(|idx| module_id_at(&incremental.module_table, idx));
              if fresh_record.kind != incremental_record.kind || fresh_target != incremental_target
              {
                diffs.push(format!(
                  "`{id}` import record {index} differs: fresh ({:?}, {fresh_target:?}), incremental ({:?}, {incremental_target:?})",
                  fresh_record.kind, incremental_record.kind
                ));
              }
            }
          } else {
            diffs.push(format!(
              "`{id}` import record count differs: fresh {}, incremental {}",
              fresh_module.import_records.len(),
              incremental_module.import_records.len()
            ));
          }
        }
        (Module::External(_), Module::External(_)) => {}
        _ => {
          diffs.push(format!("`{id}` module kind differs between fresh and incremental state"));
        }
      }
    }

    let entry_key = |table: &ModuleTable, entry: &EntryPoint| EntryKey {
      kind: format!("{:?}", entry.kind),
      module: module_id_at(table, entry.idx),
      name: entry.name.clone(),
      file_name: entry.file_name.clone(),
      related_stmt_infos: entry
        .related_stmt_infos
        .iter()
        .map(|&(importer, stmt_info_idx, node_id, rec_idx)| {
          (module_id_at(table, importer), stmt_info_idx, node_id, rec_idx)
        })
        .filter(|(importer, ..)| fresh_module_ids.contains(importer))
        .collect(),
    };

    let incremental_entries = incremental
      .entry_points
      .iter()
      .map(|entry| entry_key(&incremental.module_table, entry))
      .collect::<BTreeSet<_>>();
    for entry in &fresh_snapshot.entry_points {
      let entry = entry_key(&fresh_snapshot.module_table, entry);
      if !incremental_entries.contains(&entry) {
        diffs.push(format!("entry point {entry:?} is missing in the incremental state"));
      }
    }

    let incremental_reference_ids = incremental
      .entry_point_to_reference_ids
      .iter()
      .map(|(entry, ids)| (entry_key(&incremental.module_table, entry), ids))
      .collect::<BTreeMap<_, _>>();
    for (entry, ids) in &fresh_snapshot.entry_point_to_reference_ids {
      let entry = entry_key(&fresh_snapshot.module_table, entry);
      let incremental_ids = incremental_reference_ids.get(&entry);
      let missing = ids
        .iter()
        .filter(|id| !incremental_ids.is_some_and(|ids| ids.contains(id)))
        .collect::<Vec<_>>();
      if !missing.is_empty() {
        diffs.push(format!(
          "reference ids {missing:?} of entry point {entry:?} are missing in the incremental state"
        ));
      }
    }

    for (idx, signature) in &fresh_snapshot.overrode_preserve_entry_signature_map {
      let id = fresh_snapshot.module_table.modules[*idx].id();
      let incremental_signature = incremental_cache
        .module_id_to_idx
        .get(id)
        .and_then(|state| incremental.overrode_preserve_entry_signature_map.get(&state.idx()));
      if incremental_signature.map(std::mem::discriminant)
        != Some(std::mem::discriminant(signature))
      {
        diffs.push(format!(
          "`{id}` preserveSignature differs: fresh {signature:?}, incremental {incremental_signature:?}"
        ));
      }
    }

    assert!(
      diffs.is_empty(),
      "incremental scan state diverges from a fresh full build:\n{}",
      diffs.join("\n")
    );
  }
}
