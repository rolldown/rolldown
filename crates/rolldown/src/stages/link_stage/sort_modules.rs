use std::iter;

use rolldown_common::{ImportRecordIdx, Module, ModuleIdx, ResolvedImportRecord};
use rolldown_error::{BuildDiagnostic, EventKindSwitcher};
use rolldown_utils::{IndexBitSet, rustc_hash::FxHashSetExt};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{LinkStage, wrapping::DeadDynamicImportUnwrapState};

#[derive(PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Status {
  ToBeExecuted(ModuleIdx, bool),
  WaitForExit(ModuleIdx, bool),
}

impl LinkStage<'_> {
  /// Some notes about the module execution order:
  /// - We assume user-defined entries are always executed orderly.
  /// - Non-user-defined entries (dynamic-import and emitted entries) are canonicalized in `LinkStage::new` by sorting on `(entry.kind, module.id().as_str())` to ensure deterministic output.
  /// - `require(...)` is treated as implicit static `import`, which required modules are executed before the module that requires them.
  /// - Since import statements are hoisted, `require(...)` is always placed after static `import` statements.
  /// - Order of `require(...)` is determined by who shows up first while scanning ast. For such code
  ///
  /// ```js
  /// () => require('b')
  /// require('c')
  /// import 'a';
  /// ```
  ///
  /// The execution order is `a -> b -> c`.
  /// - We only ensure execution order is relative correct, which means imported/required modules are executed before the module that imports/require them.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn sort_modules(&mut self) {
    let track_dynamic_visits = self.can_unwrap_dead_dynamic_import_esm();
    let mut visited_via_dynamic = if track_dynamic_visits {
      IndexBitSet::new(self.module_table.modules.len())
    } else {
      IndexBitSet::default()
    };

    // The runtime module should always be the first module to be executed
    let mut execution_stack = self
      .entries
      .iter()
      .rev()
      .map(|(&module_idx, entries)| {
        let via_dynamic =
          track_dynamic_visits && !entries.iter().any(|entry| entry.kind.is_user_defined());
        Status::ToBeExecuted(module_idx, via_dynamic)
      })
      .chain(iter::once(Status::ToBeExecuted(self.runtime.id(), false)))
      .collect::<Vec<_>>();

    let mut next_exec_order = 0;
    let mut dynamic_depth = 0u32;

    let mut executed_ids = FxHashSet::with_capacity(self.module_table.modules.len());
    let mut stack_indexes_of_executing_id = FxHashMap::default();

    let mut sorted_modules = Vec::with_capacity(self.module_table.modules.len());
    let mut circular_dependencies = FxHashSet::default();

    while let Some(status) = execution_stack.pop() {
      match status {
        Status::ToBeExecuted(id, via_dynamic) => {
          if executed_ids.contains(&id) {
            if self.options.checks.contains(EventKindSwitcher::CircularDependency) {
              // Try to check if there is a circular dependency
              if let Some(index) = stack_indexes_of_executing_id.get(&id).copied() {
                // Executing
                let cycles = execution_stack[index..]
                  .iter()
                  .filter_map(|action| match action {
                    // Only modules with `Status::WaitForExit` are on the execution chain
                    Status::ToBeExecuted(_, _) => None,
                    Status::WaitForExit(id, _) => Some(*id),
                  })
                  .chain(iter::once(id))
                  .collect::<Box<[_]>>();
                circular_dependencies.insert(cycles);
              }
            }
            // It's already executed in other import chain, no need to execute again
          } else {
            executed_ids.insert(id);
            if track_dynamic_visits {
              if via_dynamic {
                dynamic_depth += 1;
              }
              if dynamic_depth > 0 {
                visited_via_dynamic.set_bit(id);
              }
            }
            execution_stack.push(Status::WaitForExit(id, via_dynamic));
            debug_assert!(
              !stack_indexes_of_executing_id.contains_key(&id),
              "A module should not be executing the same module twice"
            );
            stack_indexes_of_executing_id.insert(id, execution_stack.len() - 1);

            let records = self.module_table[id].import_records();
            let code_splitting_disabled = self.options.code_splitting.is_disabled();
            let is_executed = |rec: &&ResolvedImportRecord| {
              rec.kind.is_static() || (code_splitting_disabled && rec.kind.is_dynamic())
            };
            // Preserve request order for placement. The eager import walk separately determines
            // where to call the wrapper of a deferred target.
            // See internal-docs/import-defer/implementation.md.
            execution_stack.extend(
              records
                .iter()
                .filter(is_executed)
                .filter_map(|rec| {
                  rec
                    .resolved_module
                    .map(|resolved| (resolved, track_dynamic_visits && rec.kind.is_dynamic()))
                })
                .rev()
                .map(|(resolved, child_via_dynamic)| {
                  Status::ToBeExecuted(resolved, child_via_dynamic)
                }),
            );
          }
        }
        Status::WaitForExit(id, via_dynamic) => {
          if track_dynamic_visits && via_dynamic {
            dynamic_depth -= 1;
          }
          match &mut self.module_table[id] {
            Module::Normal(module) => {
              debug_assert_eq!(module.exec_order, u32::MAX);
              module.exec_order = next_exec_order;
              sorted_modules.push(id);
            }
            Module::External(module) => {
              debug_assert_eq!(module.exec_order, u32::MAX);
              module.exec_order = next_exec_order;
            }
          }
          next_exec_order += 1;
          debug_assert!(stack_indexes_of_executing_id.contains_key(&id));
          stack_indexes_of_executing_id.remove(&id);
        }
      }
    }

    if !circular_dependencies.is_empty() {
      for cycle in circular_dependencies {
        let paths = cycle
          .iter()
          .filter_map(|id| self.module_table[*id].as_normal().map(|module| module.id.to_string()))
          .collect::<Vec<_>>();
        self.diagnostics.push(BuildDiagnostic::circular_dependency(paths).with_severity_warning());
      }
    }

    self.sorted_modules = sorted_modules;
    if track_dynamic_visits {
      self.dead_dynamic_import_unwrap = Some(DeadDynamicImportUnwrapState {
        visited_via_dynamic_in_sort: visited_via_dynamic,
        ..Default::default()
      });
    }
    debug_assert_eq!(
      self.sorted_modules.first().copied(),
      Some(self.runtime.id()),
      "runtime module should always be the first module in the sorted modules"
    );
  }

  /// Recomputes `exec_order` and `sorted_modules` ignoring eliminated `DynamicImport` edges,
  /// called only when an included unwrapped ESM module was first visited via a dynamic edge in
  /// `sort_modules`.
  pub(in crate::stages::link_stage) fn resort_modules_ignoring_dead_dynamic_imports(
    &mut self,
    dead_dynamic_records: &FxHashSet<(ModuleIdx, ImportRecordIdx)>,
    extra_roots: &[ModuleIdx],
  ) {
    let module_count = self.module_table.modules.len();
    for module in &mut self.module_table.modules {
      match module {
        Module::Normal(m) => m.exec_order = u32::MAX,
        Module::External(m) => m.exec_order = u32::MAX,
      }
    }

    let mut execution_stack = Vec::with_capacity(self.entries.len() + extra_roots.len() + 1);
    for &module_idx in extra_roots.iter().rev() {
      execution_stack.push(Status::ToBeExecuted(module_idx, false));
    }
    for &module_idx in self.entries.keys().rev() {
      execution_stack.push(Status::ToBeExecuted(module_idx, false));
    }
    execution_stack.push(Status::ToBeExecuted(self.runtime.id(), false));

    let mut next_exec_order = 0u32;
    let mut executed_ids = IndexBitSet::new(module_count);
    let mut sorted_modules = Vec::with_capacity(module_count);

    while let Some(status) = execution_stack.pop() {
      match status {
        Status::ToBeExecuted(id, _) => {
          if !executed_ids.set_bit(id) {
            continue;
          }
          execution_stack.push(Status::WaitForExit(id, false));
          let records = self.module_table[id].import_records();
          execution_stack.extend(
            records
              .iter()
              .enumerate()
              .filter(|(rec_idx, rec)| {
                rec.kind.is_static()
                  || (rec.kind.is_dynamic()
                    && !dead_dynamic_records.contains(&(id, ImportRecordIdx::from_usize(*rec_idx))))
              })
              .filter_map(|(_, rec)| rec.resolved_module)
              .rev()
              .map(|resolved| Status::ToBeExecuted(resolved, false)),
          );
        }
        Status::WaitForExit(id, _) => {
          match &mut self.module_table[id] {
            Module::Normal(module) => {
              debug_assert_eq!(module.exec_order, u32::MAX);
              module.exec_order = next_exec_order;
              sorted_modules.push(id);
            }
            Module::External(module) => {
              debug_assert_eq!(module.exec_order, u32::MAX);
              module.exec_order = next_exec_order;
            }
          }
          next_exec_order += 1;
        }
      }
    }

    self.sorted_modules = sorted_modules;
    debug_assert_eq!(
      self.sorted_modules.first().copied(),
      Some(self.runtime.id()),
      "runtime module should always be the first module in the sorted modules"
    );
  }
}
