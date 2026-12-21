use std::{path::Path, sync::Arc};

use arcstr::ArcStr;
use itertools::Itertools;
use oxc_index::IndexVec;
use rolldown_common::{
  BarrelState, EcmaModuleAstUsage, GetLocalDbMut, ImporterRecord, Module, ModuleId, ModuleIdx,
  ModuleSideEffectsOverrides, ResolvedId, StableModuleId,
};
use rolldown_error::BuildResult;
use rolldown_plugin::PluginDriver;
use rolldown_utils::{
  IndexBitSet,
  rayon::{IntoParallelRefIterator, ParallelIterator},
};
use rustc_hash::{FxHashMap, FxHashSet};
use sugar_path::SugarPath;

use crate::{
  SharedOptions,
  module_loader::{
    module_loader::VisitState, module_side_effects_overrides::apply_module_side_effects_overrides,
  },
  stages::scan_stage::{NormalizedScanStageOutput, ScanStageOutput},
};

#[derive(Default, Debug)]
pub struct ScanStageCache {
  snapshot: Option<NormalizedScanStageOutput>,
  pub barrel_state: BarrelState,
  pub module_id_to_idx: FxHashMap<ModuleId, VisitState>,
  pub importers: IndexVec<ModuleIdx, Vec<ImporterRecord>>,
  /// Modules whose `importers` records were mutated by a partial scan.
  /// [`Self::merge`] re-derives their materialized importer sets, which the
  /// scan does only for re-scanned modules.
  pub modules_with_changed_importers: FxHashSet<ModuleIdx>,
  /// Files of an aborted (and reverted) partial scan; the next partial scan
  /// retries them, so their errors keep surfacing until the files are fixed.
  /// Only files the graph still needs are queued; see
  /// [`ModuleLoader::revert_partial_scan`](crate::module_loader::module_loader::ModuleLoader).
  pub pending_rescans: Vec<ResolvedId>,
  /// Files of a build that failed after its scan had updated the cache, in `buildEnd` for example;
  /// every build fetches them again until one gets through its scan, so the error keeps surfacing
  /// until the files are fixed. A file deleted since then is dropped instead. HMR updates leave them
  /// queued: they do not run `buildEnd`. Only files the graph still needs are queued; see
  /// [`Self::still_needed`].
  pub pending_build_rescans: Vec<ResolvedId>,
  /// Modules that a scan fetches again when an import reaches them: each file that a failed build
  /// did not queue because no entry reaches it, and the modules above it (see
  /// [`Self::still_needed`]). Their code in the graph can be older than their files. They stay
  /// `VisitState::Invalidate`, and [`Self::merge`] removes the ones that a scan fetched.
  pub fetch_when_reached: FxHashSet<ModuleIdx>,
  /// Files that a delete removed, as `to_slash` paths, until an event brings them back. Their
  /// modules stay in the graph with their last code, so this set tells which modules are gone.
  /// See [`Self::is_deleted_module`].
  pub deleted_paths: FxHashSet<String>,
  pub user_defined_entry: FxHashSet<ModuleId>,
  /// Common directory of the entries of the last full scan, configured and emitted. A partial scan
  /// does not see every entry, so the path externals it adds render relative to this directory.
  pub user_defined_entry_common_dir: Option<Arc<Path>>,
  // Usage: Map file path emitted by watcher to corresponding module index
  pub module_idx_by_abs_path: FxHashMap<ArcStr, ModuleIdx>,
  // Usage: Map module stable id injected to client code to corresponding module index
  pub module_idx_by_stable_id: FxHashMap<StableModuleId, ModuleIdx>,
}

impl ScanStageCache {
  #[inline]
  pub fn set_snapshot(&mut self, cache: NormalizedScanStageOutput) {
    self.build_module_index_maps(&cache);
    self.snapshot = Some(cache);
  }

  /// # Panic
  /// - if the snapshot is unset
  pub fn get_snapshot_mut(&mut self) -> &mut NormalizedScanStageOutput {
    self.snapshot.as_mut().unwrap()
  }

  /// Useful when workarounding rustc borrow rules
  pub fn take_snapshot(&mut self) -> Option<NormalizedScanStageOutput> {
    self.snapshot.take()
  }

  pub async fn apply_module_side_effects_overrides(
    &mut self,
    options: &SharedOptions,
    overrides: &ModuleSideEffectsOverrides,
  ) -> BuildResult<()> {
    if let Some(mut snapshot) = self.take_snapshot() {
      // `apply_module_side_effects_overrides` mutates `snapshot` in place; restore it on every
      // outcome. Bailing with `?` would drop it, leaving `self.snapshot == None`
      // and panicking the next HMR cycle's `get_snapshot()`. A partially-updated
      // snapshot is recoverable; a missing one is not.
      // See internal-docs/bundler-data-lifecycle/implementation.md ("Cache integrity on a failed build").
      let result = apply_module_side_effects_overrides(options, overrides, &mut snapshot).await;
      self.set_snapshot(snapshot);
      result?;
    }
    Ok(())
  }

  /// # Panic
  /// - if the snapshot is unset
  pub fn get_snapshot(&self) -> &NormalizedScanStageOutput {
    self.snapshot.as_ref().unwrap()
  }

  /// Non-panicking variant of [`Self::get_snapshot`].
  pub fn snapshot(&self) -> Option<&NormalizedScanStageOutput> {
    self.snapshot.as_ref()
  }

  /// Between builds the cache is either empty (no snapshot: only a full scan
  /// is possible) or a valid graph any partial scan can build on. A failed
  /// partial scan keeps the latter true by reverting its mutations
  /// (`ModuleLoader::revert_partial_scan`).
  pub fn has_snapshot(&self) -> bool {
    self.snapshot.is_some()
  }

  /// Re-derives the `importers` edge list (one record per resolved import
  /// record, keyed by the imported module) from the snapshot. Restores the
  /// pre-scan list up to slot order; consumers treat slots as sets.
  ///
  /// # Panic
  /// - if the snapshot is unset
  pub fn derive_importers_from_snapshot(&self) -> IndexVec<ModuleIdx, Vec<ImporterRecord>> {
    let snapshot = self.get_snapshot();
    let mut importers = IndexVec::from_vec(
      std::iter::repeat_with(Vec::new).take(snapshot.module_table.modules.len()).collect(),
    );
    for module in &snapshot.module_table.modules {
      let Some(module) = module.as_normal() else {
        continue;
      };
      for record in &module.ecma_view.import_records {
        if let Some(dep_idx) = record.resolved_module {
          importers[dep_idx].push(ImporterRecord {
            importer_path: module.id.clone(),
            importer_idx: module.idx,
            kind: record.kind,
          });
        }
      }
    }
    importers
  }

  /// Splits `resolved_ids`, the files of a failed build, by what the next builds do with them.
  /// The first list holds the files to fetch again: configured entries, and the files that an
  /// entry still reaches on `importers`, the freshest edge state. A broken file that no entry
  /// reaches must not fail every later build; a fresh build of the same tree would succeed without
  /// it. A deleted file is not fetched again either (see [`Self::is_deleted_module`]).
  ///
  /// The second list holds the files that no entry reaches, except deleted ones, and every module
  /// above them on `importers`. None of them is reached. Pass it to
  /// [`Self::mark_fetch_when_reached`], so that adding an import back fetches the chain down to
  /// the broken file, and its error comes back.
  /// See internal-docs/bundler-data-lifecycle/implementation.md ("Files that no entry reaches").
  ///
  /// # Panic
  /// - if the snapshot is unset
  pub fn still_needed(
    &self,
    importers: &IndexVec<ModuleIdx, Vec<ImporterRecord>>,
    resolved_ids: Vec<ResolvedId>,
  ) -> (Vec<ResolvedId>, Vec<ModuleIdx>) {
    let mut reached = None;
    let mut dropped = Vec::new();
    let needed = resolved_ids
      .into_iter()
      .filter(|resolved_id| {
        if self.user_defined_entry.contains(&resolved_id.id) {
          return true;
        }
        if self.is_deleted_id(resolved_id.id.as_str()) {
          return false;
        }
        let Some(state) = self.module_id_to_idx.get(&resolved_id.id) else {
          return false;
        };
        let idx = state.idx();
        let reached = reached.get_or_insert_with(|| self.reached_from_entries(importers));
        if idx.index() < importers.len() && reached.has_bit(idx) {
          return true;
        }
        dropped.push(idx);
        false
      })
      .collect();
    let mut unreached = FxHashSet::default();
    let mut stack = dropped;
    while let Some(idx) = stack.pop() {
      if unreached.insert(idx) {
        let records = importers.get(idx).into_iter().flatten();
        stack.extend(records.map(|record| record.importer_idx));
      }
    }
    (needed, unreached.into_iter().collect())
  }

  /// The modules that an entry, configured or emitted, or the runtime reaches through the imports
  /// on `importers`.
  ///
  /// # Panic
  /// - if the snapshot is unset
  fn reached_from_entries(
    &self,
    importers: &IndexVec<ModuleIdx, Vec<ImporterRecord>>,
  ) -> IndexBitSet<ModuleIdx> {
    let snapshot = self.get_snapshot();
    let mut imports: IndexVec<ModuleIdx, Vec<ModuleIdx>> =
      IndexVec::from_vec(vec![Vec::new(); importers.len()]);
    for (idx, records) in importers.iter_enumerated() {
      for record in records {
        if let Some(imports) = imports.get_mut(record.importer_idx) {
          imports.push(idx);
        }
      }
    }
    let mut stack = snapshot.user_defined_entry_modules.iter().copied().collect_vec();
    stack.push(snapshot.runtime.id());
    let mut reached = IndexBitSet::new(importers.len());
    while let Some(idx) = stack.pop() {
      if idx.index() < importers.len() && reached.set_bit(idx) {
        stack.extend_from_slice(&imports[idx]);
      }
    }
    reached
  }

  /// Adds `modules` to [`Self::fetch_when_reached`], and marks every module there
  /// `VisitState::Invalidate`. A failed scan sets the ones it fetched back to `Seen`, so its revert
  /// calls this too. A deleted module is left out: an event fetches it when its file comes back.
  ///
  /// # Panic
  /// - if the snapshot is unset
  pub fn mark_fetch_when_reached(&mut self, modules: Vec<ModuleIdx>) {
    let table = &self.get_snapshot().module_table.modules;
    let modules = modules
      .into_iter()
      .filter(|idx| {
        table
          .get(*idx)
          .and_then(Module::as_normal)
          .is_some_and(|module| !self.is_deleted_module(&module.id))
      })
      .collect_vec();
    self.fetch_when_reached.extend(modules);
    // The field, not `get_snapshot`, so that `module_id_to_idx` can be borrowed mutably.
    let table = &self.snapshot.as_ref().unwrap().module_table.modules;
    for idx in &self.fetch_when_reached {
      if let Some(state) = self.module_id_to_idx.get_mut(table[*idx].id()) {
        *state = VisitState::Invalidate(*idx);
      }
    }
  }

  /// Whether updates and rebuilds skip the module `id`, because a delete removed its file: the
  /// module is the file's own module, or the file's path plus a query or a fragment, such as its
  /// `?query` variants (`dep.js?split`) and the lazy proxies of both. A configured entry does not
  /// count: the config still needs it, so a scan fetches it and reports the missing file. A lazy
  /// compile still scans a deleted proxy, to report the missing file.
  /// See internal-docs/dev-engine/implementation.md ("Delete handling").
  pub fn is_deleted_module(&self, id: &ModuleId) -> bool {
    self.is_deleted_id(id.as_str()) && !self.user_defined_entry.contains(id)
  }

  /// Adds to `live` every module that imports the deleted module `idx`, directly or through other
  /// deleted modules. These are the modules to fetch in place of a deleted one: one that still
  /// imports the deleted file reports the missing file. `walked` holds the deleted modules that
  /// were walked already.
  ///
  /// # Panic
  /// - if the snapshot is unset
  pub fn add_live_importers_of_deleted(
    &self,
    idx: ModuleIdx,
    walked: &mut FxHashSet<ModuleIdx>,
    live: &mut impl Extend<ModuleIdx>,
  ) {
    let modules = &self.get_snapshot().module_table.modules;
    let mut stack = vec![idx];
    while let Some(deleted_idx) = stack.pop() {
      if !walked.insert(deleted_idx) {
        continue;
      }
      for importer in self.importers.get(deleted_idx).into_iter().flatten() {
        let importer_deleted = modules
          .get(importer.importer_idx)
          .and_then(Module::as_normal)
          .is_some_and(|module| self.is_deleted_module(&module.id));
        if importer_deleted {
          stack.push(importer.importer_idx);
        } else {
          live.extend([importer.importer_idx]);
        }
      }
    }
  }

  /// Whether `id` is a path in [`Self::deleted_paths`], or such a path plus a suffix that starts
  /// at a `?` or a `#`. A path can itself hold `?` or `#` (`/my#app/dep.js`), so every cut point
  /// is tried.
  fn is_deleted_id(&self, id: &str) -> bool {
    if self.deleted_paths.is_empty() {
      return false;
    }
    let id = id.to_slash();
    self.deleted_paths.contains(id.as_ref())
      || id.match_indices(['?', '#']).any(|(cut, _)| self.deleted_paths.contains(&id[..cut]))
  }

  pub fn merge(
    &mut self,
    mut scan_stage_output: ScanStageOutput,
    plugin_driver: &PluginDriver,
  ) -> BuildResult<()> {
    fn module_has_tla(module: &Module) -> bool {
      module.as_normal().is_some_and(|normal_module| {
        normal_module.ast_usage.contains(EcmaModuleAstUsage::TopLevelAwait)
      })
    }

    let Some(ref mut cache) = self.snapshot else {
      self.snapshot = Some(
        scan_stage_output.try_into().map_err(|e: &'static str| vec![anyhow::anyhow!(e).into()])?,
      );
      return Ok(());
    };
    let modules = match scan_stage_output.module_table {
      rolldown_common::HybridIndexVec::IndexVec(_index_vec) => {
        unreachable!()
      }
      rolldown_common::HybridIndexVec::Map(map) => {
        let mut modules = map.into_iter().collect_vec();
        modules.sort_unstable_by_key(|(k, _)| *k);
        modules
      }
    };
    // A rebuild can add the first module that preserves JSX.
    if scan_stage_output.symbol_ref_db.has_module_preserve_jsx() {
      cache.symbol_ref_db.set_has_module_preserve_jsx();
    }
    let rescanned_module_idxs = modules.iter().map(|(idx, _)| *idx).collect::<FxHashSet<_>>();
    self.fetch_when_reached.retain(|idx| !rescanned_module_idxs.contains(idx));
    // merge module_table, index_ast_scope, index_ecma_ast
    for (new_idx, new_module) in modules {
      let idx = self.module_id_to_idx[new_module.id()].idx();

      // Update `module_idx_by_abs_path`
      if let rolldown_common::Module::Normal(normal_module) = &new_module {
        self
          .module_idx_by_abs_path
          .insert(ArcStr::from(normal_module.id.as_arc_str().to_slash()), normal_module.idx);
      }
      // Update `module_idx_by_stable_id`
      self.module_idx_by_stable_id.insert(new_module.stable_id().clone(), new_module.idx());

      let incoming_tla_span = scan_stage_output.tla_keyword_span_map.get(&new_idx).copied();

      if new_idx.index() >= cache.module_table.modules.len() {
        let new_module_idx = ModuleIdx::from_usize(cache.module_table.modules.len());

        if module_has_tla(&new_module) {
          cache.tla_module_count += 1;
        }
        if let Some(span) = incoming_tla_span {
          cache.tla_keyword_span_map.insert(new_module_idx, span);
        }
        cache.symbol_ref_db.store_local_db(
          new_module_idx,
          std::mem::take(scan_stage_output.symbol_ref_db.local_db_mut(new_idx)),
        );
        cache.module_table.modules.push(new_module);
        cache.index_ecma_ast.push(scan_stage_output.index_ecma_ast.get_mut(new_idx).take());
        cache.stmt_infos.push(std::mem::replace(
          scan_stage_output.stmt_infos.get_mut(new_idx),
          rolldown_common::StmtInfos::new(),
        ));
        continue;
      }
      let old_has_tla = module_has_tla(&cache.module_table[idx]);
      let new_has_tla = module_has_tla(&new_module);
      if old_has_tla && !new_has_tla {
        debug_assert!(
          cache.tla_module_count > 0,
          "tla_module_count underflow: decrement called when count is already 0"
        );
        cache.tla_module_count -= 1;
      } else if !old_has_tla && new_has_tla {
        cache.tla_module_count += 1;
      }
      match incoming_tla_span {
        Some(span) => {
          cache.tla_keyword_span_map.insert(idx, span);
        }
        None => {
          cache.tla_keyword_span_map.remove(&idx);
        }
      }
      cache.module_table[idx] = new_module;
      cache.index_ecma_ast[idx] = scan_stage_output.index_ecma_ast.get_mut(new_idx).take();
      cache.stmt_infos[idx] = std::mem::replace(
        scan_stage_output.stmt_infos.get_mut(new_idx),
        rolldown_common::StmtInfos::new(),
      );
      std::mem::swap(
        cache.symbol_ref_db.local_db_mut(idx),
        scan_stage_output.symbol_ref_db.local_db_mut(new_idx),
      );
    }

    // The scan rebuilds the materialized importer sets only for the modules
    // it re-scanned. Re-derive them for cached modules whose incoming edges
    // changed. See internal-docs/cache/implementation.md.
    let modules_with_changed_importers = std::mem::take(&mut self.modules_with_changed_importers);
    for idx in &modules_with_changed_importers {
      // The idx may belong to a module from a scan that failed before merging.
      let Some(module) = cache.module_table.modules.get_mut(*idx).and_then(Module::as_normal_mut)
      else {
        continue;
      };
      module.ecma_view.rebuild_importer_sets(&self.importers[*idx]);
    }

    // Deleted or retargeted imports have no incoming row, so clean every cached dynamic entry.
    // See internal-docs/cache/implementation.md (`ScanStageCache::merge` — the write path).
    cache.entry_points.retain_mut(|entry_point| {
      if !entry_point.kind.is_dynamic_import() {
        return true;
      }
      entry_point
        .related_stmt_infos
        .retain(|(importer_idx, _, _, _)| !rescanned_module_idxs.contains(importer_idx));
      !entry_point.related_stmt_infos.is_empty()
    });

    for entry_point in scan_stage_output.entry_points {
      let reference_ids = scan_stage_output.entry_point_to_reference_ids.remove(&entry_point);
      // Like the full scan, only dynamic entries of one module collapse into one row.
      let merged_entry_point = if let Some(old_entry_point) =
        cache.entry_points.iter_mut().find(|old_entry| {
          if entry_point.kind.is_dynamic_import() {
            old_entry.kind == entry_point.kind && old_entry.idx == entry_point.idx
          } else {
            **old_entry == entry_point
          }
        }) {
        old_entry_point.related_stmt_infos.extend(entry_point.related_stmt_infos);
        reference_ids.is_some().then(|| old_entry_point.clone())
      } else {
        let merged_entry_point = reference_ids.is_some().then(|| entry_point.clone());
        cache.entry_points.push(entry_point);
        merged_entry_point
      };
      if let (Some(merged_entry_point), Some(reference_ids)) = (merged_entry_point, reference_ids) {
        let cached_ids = cache.entry_point_to_reference_ids.entry(merged_entry_point).or_default();
        for reference_id in reference_ids {
          if !cached_ids.contains(&reference_id) {
            cached_ids.push(reference_id);
          }
        }
      }
    }
    cache
      .overrode_preserve_entry_signature_map
      .extend(std::mem::take(&mut scan_stage_output.overrode_preserve_entry_signature_map));

    // Update barrel module resolved import records
    let resolved_barrel_modules = std::mem::take(&mut self.barrel_state.resolved_barrel_modules);
    for (barrel_module_idx, resolved_imports) in resolved_barrel_modules {
      let barrel_module = &mut cache.module_table[barrel_module_idx];
      if let Module::Normal(normal_module) = barrel_module {
        resolved_imports.into_iter().for_each(|(rec_idx, new_idx)| {
          normal_module.import_records[rec_idx].resolved_module = Some(new_idx);
        });
      }
    }

    // Recompute user-defined entry modules for this build instead of monotonically extending.
    // `scan_stage_output.user_defined_entry_modules` only contains entries discovered in the
    // current scan (e.g. changed modules + emitted entries), so we additionally keep configured
    // root entries that remain valid in cache.
    let mut user_defined_entry_modules = scan_stage_output.user_defined_entry_modules;
    for user_defined_entry_id in &self.user_defined_entry {
      let Some(visit_state) = self.module_id_to_idx.get(user_defined_entry_id) else {
        continue;
      };
      let idx = visit_state.idx();
      if cache.module_table.modules.get(idx).is_some() {
        user_defined_entry_modules.insert(idx);
      }
    }
    // Entries emitted via `emitFile(type: 'chunk')` may not be re-discovered by a
    // partial scan. The HMR stage's partial scans bypass `ScanStage`, so `buildStart`
    // never runs there. `ScanStage` partial scans do run it, but a plugin may emit
    // from `resolveId`/`load`/`transform`/`moduleParsed`, and those only re-run for
    // re-scanned modules. Their rows persist in `entry_points`, so keep their
    // modules flagged as entries too.
    for entry in &cache.entry_points {
      if matches!(entry.kind, rolldown_common::EntryPointKind::EmittedUserDefined) {
        user_defined_entry_modules.insert(entry.idx);
      }
    }
    cache.user_defined_entry_modules = user_defined_entry_modules;

    // Keep the plugin-facing `ModuleInfo.importers` of those modules in
    // sync as well; the scan refreshes it only for re-scanned modules.
    for idx in modules_with_changed_importers {
      let Some(module) = cache.module_table.modules.get(idx).and_then(Module::as_normal) else {
        continue;
      };
      plugin_driver.set_module_info(
        &module.id,
        Arc::new(module.to_module_info(
          None,
          cache.user_defined_entry_modules.contains(&idx),
          plugin_driver.module_info_side_effects(&module.id),
        )),
      );
    }

    Ok(())
  }

  fn build_module_index_maps(&mut self, build_snapshot: &NormalizedScanStageOutput) {
    self.module_idx_by_abs_path.clear();
    self.module_idx_by_stable_id.clear();

    for module in &build_snapshot.module_table.modules {
      if let rolldown_common::Module::Normal(normal_module) = module {
        let filename = ArcStr::from(normal_module.id.as_arc_str().to_slash());
        let module_idx = normal_module.idx;
        self.module_idx_by_abs_path.insert(filename, module_idx);
      }
      self.module_idx_by_stable_id.insert(module.stable_id().clone(), module.idx());
    }
  }

  /// # Panic
  /// the function will panic if cache is unset
  pub fn create_output(&mut self) -> NormalizedScanStageOutput {
    let cache = self.snapshot.as_mut().unwrap();
    // Only clone the mutated part of symbol_ref_db
    let symbol_ref_db_partial = cache.symbol_ref_db.clone_without_scoping();
    let symbol_ref_db = std::mem::take(&mut cache.symbol_ref_db);
    cache.symbol_ref_db = symbol_ref_db_partial;

    NormalizedScanStageOutput {
      module_table: cache.module_table.clone(),
      index_ecma_ast: {
        let item = cache
          .index_ecma_ast
          .raw
          .par_iter()
          .map(|ast| ast.as_ref().map(rolldown_ecmascript::EcmaAst::clone_with_another_arena))
          .collect::<Vec<_>>();
        IndexVec::from_vec(item)
      },
      stmt_infos: cache.stmt_infos.clone(),

      // Since `AstScope` is immutable in following phase, move it to avoid clone
      entry_points: cache.entry_points.clone(),
      symbol_ref_db,
      runtime: cache.runtime.clone(),
      // TODO: cache warning
      warnings: vec![],
      overrode_preserve_entry_signature_map: cache.overrode_preserve_entry_signature_map.clone(),
      async_fallback_importers: Vec::new(),
      entry_point_to_reference_ids: cache.entry_point_to_reference_ids.clone(),
      flat_options: cache.flat_options,
      user_defined_entry_modules: cache.user_defined_entry_modules.clone(),
      tla_module_count: cache.tla_module_count,
      tla_keyword_span_map: cache.tla_keyword_span_map.clone(),
    }
  }
}
