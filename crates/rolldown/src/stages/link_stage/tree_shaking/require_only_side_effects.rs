//! The `require()` rule removes a statement whose only side effect is to run required modules. A
//! `require()` call also sets the time of the first run of a module, so this step keeps the rule
//! only where the removal runs no module at all.
//! See internal-docs/commonjs-require-tracking/implementation.md.

use oxc_index::IndexVec;
use rolldown_common::{
  ImportRecordIdx, Module, ModuleIdx, StmtInfoMeta, side_effects::DeterminedSideEffects,
};

use crate::stages::link_stage::LinkStage;

/// The modules with an import record that resolves to a module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Importers {
  None,
  /// One module, and the number of its records that resolve to the module.
  One(ModuleIdx, usize),
  /// Two or more modules. An entry also gets this value, because it runs without a record.
  Many,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owned {
  Unknown,
  InProgress,
  Yes,
  No,
}

impl LinkStage<'_> {
  /// Removes `RequireOnlySideEffect` from a statement when other code can run a module that the
  /// statement runs.
  ///
  /// When rolldown removes a marked statement, each required module runs at its next `require()`
  /// call, not at the removed one. A module with no side effects can still read a value that
  /// changes in between, for example `typeof window`, a live binding or the exports of a module of
  /// a cycle. Thus a statement keeps its mark only when the statement holds every import record of
  /// each required module, and each module that a required module reaches has one importer module.
  /// Then no other code can run these modules, and the removal runs none of them.
  ///
  /// The module verdict does not count a marked statement, so the module of an unmarked statement
  /// gets its side effect back. This step runs before `determine_side_effects`, and it also changes
  /// the scan-time verdict that `recompute_analyzed_side_effects` starts from.
  pub(in crate::stages::link_stage) fn unmark_require_calls_of_shared_modules(&mut self) {
    if !(self.options.treeshake.is_some() && self.options.treeshake.commonjs()) {
      return;
    }
    let marked = self
      .stmt_infos
      .iter_enumerated()
      .flat_map(|(module_idx, stmt_infos)| {
        stmt_infos.infos.iter_enumerated().filter_map(move |(stmt_info_idx, stmt_info)| {
          stmt_info
            .meta
            .contains(StmtInfoMeta::RequireOnlySideEffect)
            .then_some((module_idx, stmt_info_idx))
        })
      })
      .collect::<Vec<_>>();
    if marked.is_empty() {
      return;
    }

    let modules = &self.module_table.modules;
    let mut importers = oxc_index::index_vec![Importers::None; modules.len()];
    for module in modules {
      let importer_idx = module.idx();
      for record in module.import_records() {
        let Some(importee_idx) = record.resolved_module else { continue };
        importers[importee_idx] = match importers[importee_idx] {
          Importers::None => Importers::One(importer_idx, 1),
          Importers::One(idx, count) if idx == importer_idx => Importers::One(idx, count + 1),
          Importers::One(..) | Importers::Many => Importers::Many,
        };
      }
    }
    for &entry_idx in self.entries.keys() {
      importers[entry_idx] = Importers::Many;
    }

    let mut owned = oxc_index::index_vec![Owned::Unknown; modules.len()];
    let unmarked = marked
      .into_iter()
      .filter(|&(module_idx, stmt_info_idx)| {
        let module_records = modules[module_idx].import_records();
        let stmt_records = &self.stmt_infos[module_idx].infos[stmt_info_idx].import_records;
        let resolved = |rec_idx: &ImportRecordIdx| module_records[*rec_idx].resolved_module;
        let runs_only_owned_modules = stmt_records.iter().all(|rec_idx| {
          let Some(importee_idx) = resolved(rec_idx) else { return false };
          let count = stmt_records.iter().filter(|rec| resolved(rec) == Some(importee_idx)).count();
          importers[importee_idx] == Importers::One(module_idx, count)
            && modules[importee_idx].import_records().iter().all(|record| {
              record
                .resolved_module
                .is_none_or(|idx| is_owned(modules, &importers, &mut owned, idx))
            })
        });
        !runs_only_owned_modules
      })
      .collect::<Vec<_>>();

    for (module_idx, stmt_info_idx) in unmarked {
      let stmt_info = self.stmt_infos[module_idx].get_mut(stmt_info_idx);
      stmt_info.meta.remove(StmtInfoMeta::RequireOnlySideEffect);
      if stmt_info.has_side_effect_for_module_verdict()
        && let Module::Normal(module) = &mut self.module_table[module_idx]
        && matches!(module.side_effects, DeterminedSideEffects::Analyzed(false))
      {
        module.side_effects = DeterminedSideEffects::Analyzed(true);
        self.scan_time_side_effects[module_idx].side_effects = module.side_effects;
      }
    }
  }
}

/// Whether no code outside the graph below the module's one importer module can run the module:
/// it has one importer module, and each module that it imports is owned. A module of a cycle is
/// never owned.
fn is_owned(
  modules: &IndexVec<ModuleIdx, Module>,
  importers: &IndexVec<ModuleIdx, Importers>,
  owned: &mut IndexVec<ModuleIdx, Owned>,
  start: ModuleIdx,
) -> bool {
  // Each frame holds a module and the position of its next import record. The walk does not
  // recurse, because a chain of `require()` calls can be long.
  let mut stack: Vec<(ModuleIdx, usize)> = Vec::new();
  let mut next = Some(start);
  loop {
    if let Some(module_idx) = next.take() {
      match owned[module_idx] {
        Owned::Yes => {}
        Owned::Unknown if matches!(importers[module_idx], Importers::One(..)) => {
          owned[module_idx] = Owned::InProgress;
          stack.push((module_idx, 0));
        }
        // A module in progress is on a cycle.
        Owned::Unknown | Owned::InProgress | Owned::No => {
          owned[module_idx] = Owned::No;
          for (idx, _) in stack.drain(..) {
            owned[idx] = Owned::No;
          }
          return false;
        }
      }
    }
    let Some((module_idx, position)) = stack.last_mut() else {
      return owned[start] == Owned::Yes;
    };
    if let Some(record) =
      modules[*module_idx].import_records().get(ImportRecordIdx::from_usize(*position))
    {
      *position += 1;
      next = record.resolved_module;
    } else {
      owned[*module_idx] = Owned::Yes;
      stack.pop();
    }
  }
}
