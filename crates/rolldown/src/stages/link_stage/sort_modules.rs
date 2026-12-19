use std::{cell::LazyCell, iter};

use petgraph::{
  algo::dominators::simple_fast,
  graph::{DiGraph, NodeIndex},
};
use rolldown_common::{
  EcmaModuleAstUsage, EntryPointKind, ExportsKind, ImportKind, Module, ModuleIdx,
  ResolvedImportRecord, side_effects::DeterminedSideEffects,
};
use rolldown_error::{BuildDiagnostic, EventKindSwitcher};
use rolldown_utils::{IndexBitSet, node_builtin::is_node_like_builtin, rustc_hash::FxHashSetExt};
use rustc_hash::{FxHashMap, FxHashSet};

use super::LinkStage;

#[derive(PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Status {
  ToBeExecuted(ModuleIdx),
  WaitForExit(ModuleIdx),
}

impl LinkStage<'_> {
  /// Inline imports of modules evaluated before any user code can start an `import()` need
  /// only their namespace. See internal-docs/linking/module-execution-order/implementation.md.
  pub(super) fn eager_inline_import_targets(&self) -> IndexBitSet<ModuleIdx> {
    if !self.options.code_splitting.is_disabled()
      || self.options.is_strict_execution_order_enabled()
      || self.options.preserve_modules
      || self.options.experimental.is_import_defer_enabled()
      || self.tla_module_count != 0
      || !self.entries.values().flatten().any(|entry| entry.kind.is_dynamic_import())
    {
      return IndexBitSet::default();
    }
    let mut entries = self.entries.values().flatten().filter(|entry| entry.kind.is_user_defined());
    let Some(entry) = entries.next() else { return IndexBitSet::default() };
    if entries.next().is_some() {
      return IndexBitSet::default();
    }
    let mut eager = IndexBitSet::new(self.module_table.len());
    let mut seen = IndexBitSet::new(self.module_table.len());
    let mut pending = vec![Status::ToBeExecuted(entry.idx)];
    let mut can_start_import = false;
    'walk: while let Some(status) = pending.pop() {
      match status {
        Status::ToBeExecuted(idx) => {
          if !seen.set_bit(idx) {
            // A back edge can expose a hoisted function from a module still on the stack.
            can_start_import = true;
            continue;
          }
          let Some(module) = self.module_table[idx].as_normal() else { break };
          // A sideEffects:false path can disappear even if its dynamic import survives.
          if module.exports_kind == ExportsKind::CommonJs
            || matches!(module.side_effects, DeterminedSideEffects::UserDefined(false))
          {
            break;
          }
          pending.push(Status::WaitForExit(idx));
          for record in module.import_records.iter().rev() {
            match record.kind {
              ImportKind::Require => break 'walk,
              ImportKind::DynamicImport => can_start_import = true,
              ImportKind::Import if !record.is_source_phase() && !record.is_defer_phase() => {
                if let Some(dep) = record.resolved_module {
                  pending.push(Status::ToBeExecuted(dep));
                }
              }
              _ => {}
            }
          }
        }
        Status::WaitForExit(idx) => {
          let module = self.module_table[idx].as_normal().unwrap();
          // Earlier code could start an import before a later initializer throws. Its promise
          // must then observe the cached error even if evaluation of the entry aborted.
          if module.side_effects.has_side_effects() {
            if can_start_import {
              break;
            }
          } else if module.exports_kind == ExportsKind::Esm
            && !module.dynamic_importers_idx.is_empty()
          {
            eager.set_bit(idx);
          }
        }
      }
    }
    eager
  }

  /// Some notes about the module execution order:
  /// - We assume user-defined entries are always executed orderly.
  /// - Non-user-defined entries (dynamic-import and emitted entries) are canonicalized in `LinkStage::new` by sorting on `(entry.kind, module.id().as_str())` to ensure deterministic output, and walked in the order `entry_walk_order` returns.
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
  pub(super) fn sort_modules(&mut self, eager: &IndexBitSet<ModuleIdx>) {
    // The runtime module should always be the first module to be executed
    let mut execution_stack = self
      .entry_walk_order()
      .into_iter()
      .rev()
      .map(Status::ToBeExecuted)
      .chain(iter::once(Status::ToBeExecuted(self.runtime.id())))
      .collect::<Vec<_>>();

    let mut next_exec_order = 0;

    let mut executed_ids = FxHashSet::with_capacity(self.module_table.modules.len());
    let mut stack_indexes_of_executing_id = FxHashMap::default();

    let mut sorted_modules = Vec::with_capacity(self.module_table.modules.len());
    let mut circular_dependencies = FxHashSet::default();
    // The lowest stack index of an executing module that a visited module imports, and the
    // `exec_order` at the first such import. All modules that finish before that module are its
    // dependencies.
    let mut open_cycle: Option<(usize, u32)> = None;

    while let Some(status) = execution_stack.pop() {
      match status {
        Status::ToBeExecuted(id) => {
          if executed_ids.contains(&id) {
            // Try to check if there is a circular dependency
            if let Some(index) = stack_indexes_of_executing_id.get(&id).copied() {
              let (root, start) = open_cycle.unwrap_or((index, next_exec_order));
              open_cycle = Some((index.min(root), start));
              if self.options.checks.contains(EventKindSwitcher::CircularDependency) {
                // Executing
                let cycles = execution_stack[index..]
                  .iter()
                  .filter_map(|action| match action {
                    // Only modules with `Status::WaitForExit` are on the execution chain
                    Status::ToBeExecuted(_) => None,
                    Status::WaitForExit(id) => Some(*id),
                  })
                  .chain(iter::once(id))
                  .collect::<Box<[_]>>();
                circular_dependencies.insert(cycles);
              }
            }
            // It's already executed in other import chain, no need to execute again
          } else {
            executed_ids.insert(id);
            execution_stack.push(Status::WaitForExit(id));
            debug_assert!(
              !stack_indexes_of_executing_id.contains_key(&id),
              "A module should not be executing the same module twice"
            );
            stack_indexes_of_executing_id.insert(id, execution_stack.len() - 1);

            let records = self.module_table[id].import_records();
            let is_executed = |rec: &&ResolvedImportRecord| {
              // A dynamic edge must not move an eager target ahead of its static position.
              rec.kind.is_static()
                || (self.options.code_splitting.is_disabled()
                  && rec.kind.is_dynamic()
                  && !rec.resolved_module.is_some_and(|idx| eager.has_bit(idx)))
            };
            // Preserve request order for placement. The eager import walk separately determines
            // where to call the wrapper of a deferred target.
            // See internal-docs/import-defer/implementation.md.
            execution_stack.extend(
              records
                .iter()
                .filter(is_executed)
                .filter_map(|rec| rec.resolved_module)
                .rev()
                .map(Status::ToBeExecuted),
            );
          }
        }
        Status::WaitForExit(id) => {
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
          let index = stack_indexes_of_executing_id.remove(&id);
          debug_assert!(index.is_some());
          if let Some((root, start)) = open_cycle {
            self.reachable_since[id] = start;
            if index == Some(root) {
              open_cycle = None;
            }
          }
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
    debug_assert_eq!(
      self.sorted_modules.first().copied(),
      Some(self.runtime.id()),
      "runtime module should always be the first module in the sorted modules"
    );
  }

  /// The entries in the order `sort_modules` walks them: the order of `self.entries`, except that
  /// a dynamic-import or emitted entry `z` is walked just before a dynamic-import entry `x` when
  /// `x` statically imports `z`, directly or transitively, and every import path from an input or
  /// emitted entry to `x` goes through `z` (`z` dominates `x`). `z` then always runs before `x`,
  /// so the walk must enter a cycle they share from `z`, as the runtime does (#10863).
  ///
  /// `z` keeps its place when
  /// - an entry that `z` does not dominate statically imports, directly or transitively, a module
  ///   first walked from `x`, since that entry may load first, or
  /// - `z` or a module it statically imports uses top-level await or is an external module other
  ///   than a Node.js or Bun built-in, which might use it, since modules then run interleaved.
  fn entry_walk_order(&self) -> Vec<ModuleIdx> {
    let modules = &self.module_table.modules;
    let (mut order, rest): (Vec<_>, Vec<_>) = self.entries.keys().copied().partition(|idx| {
      self.entries[idx].iter().any(|entry| matches!(entry.kind, EntryPointKind::UserDefined))
    });
    if rest.len() < 2 {
      order.extend(rest);
      return order;
    }
    // Marks `idx` and what it statically imports, directly or transitively, in `reached`, and
    // returns the modules it marked.
    let static_reach = |idx: ModuleIdx, reached: &mut IndexBitSet<ModuleIdx>| {
      let mut marked = vec![];
      let mut stack = vec![idx];
      while let Some(idx) = stack.pop() {
        if reached.set_bit(idx) {
          marked.push(idx);
          let records = modules[idx].import_records().iter();
          stack.extend(
            records.filter(|rec| rec.kind.is_static()).filter_map(|rec| rec.resolved_module),
          );
        }
      }
      marked
    };
    let node = |idx: ModuleIdx| NodeIndex::new(idx.index());
    // Dominators in the import graph, rooted at the input and emitted entries, and the positions
    // a depth-first walk of the dominator tree gives each module and the modules it dominates:
    // `z` dominates `idx` when the start of `idx`'s range is in `z`'s range.
    let dominators = LazyCell::new(|| {
      let mut graph = DiGraph::<(), ()>::with_capacity(modules.len() + 1, 0);
      modules.iter().for_each(|_| _ = graph.add_node(()));
      let root = graph.add_node(());
      for module in modules {
        for dependency in module.import_records().iter().filter_map(|rec| rec.resolved_module) {
          graph.add_edge(node(module.idx()), node(dependency), ());
        }
      }
      for (&idx, entries) in &self.entries {
        if entries.iter().any(|entry| entry.kind.is_user_defined()) {
          graph.add_edge(root, node(idx), ());
        }
      }
      let dominators = simple_fast(&graph, root);
      let mut children = vec![vec![]; graph.node_count()];
      for n in graph.node_indices() {
        if let Some(parent) = dominators.immediate_dominator(n) {
          children[parent.index()].push(n);
        }
      }
      // A module the entries do not reach keeps `usize::MAX`, which is in no range.
      let mut ranges = vec![usize::MAX..usize::MAX; graph.node_count()];
      let mut position = 0;
      let mut stack = vec![(root, true)];
      while let Some((n, enter)) = stack.pop() {
        if enter {
          ranges[n.index()].start = position;
          position += 1;
          stack.push((n, false));
          stack.extend(children[n.index()].iter().map(|&child| (child, true)));
        } else {
          ranges[n.index()].end = position;
        }
      }
      (dominators, ranges)
    });
    let mut evaluated = IndexBitSet::new(modules.len());
    for &idx in &order {
      static_reach(idx, &mut evaluated);
    }
    for &x in &rest {
      // The modules first walked from `x`.
      let mut pending = static_reach(x, &mut evaluated);
      // Only an entry among them can be walked before `x`: build the dominator tree only then.
      if pending.iter().any(|&idx| idx != x && self.entries.contains_key(&idx)) {
        let (dominators, ranges) = &*dominators;
        let loaders = dominators.strict_dominators(node(x)).into_iter().flatten();
        // Outermost first, as they run.
        for z in loaders.collect::<Vec<_>>().into_iter().rev().map(|n| ModuleIdx::new(n.index())) {
          if !pending.contains(&z) {
            continue;
          }
          let mut importers = IndexBitSet::new(modules.len());
          let mut stack = pending.clone();
          while let Some(idx) = stack.pop() {
            // Importers of an external module are not followed: it imports no bundled module, so
            // an entry that shares only externals with `x` keeps the order of its bundled modules.
            if importers.set_bit(idx)
              && let Some(module) = modules[idx].as_normal()
            {
              stack.extend(module.importers_idx.iter().copied());
            }
          }
          let exclusive = rest.iter().all(|&entry| {
            !importers.has_bit(entry) || ranges[z.index()].contains(&ranges[entry.index()].start)
          });
          let mut loaded = IndexBitSet::new(modules.len());
          let ordered = static_reach(z, &mut loaded).into_iter().all(|idx| match &modules[idx] {
            Module::Normal(module) => !module.ast_usage.contains(EcmaModuleAstUsage::TopLevelAwait),
            // Any `node:` or `bun:` id is a built-in, and no built-in uses top-level await.
            Module::External(module) => is_node_like_builtin(&module.id),
          });
          if exclusive && ordered {
            order.push(z);
            pending.retain(|&idx| !loaded.has_bit(idx));
          }
        }
      }
      order.push(x);
    }
    order
  }
}
