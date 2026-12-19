use oxc::semantic::ScopeFlags;
use oxc_index::{IndexVec, index_vec};
use petgraph::{
  Direction::Incoming,
  algo::{
    dominators::{Dominators, simple_fast},
    kosaraju_scc,
  },
  graph::{DiGraph, NodeIndex},
  prelude::DiGraphMap,
  visit::EdgeRef as _,
};
use rolldown_common::{
  EcmaModuleAstUsage, EntryPointKind, ExportsKind, GetLocalDb, ImportKind, ImportRecordMeta,
  IndexModules, Module, ModuleIdx, NormalModule, NormalizedBundlerOptions, OutputFormat,
  ResolvedImportRecord, RuntimeHelper, RuntimeModuleBrief, Specifier, StmtInfo, StmtInfoIdx,
  StmtInfoMeta, StmtInfos, SymbolOrMemberExprRef, SymbolRef, SymbolRefDb, TaggedSymbolRef,
  WrapKind,
};
use rolldown_utils::IndexBitSet;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::smallvec;

use crate::types::linking_metadata::{
  DeferredCjsNamespace, LinkingMetadata, LinkingMetadataVec, SharedDeferredDeps,
  SharedDeferredEagerInit,
};

use super::LinkStage;

struct Context<'a> {
  pub visited_modules: &'a mut IndexBitSet<ModuleIdx>,
  pub linking_infos: &'a mut LinkingMetadataVec,
  pub modules: &'a IndexModules,
  pub runtime_idx: ModuleIdx,
}

fn wrap_module_recursively(ctx: &mut Context, target: ModuleIdx) {
  // Only consider `NormalModule`
  if !ctx.visited_modules.set_bit(target) {
    return;
  }

  let Module::Normal(module) = &ctx.modules[target] else {
    return;
  };

  if target == ctx.runtime_idx {
    // Runtime module should not be wrapped.
    // FIXME(hyf0): Currently, only hmr situation will fall into this branch, we should find a better way to handle this.
    return;
  }

  if matches!(ctx.linking_infos[target].wrap_kind(), WrapKind::None) {
    let new_wrap_kind = match module.exports_kind {
      ExportsKind::Esm | ExportsKind::None => WrapKind::Esm,
      ExportsKind::CommonJs => WrapKind::Cjs,
    };
    ctx.linking_infos[target].set_wrap_kind(new_wrap_kind);
  }

  module.import_records.iter().for_each(|rec| {
    let Some(module_idx) = rec.state.resolved_module else { return };
    wrap_module_recursively(ctx, module_idx);
  });
}

/// Marks CommonJS and external modules reached through `export *`, and every module that
/// re-exports one of them through a chain of `export *`, cycles included, as having dynamic
/// exports.
fn determine_has_dynamic_exports(modules: &IndexModules, linking_infos: &mut LinkingMetadataVec) {
  let mut star_importers: FxHashMap<ModuleIdx, Vec<ModuleIdx>> = FxHashMap::default();
  let mut queue = vec![];
  let mut mark = |idx: ModuleIdx, queue: &mut Vec<ModuleIdx>| {
    if !linking_infos[idx].has_dynamic_exports {
      linking_infos[idx].has_dynamic_exports = true;
      queue.push(idx);
    }
  };

  for module in modules.iter().filter_map(Module::as_normal).filter(|m| m.has_star_export()) {
    if matches!(module.exports_kind, ExportsKind::CommonJs) {
      mark(module.idx, &mut queue);
    }
    for importee_id in module.star_export_module_ids() {
      if importee_id == module.idx {
        continue;
      }
      star_importers.entry(importee_id).or_default().push(module.idx);
      let is_dynamic = match &modules[importee_id] {
        Module::Normal(importee) => matches!(importee.exports_kind, ExportsKind::CommonJs),
        Module::External(_) => true,
      };
      if is_dynamic {
        mark(importee_id, &mut queue);
      }
    }
  }

  while let Some(idx) = queue.pop() {
    if let Some(importers) = star_importers.get(&idx) {
      for &importer in importers {
        mark(importer, &mut queue);
      }
    }
  }
}

impl LinkStage<'_> {
  pub(super) fn select_async_esm_wrappers(
    &mut self,
    before_inclusion: bool,
    is_live_dynamic_import: impl Fn(ModuleIdx, &ResolvedImportRecord) -> bool,
  ) {
    if self.options.preserve_modules || self.tla_module_count == 0 {
      return;
    }

    let modules = &self.module_table.modules;
    let runtime_id = self.runtime.id();
    let mut graph = DiGraph::<(), ImportKind>::with_capacity(modules.len(), 0);
    for _ in modules {
      graph.add_node(());
    }
    let inline_dynamic = self.options.code_splitting.is_disabled();
    let mut depends_on_tla = IndexBitSet::new(modules.len());
    let mut pending = Vec::new();
    for module in modules.iter().filter_map(Module::as_normal).filter(|m| m.idx != runtime_id) {
      let from = NodeIndex::new(module.idx.index());
      let has_tla = if before_inclusion {
        module.ast_usage.contains(EcmaModuleAstUsage::TopLevelAwait)
      } else {
        self.metas[module.idx].has_own_tla
      };
      if module.exports_kind != ExportsKind::CommonJs && has_tla {
        depends_on_tla.set_bit(module.idx);
        pending.push(from);
      }
      for record in &module.import_records {
        if (record.kind == ImportKind::Import
          || (inline_dynamic
            && record.kind.is_dynamic()
            && is_live_dynamic_import(module.idx, record)))
          && let Some(to) = record.resolved_module
          && to != runtime_id
          && modules[to].as_normal().is_some()
        {
          graph.add_edge(from, NodeIndex::new(to.index()), record.kind);
        }
      }
    }

    // Only static imports make a module wait for a dependency's top-level await.
    while let Some(node) = pending.pop() {
      for edge in graph.edges_directed(node, Incoming) {
        let importer = edge.source();
        if *edge.weight() == ImportKind::Import
          && depends_on_tla.set_bit(ModuleIdx::new(importer.index()))
        {
          pending.push(importer);
        }
      }
    }
    for component in kosaraju_scc(&graph) {
      if (component.len() > 1 || graph.contains_edge(component[0], component[0]))
        && component.iter().any(|node| depends_on_tla.has_bit(ModuleIdx::new(node.index())))
      {
        pending.extend(component);
      }
    }

    // One evaluation model covers the imports and importers of each selected cycle.
    let strict = self.options.is_strict_execution_order_enabled();
    let mut visited = IndexBitSet::new(modules.len());
    let mut members = Vec::new();
    let mut neighbors = Vec::new();
    while let Some(seed) = pending.pop() {
      neighbors.push(seed);
      let mut has_inline_edge = false;
      while let Some(node) = neighbors.pop() {
        let idx = ModuleIdx::new(node.index());
        if !visited.set_bit(idx) {
          continue;
        }
        has_inline_edge |=
          before_inclusion && graph.edges(node).any(|edge| edge.weight().is_dynamic());
        members.push(idx);
        neighbors.extend(graph.neighbors_undirected(node));
      }
      // A graph with deferred requests keeps the init calls that its readiness walk observes.
      if members.iter().any(|&idx| {
        self.metas[idx].wrapped_by_import_defer
          || modules[idx]
            .as_normal()
            .unwrap()
            .import_records
            .iter()
            .any(ResolvedImportRecord::is_defer_phase)
      }) {
        members.clear();
      }
      for idx in members.drain(..) {
        if modules[idx].as_normal().unwrap().exports_kind == ExportsKind::CommonJs {
          continue;
        }
        let meta = &mut self.metas[idx];
        if before_inclusion {
          if has_inline_edge && meta.wrap_kind().is_none() {
            meta.set_wrap_kind(WrapKind::Esm);
          }
        } else {
          meta.uses_esm_async = strict || meta.wrap_kind() == WrapKind::Esm;
        }
      }
    }
  }

  /// Returns the ESM targets of `import defer` (sorted) and the `(dominated, dominator)` pairs for
  /// untracked closure modules (`reference_tracked_dominators`). `create_deferred_namespaces` gives
  /// the ESM targets a deferred namespace object after `generate_lazy_export`.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn wrap_modules(&mut self) -> (Vec<ModuleIdx>, Vec<(ModuleIdx, ModuleIdx)>) {
    let mut visited_modules_for_wrapping = IndexBitSet::new(self.module_table.modules.len());
    determine_has_dynamic_exports(&self.module_table.modules, &mut self.metas);
    let (deferred_esm_targets, mut deferred_closure, dominated_modules) =
      if self.options.experimental.is_import_defer_enabled() {
        self.wrap_import_defer_closures()
      } else {
        Default::default()
      };

    for module in self.module_table.modules.iter().filter_map(Module::as_normal) {
      let module_id = module.idx;

      let need_to_wrap = !self.metas[module_id].wrap_kind().is_none();

      if need_to_wrap {
        wrap_module_recursively(
          &mut Context {
            visited_modules: &mut visited_modules_for_wrapping,
            linking_infos: &mut self.metas,
            modules: &self.module_table.modules,
            runtime_idx: self.runtime.id(),
          },
          module_id,
        );
      } else {
        // Make sure depended cjs modules got wrapped.
        module.import_records.iter().for_each(|rec| {
          let Some(module_idx) = rec.resolved_module else { return };
          let Module::Normal(importee) = &self.module_table[module_idx] else {
            return;
          };
          // Commonjs as a dependency must be wrapped. The wrapper is like a commonjs runtime to help initialize the commonjs module correctly.
          if matches!(importee.exports_kind, ExportsKind::CommonJs) {
            wrap_module_recursively(
              &mut Context {
                visited_modules: &mut visited_modules_for_wrapping,
                linking_infos: &mut self.metas,
                modules: &self.module_table.modules,
                runtime_idx: self.runtime.id(),
              },
              importee.idx,
            );
          }
        });
      }
    }

    // Under strict execution order every CommonJS module must stay behind its lazy `require_*`
    // wrapper once a co-locating `codeSplitting` group is in play. The generate-stage order
    // lowering only wraps ESM modules, and the interop rules above leave a CommonJS module that
    // nothing imports (a CommonJS entry in cjs output) unwrapped — its body would run eagerly at
    // the top level of whatever chunk hosts it, so a group capturing it would leak one entry's
    // execution into another and let competing top-level `module.exports` assignments clobber
    // each other. Without groups no chunking mechanism moves a never-imported CommonJS module out
    // of its own entry chunk, and rendering it raw there is not only safe but load-bearing: the
    // raw body keeps the entry's real Node module contract (`module.filename`,
    // `require.main === module`, the `exports` object shape), which a wrapper's synthetic
    // `module`/`exports` parameters cannot reproduce. The runtime module is ESM, so the
    // `exports_kind` check below skips it.
    if self.options.is_strict_execution_order_enabled()
      && self.options.has_manual_code_splitting_groups()
    {
      for (idx, linking_info) in self.metas.iter_mut_enumerated() {
        let Some(module) = self.module_table[idx].as_normal() else {
          continue;
        };
        if matches!(module.exports_kind, ExportsKind::CommonJs) {
          linking_info.set_wrap_kind(WrapKind::Cjs);
        }
      }
    }

    if !deferred_esm_targets.is_empty()
      && self.options.has_manual_code_splitting_groups()
      && !self.options.is_strict_execution_order_enabled()
      && !self.options.preserve_modules
    {
      // Add only static dependencies here. Ordinary dynamic imports from these modules
      // still start their own evaluation, including concurrent top-level await.
      self.wrap_grouped_eager_siblings(&mut deferred_closure);
    }
    // Inline imports need their wrapper references during statement inclusion. The helper is
    // selected after inclusion using the remaining imports and top-level awaits.
    if self.options.code_splitting.is_disabled()
      && !self.options.is_strict_execution_order_enabled()
    {
      self.select_async_esm_wrappers(true, |_, _| true);
    }

    for m in &self.module_table.modules {
      let Some(ecma_module) = m.as_normal() else { continue };
      let idx = ecma_module.idx;
      let linking_info = &mut self.metas[idx];
      let stmt_infos = &mut self.stmt_infos[idx];
      create_wrapper(
        ecma_module,
        stmt_infos,
        linking_info,
        &mut self.symbols,
        &self.runtime,
        self.options,
      );
    }
    // The runtime module has `__deferNs` only when the option is on.
    if self.options.experimental.is_import_defer_enabled() {
      self.create_deferred_cjs_namespaces();
    }
    (deferred_esm_targets, dominated_modules)
  }
}

impl LinkStage<'_> {
  /// Wraps each target of `import defer` and the modules of its static dependency closure. A
  /// deferred access can evaluate a module of the closure before its eager position, so each one
  /// needs a lazy wrapper. The loop in `wrap_modules` then wraps the rest of their graph as for
  /// any wrapped module. Returns the sorted ESM namespace targets and the wrapped closure.
  ///
  /// An external module is not part of a closure. `apply_import_defer_support` keeps the
  /// deferral only when the output format does not evaluate an external module of a closure
  /// before the first access (`deferred_closures`). See
  /// internal-docs/import-defer/implementation.md.
  ///
  /// Also returns the result of `track_import_defer_modules`.
  fn wrap_import_defer_closures(
    &mut self,
  ) -> (Vec<ModuleIdx>, IndexBitSet<ModuleIdx>, Vec<(ModuleIdx, ModuleIdx)>) {
    let runtime_idx = self.runtime.id();
    let mut stack = vec![];
    let mut esm_targets = vec![];
    let mut eager_siblings = vec![];
    let mut dynamic_targets = vec![];
    for module in self.module_table.modules.iter().filter_map(Module::as_normal) {
      // The scan approved this whole suffix. Include the first suspending
      // request even if it is eager so a following preparation can start
      // before the importer waits.
      // See internal-docs/import-defer/implementation.md#top-level-await.
      if module.import_defer_scan.as_ref().is_some_and(|scan| scan.concurrent_dependencies) {
        let mut pending = false;
        for rec in &module.import_records {
          let Some(target) = rec.resolved_module else { continue };
          if rec.kind != ImportKind::Import {
            continue;
          }
          pending |= self.metas[target].is_tla_or_contains_tla_dependency;
          if pending && !rec.is_defer_phase() {
            eager_siblings.push(target);
          }
        }
      }
      for (local_ref, named_import) in &module.named_imports {
        let rec = &module.import_records[named_import.record_idx];
        if !rec.is_defer_phase() || !matches!(named_import.imported, Specifier::Star) {
          continue;
        }
        let Some(target) = rec.resolved_module else { continue };
        let Module::Normal(target_module) = &self.module_table.modules[target] else {
          // CommonJS output loads a deferred external module lazily with `require()`, with the
          // same deferred namespace as a CommonJS module. ESM output keeps `import defer`.
          if matches!(self.options.format, OutputFormat::Cjs) {
            self.metas[module.idx]
              .deferred_cjs_namespace_imports
              .insert(*local_ref, named_import.record_idx);
          }
          continue;
        };
        if target == runtime_idx {
          continue;
        }
        stack.push(target);
        if matches!(target_module.exports_kind, ExportsKind::CommonJs) {
          // Even a single record can be read again before its factory returns.
          self.metas[target].deferred_cjs_target.get_or_insert_default();
          self.metas[module.idx]
            .deferred_cjs_namespace_imports
            .insert(*local_ref, named_import.record_idx);
        } else {
          esm_targets.push(target);
        }
      }
      // Dynamic CommonJS requests share the reader with static requests. The
      // caller picks the interop mode after loading the factory's chunk.
      for rec in &module.import_records {
        if rec.kind != ImportKind::DynamicImport || !rec.is_defer_phase() {
          continue;
        }
        let Some(target) = rec.resolved_module else { continue };
        let Module::Normal(target_module) = &self.module_table.modules[target] else { continue };
        if target == runtime_idx {
          continue;
        }
        stack.push(target);
        if target_module.exports_kind.is_commonjs() {
          self.metas[target].deferred_cjs_target.get_or_insert_default();
        } else {
          esm_targets.push(target);
        }
        dynamic_targets.push(target);
      }
    }
    esm_targets.sort_unstable();
    esm_targets.dedup();
    for target in dynamic_targets {
      self.metas[target].dynamic_defer_target = true;
    }

    let mut visited = IndexBitSet::new(self.module_table.modules.len());
    self.wrap_defer_dependencies(stack, &mut visited, false);
    let dominated_modules = if esm_targets.is_empty() {
      Vec::new()
    } else {
      self.track_import_defer_modules(&visited, &esm_targets)
    };
    self.schedule_async_importers(&mut eager_siblings, &visited);
    self.wrap_defer_dependencies(eager_siblings, &mut visited, true);
    (esm_targets, visited, dominated_modules)
  }

  /// GatherAsynchronousTransitiveDependencies walks through synchronous
  /// modules and stops at each module with its own top-level await. Mark
  /// where a single deferred request can therefore wait for multiple
  /// roots. A diamond can count twice here. The runtime deduplicates it.
  fn multiple_async_roots(&self, closures: &IndexBitSet<ModuleIdx>) -> IndexBitSet<ModuleIdx> {
    let modules = &self.module_table.modules;
    let mut multiple = IndexBitSet::new(modules.len());
    let mut stack = vec![];
    for idx in closures.index_of_one() {
      if self.metas[idx].is_tla_or_contains_tla_dependency
        && self.async_requests(idx).nth(1).is_some()
      {
        stack.push(idx);
      }
    }
    while let Some(idx) = stack.pop() {
      if closures.has_bit(idx)
        && let Some(module) = modules[idx].as_normal()
        && !module.ast_usage.contains(EcmaModuleAstUsage::TopLevelAwait)
        && multiple.set_bit(idx)
      {
        stack.extend(module.importers_idx.iter().copied());
      }
    }
    multiple
  }

  fn async_requests(&self, idx: ModuleIdx) -> impl Iterator<Item = (ModuleIdx, bool)> + '_ {
    self.module_table[idx].import_records().iter().filter_map(|rec| {
      let dep = rec.resolved_module?;
      (rec.kind == ImportKind::Import && self.metas[dep].is_tla_or_contains_tla_dependency)
        .then_some((dep, rec.is_defer_phase()))
    })
  }

  /// A chain of ordinary imports can lead to a preparation. Waiting for
  /// each parent in a separate async function inserts a microtask between
  /// synchronous parents. Use the async scheduler on the eager side of
  /// the graph. The deferred side keeps its observable state records.
  /// See internal-docs/import-defer/implementation.md#top-level-await.
  fn schedule_async_importers(
    &mut self,
    eager_siblings: &mut Vec<ModuleIdx>,
    closures: &IndexBitSet<ModuleIdx>,
  ) {
    let modules = &self.module_table.modules;
    let mut pending = vec![];
    // Joining multiple promises and then awaiting the result lets other
    // microtasks run before the importer's body. Resume it directly from
    // the last async dependency, including through a single deferred edge.
    if self.tla_module_count != 0 && !closures.is_empty() {
      // Two requests can observe the same pending root. Only a single
      // gather is guaranteed to have deduplicated it.
      let multiple = (self.tla_module_count > 1).then(|| self.multiple_async_roots(closures));
      for module in modules.iter().filter_map(Module::as_normal) {
        if closures.has_bit(module.idx) || !self.metas[module.idx].is_tla_or_contains_tla_dependency
        {
          continue;
        }
        let mut deferred = false;
        for (i, (dep, is_deferred)) in self.async_requests(module.idx).enumerate() {
          deferred |= is_deferred;
          if deferred && (i > 0 || multiple.as_ref().is_some_and(|roots| roots.has_bit(dep))) {
            pending.push(module.idx);
            break;
          }
        }
      }
    }
    if eager_siblings.is_empty() && pending.is_empty() {
      return;
    }
    let mut checked = IndexBitSet::new(modules.len());
    for &idx in &*eager_siblings {
      if !closures.has_bit(idx)
        && self.metas[idx].is_tla_or_contains_tla_dependency
        && checked.set_bit(idx)
        && self.async_requests(idx).next().is_some()
      {
        pending.push(idx);
      }
    }
    while let Some(idx) = pending.pop() {
      let meta = &mut self.metas[idx];
      if closures.has_bit(idx) || meta.uses_esm_async || !meta.is_tla_or_contains_tla_dependency {
        continue;
      }
      let Some(module) = modules[idx].as_normal() else { continue };
      if module.exports_kind == ExportsKind::CommonJs {
        continue;
      }
      meta.uses_esm_async = true;
      eager_siblings.push(idx);
      pending.extend(module.importers_idx.iter().copied());
      pending.extend(
        module
          .import_records
          .iter()
          .filter(|rec| rec.kind == ImportKind::Import && !rec.is_defer_phase())
          .filter_map(|rec| rec.resolved_module),
      );
    }
  }

  fn wrap_defer_dependencies(
    &mut self,
    mut stack: Vec<ModuleIdx>,
    visited: &mut IndexBitSet<ModuleIdx>,
    eager_siblings: bool,
  ) {
    let runtime_idx = self.runtime.id();
    while let Some(module_idx) = stack.pop() {
      let Module::Normal(module) = &self.module_table.modules[module_idx] else { continue };
      if module_idx == runtime_idx || !visited.set_bit(module_idx) {
        continue;
      }
      let meta = &mut self.metas[module_idx];
      meta.wrapped_by_import_defer = true;
      if meta.wrap_kind().is_none() {
        meta.set_wrap_kind(match module.exports_kind {
          ExportsKind::Esm | ExportsKind::None => WrapKind::Esm,
          ExportsKind::CommonJs => WrapKind::Cjs,
        });
      }
      // These additional modules are reached by ordinary eager imports. Use the normal
      // module-level arrow wrapper if a hoisted function would capture their free
      // `arguments` or change the enclosing function seen by direct eval.
      if eager_siblings && meta.wrap_kind() == WrapKind::Esm {
        // An independent async root needs a record so a synchronous
        // dependency failure aborts the sibling walk. In a chain, the
        // scheduler already propagates startup errors.
        if meta.is_tla_or_contains_tla_dependency && !meta.uses_esm_async {
          meta.import_defer_tracked_deps = Some(Vec::new());
        }
        let scope = self.symbols.local_db(module_idx).scoping();
        meta.needs_lexical_esm_wrapper = module.meta.has_eval()
          || scope.root_unresolved_references().get("arguments").is_some_and(|references| {
            references.iter().any(|&id| {
              scope.scope_ancestors(scope.get_reference(id).scope_id()).all(|idx| {
                let flags = scope.scope_flags(idx);
                !flags.contains(ScopeFlags::Function) || flags.contains(ScopeFlags::Arrow)
              })
            })
          });
      }
      stack.extend(
        module
          .import_records
          .iter()
          .filter(|rec| rec.kind.is_static())
          .filter_map(|rec| rec.resolved_module),
      );
    }
  }

  /// A shared manual chunk cannot run its members at load in two different orders.
  /// If an eager request evaluates a deferred module, keep the synchronous dependencies of
  /// later requests callable too. Each entry can then initialize the group in its own order.
  /// See internal-docs/import-defer/implementation.md.
  fn wrap_grouped_eager_siblings(&mut self, wrapped: &mut IndexBitSet<ModuleIdx>) {
    fn eager_dependencies(module: &NormalModule) -> impl Iterator<Item = ModuleIdx> + '_ {
      module
        .import_records
        .iter()
        .filter(|rec| rec.kind == ImportKind::Import && !rec.is_defer_phase())
        .filter_map(|rec| rec.resolved_module)
    }
    let modules = &self.module_table.modules;
    if self
      .entries
      .values()
      .filter(|entries| entries.iter().any(|entry| entry.is_eagerly_requested(modules)))
      .nth(1)
      .is_none()
    {
      return;
    }
    let mut importers = index_vec![Vec::new(); modules.len()];
    for module in modules.iter().filter_map(Module::as_normal) {
      for target in eager_dependencies(module) {
        importers[target].push(module.idx);
      }
    }
    // An eager request through a barrel has the same ordering constraint as a direct one.
    let mut reaches_wrapped = wrapped.clone();
    let mut stack: Vec<_> = wrapped.index_of_one().collect();
    while let Some(idx) = stack.pop() {
      for &importer in &importers[idx] {
        if reaches_wrapped.set_bit(importer) {
          stack.push(importer);
        }
      }
    }
    for module in modules.iter().filter_map(Module::as_normal) {
      if wrapped.has_bit(module.idx) || !reaches_wrapped.has_bit(module.idx) {
        continue;
      }
      let mut follows_wrapped = false;
      for target in eager_dependencies(module) {
        if follows_wrapped
          && !wrapped.has_bit(target)
          && !self.metas[target].is_tla_or_contains_tla_dependency
        {
          stack.push(target);
        }
        follows_wrapped |= reaches_wrapped.has_bit(target);
      }
    }
    self.wrap_defer_dependencies(stack, wrapped, true);
  }

  /// A namespace read can re-enter via arbitrary user code, including without an import cycle.
  /// Track each independent entry into the static request graph and the paths to those entries.
  /// A private synchronous dependency that only its eager parent can start runs while that
  /// parent is evaluating. It needs no separate observation and may still join a deferred group.
  ///
  /// Returns each module with no record and its nearest dominator with a record
  /// (`reference_tracked_dominators`).
  /// See internal-docs/import-defer/design.md.
  fn track_import_defer_modules(
    &mut self,
    closure: &IndexBitSet<ModuleIdx>,
    targets: &[ModuleIdx],
  ) -> Vec<(ModuleIdx, ModuleIdx)> {
    let requested = |module: &NormalModule| {
      let mut deps = module
        .import_records
        .iter()
        .filter(|rec| rec.kind == ImportKind::Import)
        .filter_map(|rec| rec.resolved_module)
        .filter(|&dep| {
          closure.has_bit(dep)
            && self.module_table.modules[dep]
              .as_normal()
              .is_some_and(|dep| !matches!(dep.exports_kind, ExportsKind::CommonJs))
        })
        .collect::<Vec<_>>();
      let mut seen = FxHashSet::default();
      deps.retain(|dep| seen.insert(*dep));
      deps
    };
    let mut graph = DiGraphMap::<ModuleIdx, ()>::new();
    for module in self.module_table.modules.iter().filter_map(Module::as_normal) {
      if !closure.has_bit(module.idx) || matches!(module.exports_kind, ExportsKind::CommonJs) {
        continue;
      }
      graph.add_node(module.idx);
      for dep in requested(module) {
        graph.add_edge(module.idx, dep, ());
      }
    }
    let mut work = targets.to_vec();
    // The modules that can start an evaluation in the graph without a deferred target: an entry,
    // and a module that a `require()`, an `import()` or an importer outside the graph starts.
    // In particular, this includes a dependency that user code enters through another chunk.
    let mut starters = targets.to_vec();
    // The `import()` calls in the graph, as (importer, target). Such a call can start an
    // evaluation only after its importer evaluates, so `independently_entered_modules` decides if
    // it is a starter.
    let mut dynamic_starts = Vec::new();
    for module in self.module_table.modules.iter().filter_map(Module::as_normal) {
      if graph.contains_node(module.idx)
        && self.entries.get(&module.idx).is_some_and(|entries| {
          entries.iter().any(|entry| !matches!(entry.kind, EntryPointKind::DynamicImport))
        })
      {
        starters.push(module.idx);
      }
      if graph.contains_node(module.idx)
        && (self.entries.contains_key(&module.idx)
          || self.metas[module.idx].is_tla_or_contains_tla_dependency
          || self.options.preserve_modules)
      {
        work.push(module.idx);
      }
      for rec in &module.import_records {
        if let Some(dep) = rec.resolved_module
          && graph.contains_node(dep)
          && (rec.kind != ImportKind::Import || !graph.contains_node(module.idx))
        {
          work.push(dep);
          if rec.kind == ImportKind::DynamicImport && graph.contains_node(module.idx) {
            dynamic_starts.push((module.idx, dep));
          } else {
            starters.push(dep);
          }
        }
      }
    }
    // A read of a target must see each module that is evaluating while the target is not (spec
    // `ReadyForSyncExecution`). The first such module on the walk of the read is a module that the
    // starters can enter on separate paths.
    let async_targets: FxHashSet<_> = targets
      .iter()
      .copied()
      .filter(|&target| self.metas[target].is_tla_or_contains_tla_dependency)
      .collect();
    let sentinel = ModuleIdx::from_usize(self.module_table.modules.len());
    let (seeds, dominators) = independently_entered_modules(
      &graph,
      targets,
      starters,
      dynamic_starts,
      &async_targets,
      sentinel,
    );
    work.extend(seeds);
    let mut tracked = FxHashSet::default();
    while let Some(idx) = work.pop() {
      if graph.contains_node(idx) && tracked.insert(idx) {
        work.extend(graph.neighbors_directed(idx, petgraph::Direction::Incoming));
      }
    }
    // Tree shaking can remove a side-effect-free re-export barrel (`export *` in a single-chunk
    // build, or `export { ... }` in any build), and the importers of the barrel then initialize
    // its surviving targets directly (`collect_legacy_esm_init_targets`). When the barrel
    // dominates such a target, the target can evaluate while the barrel is absent, and a
    // deferred read cannot see the evaluation. Keeping each untracked module's nearest tracked
    // dominator across `include_statements` preserves the dominator invariant (with
    // `preserveModules`, every closure module is already tracked so this list is empty).
    let mut dominated_modules = Vec::new();
    let mut nearest = FxHashMap::default();
    for idx in graph.nodes().filter(|idx| !tracked.contains(idx)) {
      let is_tracked = |module| tracked.contains(&module);
      if let Some(dominator) =
        nearest_dominator(&dominators, sentinel, idx, is_tracked, &mut nearest)
      {
        dominated_modules.push((idx, dominator));
      }
    }
    let targets: FxHashSet<_> = targets.iter().copied().collect();
    for &idx in &tracked {
      let Module::Normal(module) = &self.module_table.modules[idx] else { continue };
      let deps: Vec<_> =
        requested(module).into_iter().filter(|dep| tracked.contains(dep)).collect();
      // No tracked requester can query this module, and its private dependencies can run only
      // inside this evaluation. One sentinel in the ordinary wrapper covers re-entrant reads.
      if targets.contains(&idx)
        && deps.is_empty()
        && !self.options.profiler_names
        && !self.metas[idx].is_tla_or_contains_tla_dependency
        && !graph
          .neighbors_directed(idx, petgraph::Direction::Incoming)
          .any(|p| tracked.contains(&p))
      {
        self.metas[idx].deferred_self_check = true;
        continue;
      }
      self.metas[idx].import_defer_tracked_deps = Some(deps);
    }
    dominated_modules
  }

  /// Creates the deferred namespace object `x_deferred` of each ESM target of `import defer`:
  /// `var x_deferred = __deferNs(() => (init_x(), x_exports), x_exports)`. The finalizer emits the
  /// declaration after the namespace object, when tree shaking keeps the facade statement.
  /// Call it after `generate_lazy_export`: for a JSON module, `json_object_expr_to_esm` makes a
  /// new symbol table and new statement infos, and `unwrap_json_module` removes the wrapper.
  pub(super) fn create_deferred_namespaces(&mut self, targets: &[ModuleIdx]) {
    for &target in targets {
      let Module::Normal(module) = &self.module_table.modules[target] else { continue };
      let deferred_ref = self
        .symbols
        .create_facade_root_symbol_ref(target, &format!("{}_deferred", module.repr_name));
      let meta = &mut self.metas[target];
      let mut referenced_symbols =
        vec![self.runtime.resolve_symbol("__deferNs").into(), module.namespace_object_ref.into()];
      if let Some(wrapper_ref) = meta.wrapper_ref {
        referenced_symbols.push(wrapper_ref.into());
      }
      if meta.import_defer_tracked_deps.is_some() {
        referenced_symbols.push(self.runtime.resolve_symbol("__esmDefer").into());
      }
      let stmt_info = StmtInfo {
        declared_symbols: smallvec![TaggedSymbolRef::normal(deferred_ref)],
        referenced_symbols,
        eval_flags: false.into(),
        import_records: Vec::new(),
        #[cfg(debug_assertions)]
        debug_label: None,
        meta: StmtInfoMeta::default(),
        force_tree_shaking: true,
      };
      meta.deferred_namespace_stmt_info = Some(self.stmt_infos[target].add_stmt_info(stmt_info));
      meta.deferred_namespace_ref = Some(deferred_ref);
    }
  }

  /// A hoisted function or re-export can expose a proxy before its importer
  /// runs. Declare it with the factory, once per interop mode. The statement
  /// is live only for escapes, and static reads still use the shared reader.
  /// External requests in CJS output have no bundled factory.
  /// See internal-docs/import-defer/implementation.md#commonjs-targets.
  fn create_deferred_cjs_namespaces(&mut self) {
    let defer_ns_cached_ref = self.runtime.resolve_symbol("__deferNsCached");
    let defer_cjs_ref = self.runtime.resolve_symbol("__deferCJS");
    for importer_idx in self.metas.indices() {
      if self.metas[importer_idx].deferred_cjs_namespace_imports.is_empty() {
        continue;
      }
      let Module::Normal(importer) = &self.module_table.modules[importer_idx] else { continue };
      let mut records = self.metas[importer_idx]
        .deferred_cjs_namespace_imports
        .values()
        .copied()
        .collect::<Vec<_>>();
      records.sort_unstable();
      for rec_idx in records {
        let rec = &importer.import_records[rec_idx];
        let Some(target) = rec.resolved_module else { continue };
        let mode = usize::from(importer.should_consider_node_esm_spec_for_static_import());
        let (owner, name, referenced_symbols) = match &self.module_table.modules[target] {
          Module::Normal(module) => {
            let meta = &self.metas[target];
            if meta.deferred_cjs_target.as_ref().is_some_and(|slots| slots[mode].is_some()) {
              continue;
            }
            let Some(wrapper) = meta.wrapper_ref else { continue };
            (target, module.repr_name.as_str(), vec![defer_cjs_ref.into(), wrapper.into()])
          }
          Module::External(external) => (
            importer_idx,
            external.identifier_name.as_str(),
            vec![rec.namespace_ref.into(), defer_ns_cached_ref.into()],
          ),
        };
        let symbol_ref =
          self.symbols.create_facade_root_symbol_ref(owner, &format!("{name}_deferred"));
        let stmt_info = StmtInfo {
          declared_symbols: smallvec![TaggedSymbolRef::normal(symbol_ref)],
          referenced_symbols,
          eval_flags: false.into(),
          import_records: Vec::new(),
          #[cfg(debug_assertions)]
          debug_label: None,
          meta: StmtInfoMeta::default(),
          force_tree_shaking: true,
        };
        let stmt_info_idx = self.stmt_infos[owner].add_stmt_info(stmt_info);
        let proxy = DeferredCjsNamespace { symbol_ref, stmt_info_idx };
        if owner == target {
          self.depended_runtime_helper[owner].push(RuntimeHelper::CjsNamespace, stmt_info_idx);
          self.metas[owner].deferred_cjs_target.as_mut().unwrap()[mode] = Some(proxy);
        } else {
          self.metas[owner].deferred_external_namespaces.insert(rec_idx, proxy);
        }
      }
    }
  }

  /// Temporarily adds the wrapper of each untracked module's nearest tracked dominator to its
  /// wrapper statement so `include_statements` keeps that dominator alive whenever the untracked
  /// module survives tree shaking. Remove these synthetic reverse edges immediately after
  /// `include_statements` via `unreference_tracked_dominators` so `patch_module_dependencies` and
  /// cross-chunk linking do not see a `dominated -> dominator` dependency.
  pub(super) fn reference_tracked_dominators(
    &mut self,
    dominated_modules: &[(ModuleIdx, ModuleIdx)],
  ) -> Vec<(ModuleIdx, StmtInfoIdx, SymbolRef)> {
    let mut added = Vec::with_capacity(dominated_modules.len());
    for &(idx, dominator) in dominated_modules {
      let Some(stmt_idx) = self.metas[idx].wrapper_stmt_info else { continue };
      let Some(wrapper_ref) = self.metas[dominator].wrapper_ref else { continue };
      self.stmt_infos[idx][stmt_idx].referenced_symbols.push(wrapper_ref.into());
      added.push((idx, stmt_idx, wrapper_ref));
    }
    added
  }

  pub(super) fn unreference_tracked_dominators(
    &mut self,
    added: Vec<(ModuleIdx, StmtInfoIdx, SymbolRef)>,
  ) {
    for (idx, stmt_idx, expected) in added.into_iter().rev() {
      let popped = self.stmt_infos[idx][stmt_idx].referenced_symbols.pop();
      debug_assert_eq!(popped, Some(expected.into()));
    }
  }

  /// Completing a module with a deferred request can hide a still-evaluating dependency
  /// from a later readiness check. Keep its wrapper along a live readiness path, even
  /// through a side-effect-free barrel. See internal-docs/import-defer/design.md.
  pub(super) fn reference_deferred_completions(&mut self) {
    let candidates = || {
      self.module_table.modules.iter().filter_map(Module::as_normal).filter(|m| {
        !m.side_effects.has_side_effects() && self.metas[m.idx].import_defer_tracked_deps.is_some()
      })
    };
    let mut stack: Vec<_> = candidates()
      .filter(|m| {
        m.import_records.iter().any(|rec| {
          rec.kind == ImportKind::Import
            && rec.is_defer_phase()
            && rec
              .resolved_module
              .is_some_and(|dep| self.metas[dep].import_defer_tracked_deps.is_some())
        })
      })
      .map(|m| m.idx)
      .collect();
    if stack.is_empty() {
      return;
    }
    let mut eager_importers = FxHashMap::<_, Vec<_>>::default();
    for m in candidates() {
      for rec in &m.import_records {
        if rec.kind == ImportKind::Import
          && !rec.is_defer_phase()
          && let Some(dep) = rec.resolved_module
        {
          eager_importers.entry(dep).or_default().push(m.idx);
        }
      }
    }
    let mut effects = IndexBitSet::new(self.metas.len());
    while let Some(idx) = stack.pop() {
      if effects.set_bit(idx)
        && let Some(importers) = eager_importers.get(&idx)
      {
        stack.extend(importers);
      }
    }
    for (idx, meta) in self.metas.iter_enumerated() {
      let Some(deps) = &meta.import_defer_tracked_deps else { continue };
      let Some(stmt) = meta.wrapper_stmt_info else { continue };
      let wrappers = deps
        .iter()
        .copied()
        .filter(|&dep| effects.has_bit(dep))
        .filter_map(|dep| self.metas[dep].wrapper_ref)
        .map(Into::into);
      self.stmt_infos[idx][stmt].referenced_symbols.extend(wrappers);
    }
  }

  /// Find removed lists with several live requesters and several live dependencies. Stop
  /// propagation at each live wrapper, where the runtime already shares the rest of the walk.
  fn shared_deferred_lists(&self) -> Vec<ModuleIdx> {
    // Sharing n lists of m references saves about (n - 1) * (m - 1) references and adds a
    // hoisted function. Leave short lists inline. Counts above the threshold need no exact size.
    const MIN_SAVED_REFS: usize = 8;
    const LIMIT: usize = MIN_SAVED_REFS + 1;

    let metas = &self.metas;
    if !metas.iter().any(|meta| {
      meta.import_defer_tracked_deps.as_ref().is_some_and(|deps| deps.len() > 1)
        && !meta.has_included_wrapper()
    }) {
      return Vec::new();
    }
    let mut graph = DiGraphMap::<ModuleIdx, ()>::new();
    let mut live = Vec::new();
    for (idx, meta) in metas.iter_enumerated() {
      let Some(deps) = &meta.import_defer_tracked_deps else { continue };
      if meta.has_included_wrapper() {
        live.push(idx);
      }
      for &dep in deps {
        graph.add_edge(idx, dep, ());
      }
    }
    let endpoints = |direction| {
      let mut ends = FxHashMap::<ModuleIdx, smallvec::SmallVec<[ModuleIdx; 2]>>::default();
      let mut stack: Vec<_> = live.iter().map(|&idx| (idx, idx)).collect();
      while let Some((idx, endpoint)) = stack.pop() {
        for next in graph.neighbors_directed(idx, direction) {
          if metas[next].has_included_wrapper() {
            continue;
          }
          let set = ends.entry(next).or_default();
          if set.len() < LIMIT && !set.contains(&endpoint) {
            set.push(endpoint);
            stack.push((next, endpoint));
          }
        }
      }
      ends
    };
    let requesters = endpoints(petgraph::Direction::Outgoing);
    let mut forks: Vec<_> = requesters
      .into_iter()
      .filter_map(|(idx, ends)| {
        (ends.len() > 1 && graph.neighbors(idx).nth(1).is_some()).then_some((idx, ends.len()))
      })
      .collect();
    if forks.is_empty() {
      return Vec::new();
    }
    let dependencies = endpoints(petgraph::Direction::Incoming);
    forks.retain(|(idx, count)| {
      dependencies.get(idx).is_some_and(|deps| (count - 1) * (deps.len() - 1) >= MIN_SAVED_REFS)
    });
    forks.into_iter().map(|(idx, _)| idx).collect()
  }

  /// Include a runtime helper symbol (and any intra-runtime helpers it references) after
  /// `include_statements` has already run.
  fn include_runtime_symbol_ref(&mut self, sym_ref: SymbolRef) {
    let runtime_idx = self.runtime.id();
    self.metas[runtime_idx].is_included = true;
    let mut stack = vec![sym_ref];
    while let Some(sym_ref) = stack.pop() {
      let canonical_ref = self.symbols.canonical_ref_for(sym_ref);
      self.used_symbol_refs_builder.insert(canonical_ref);
      if canonical_ref.owner != runtime_idx {
        continue;
      }
      for &stmt_idx in self.stmt_infos[runtime_idx].declared_stmts_by_symbol(&canonical_ref) {
        if self.metas[runtime_idx].stmt_info_included.set_bit(stmt_idx) {
          for referenced in &self.stmt_infos[runtime_idx][stmt_idx].referenced_symbols {
            if let SymbolOrMemberExprRef::Symbol(dep_ref) = referenced {
              stack.push(*dep_ref);
            }
          }
        }
      }
    }
  }

  /// Collect the surviving eager ESM init targets reachable from a removed tracked barrel in
  /// source order, stopping at live wrappers and at other selected shared eager-init barrels.
  fn collect_shared_eager_init_targets(
    &self,
    root: ModuleIdx,
    selected: &FxHashSet<ModuleIdx>,
  ) -> Vec<ModuleIdx> {
    let mut targets = Vec::new();
    let mut visited = FxHashSet::default();
    let mut emitted = FxHashSet::default();
    let mut stack = Vec::new();
    if let Some(module) = self.module_table[root].as_normal() {
      for rec in module.import_records.iter().rev() {
        if rec.kind == ImportKind::Import
          && !rec.is_defer_phase()
          && let Some(dep) = rec.resolved_module
        {
          stack.push(dep);
        }
      }
    }
    visited.insert(root);
    while let Some(module_idx) = stack.pop() {
      let Some(importee) = self.module_table[module_idx].as_normal() else { continue };
      let importee_meta = &self.metas[importee.idx];
      if !matches!(importee_meta.wrap_kind(), WrapKind::Esm) {
        continue;
      }
      if !visited.insert(importee.idx) || emitted.contains(&importee.idx) {
        continue;
      }
      if importee_meta.has_included_wrapper() || selected.contains(&importee.idx) {
        emitted.insert(importee.idx);
        targets.push(importee.idx);
        continue;
      }
      for rec in importee.import_records.iter().rev() {
        if rec.kind == ImportKind::Import
          && !rec.is_defer_phase()
          && let Some(sub_idx) = rec.resolved_module
        {
          stack.push(sub_idx);
        }
      }
    }
    targets
  }

  /// Find removed tracked barrels that several live ESM-wrapped requesters reach through excluded
  /// eager re-exports and that forward to several surviving ESM wrappers. Sharing one hoisted
  /// eager initializer per barrel turns `N * M` forwarded leaf calls into `N + M` while keeping
  /// the readiness lookup (`deps_*`) completely independent.
  fn shared_deferred_eager_inits(&self) -> Vec<(ModuleIdx, Vec<ModuleIdx>)> {
    // Same threshold as `shared_deferred_lists`: sharing `n` requesters of `m` targets saves
    // `(n - 1) * (m - 1)` init calls at the cost of one hoisted `__esmState` helper.
    const MIN_SAVED_CALLS: usize = 8;
    const LIMIT: usize = MIN_SAVED_CALLS + 1;

    let metas = &self.metas;
    let has_fan_out_at_least_two = |idx: ModuleIdx| {
      let Some(module) = self.module_table[idx].as_normal() else { return false };
      let mut first = None;
      for rec in &module.import_records {
        if rec.kind == ImportKind::Import
          && !rec.is_defer_phase()
          && let Some(dep) = rec.resolved_module
          && matches!(metas[dep].wrap_kind(), WrapKind::Esm)
        {
          match first {
            None => first = Some(dep),
            Some(prev) if prev != dep => return true,
            Some(_) => {}
          }
        }
      }
      false
    };
    if !metas.iter_enumerated().any(|(idx, meta)| {
      meta.import_defer_tracked_deps.is_some()
        && !meta.has_included_wrapper()
        && matches!(meta.wrap_kind(), WrapKind::Esm)
        && has_fan_out_at_least_two(idx)
    }) {
      return Vec::new();
    }

    // Count distinct live ESM-wrapped requesters reaching each removed ESM module through excluded
    // eager re-exports (stopping at live wrappers, capped at `LIMIT` per node).
    let mut requesters = FxHashMap::<ModuleIdx, smallvec::SmallVec<[ModuleIdx; 2]>>::default();
    let mut req_stack = Vec::new();
    for (req_idx, meta) in metas.iter_enumerated() {
      if !meta.has_included_wrapper()
        || !matches!(meta.wrap_kind(), WrapKind::Esm)
        || meta.wrapper_stmt_info.is_none()
      {
        continue;
      }
      let Some(module) = self.module_table[req_idx].as_normal() else { continue };
      for (stmt_idx, stmt_info) in self.stmt_infos[req_idx].iter_enumerated_without_namespace_stmt()
      {
        if meta.stmt_info_included.has_bit(stmt_idx) {
          continue;
        }
        for &rec_idx in &stmt_info.import_records {
          let rec = &module.import_records[rec_idx];
          if rec.kind != ImportKind::Import
            || rec.is_defer_phase()
            || !rec
              .meta
              .intersects(ImportRecordMeta::IsExportStar | ImportRecordMeta::IsReExportOnly)
          {
            continue;
          }
          let Some(root) = rec.resolved_module else { continue };
          if !matches!(metas[root].wrap_kind(), WrapKind::Esm) || metas[root].has_included_wrapper()
          {
            continue;
          }
          let set = requesters.entry(root).or_default();
          if set.len() < LIMIT && !set.contains(&req_idx) {
            set.push(req_idx);
            req_stack.push((root, req_idx));
          }
        }
      }
    }
    while let Some((idx, req_idx)) = req_stack.pop() {
      let Some(module) = self.module_table[idx].as_normal() else { continue };
      for rec in &module.import_records {
        if rec.kind != ImportKind::Import || rec.is_defer_phase() {
          continue;
        }
        let Some(next) = rec.resolved_module else { continue };
        if !matches!(metas[next].wrap_kind(), WrapKind::Esm) || metas[next].has_included_wrapper() {
          continue;
        }
        let set = requesters.entry(next).or_default();
        if set.len() < LIMIT && !set.contains(&req_idx) {
          set.push(req_idx);
          req_stack.push((next, req_idx));
        }
      }
    }

    let mut forks: Vec<_> = requesters
      .into_iter()
      .filter_map(|(idx, ends)| {
        let meta = &metas[idx];
        (ends.len() > 1
          && meta.import_defer_tracked_deps.is_some()
          && !meta.has_included_wrapper()
          && matches!(meta.wrap_kind(), WrapKind::Esm)
          && has_fan_out_at_least_two(idx))
        .then_some((idx, ends.len()))
      })
      .collect();
    if forks.is_empty() {
      return Vec::new();
    }

    // Count distinct surviving ESM wrappers reachable from each removed ESM module (capped at
    // `LIMIT` per node).
    let mut rev_edges = FxHashMap::<ModuleIdx, Vec<ModuleIdx>>::default();
    let mut target_stack = Vec::new();
    for (idx, meta) in metas.iter_enumerated() {
      if !matches!(meta.wrap_kind(), WrapKind::Esm) {
        continue;
      }
      if meta.has_included_wrapper() {
        target_stack.push((idx, idx));
        continue;
      }
      let Some(module) = self.module_table[idx].as_normal() else { continue };
      for rec in &module.import_records {
        if rec.kind == ImportKind::Import
          && !rec.is_defer_phase()
          && let Some(dep) = rec.resolved_module
          && matches!(metas[dep].wrap_kind(), WrapKind::Esm)
        {
          rev_edges.entry(dep).or_default().push(idx);
        }
      }
    }
    let mut reachable_targets =
      FxHashMap::<ModuleIdx, smallvec::SmallVec<[ModuleIdx; 2]>>::default();
    while let Some((idx, target)) = target_stack.pop() {
      let Some(importers) = rev_edges.get(&idx) else { continue };
      for &importer in importers {
        let set = reachable_targets.entry(importer).or_default();
        if set.len() < LIMIT && !set.contains(&target) {
          set.push(target);
          target_stack.push((importer, target));
        }
      }
    }

    forks.retain(|(idx, count)| {
      reachable_targets
        .get(idx)
        .is_some_and(|targets| (count - 1) * (targets.len() - 1) >= MIN_SAVED_CALLS)
    });
    if forks.is_empty() {
      return Vec::new();
    }
    // Pin a deterministic cross-target order (independent of FxHash iteration order).
    forks.sort_unstable_by_key(|&(idx, _)| idx);
    self.prune_shared_eager_inits(&forks, MIN_SAVED_CALLS)
  }

  /// Resolve final target lists for candidate shared eager-init barrels and prune candidates that
  /// no longer clear `min_saved_calls` once nested barrels stop each other's walks.
  ///
  /// Branching removed barrels that belong to the same strongly connected component (an eager
  /// re-export cycle) are kept or dropped as an atomic unit: dropping one cycle member lets the
  /// surviving helpers inline its back edge and evaluate its later leaves before the caller's own
  /// leaves.
  fn prune_shared_eager_inits(
    &self,
    forks: &[(ModuleIdx, usize)],
    min_saved_calls: usize,
  ) -> Vec<(ModuleIdx, Vec<ModuleIdx>)> {
    let metas = &self.metas;
    let mut removed_graph = DiGraphMap::<ModuleIdx, ()>::new();
    for (idx, meta) in metas.iter_enumerated() {
      if !matches!(meta.wrap_kind(), WrapKind::Esm) || meta.has_included_wrapper() {
        continue;
      }
      removed_graph.add_node(idx);
      let Some(module) = self.module_table[idx].as_normal() else { continue };
      for rec in &module.import_records {
        if rec.kind == ImportKind::Import
          && !rec.is_defer_phase()
          && let Some(dep) = rec.resolved_module
          && matches!(metas[dep].wrap_kind(), WrapKind::Esm)
          && !metas[dep].has_included_wrapper()
        {
          removed_graph.add_edge(idx, dep, ());
        }
      }
    }
    let mut scc_id_by_module = FxHashMap::default();
    // Use iterative DFS so deep removed-barrel chains cannot overflow the worker stack.
    for (scc_id, component) in petgraph::algo::kosaraju_scc(&removed_graph).into_iter().enumerate()
    {
      for idx in component {
        scc_id_by_module.insert(idx, scc_id);
      }
    }
    // Group forks by SCC while preserving deterministic `ModuleIdx` order across groups/members.
    let mut group_index_by_scc = FxHashMap::<usize, usize>::default();
    let mut scc_groups: Vec<Vec<(ModuleIdx, usize)>> = Vec::new();
    for &(idx, req_count) in forks {
      let scc_id = scc_id_by_module[&idx];
      let group_idx = *group_index_by_scc.entry(scc_id).or_insert_with(|| {
        let next = scc_groups.len();
        scc_groups.push(Vec::new());
        next
      });
      scc_groups[group_idx].push((idx, req_count));
    }

    let mut selected: FxHashSet<ModuleIdx> = forks.iter().map(|&(idx, _)| idx).collect();
    loop {
      let mut resolved = Vec::with_capacity(forks.len());
      let mut dropped = false;
      for group in &scc_groups {
        let active: Vec<_> =
          group.iter().copied().filter(|(idx, _)| selected.contains(idx)).collect();
        if active.is_empty() {
          continue;
        }
        let mut group_targets = Vec::with_capacity(active.len());
        let mut dropped_pass_through = false;
        for &(idx, req_count) in &active {
          let targets = self.collect_shared_eager_init_targets(idx, &selected);
          if targets.len() <= 1 {
            // A node with <= 1 surviving target has no second branch whose order can shift.
            selected.remove(&idx);
            dropped_pass_through = true;
            dropped = true;
          } else {
            group_targets.push((idx, req_count, targets));
          }
        }
        if dropped_pass_through {
          continue;
        }
        if group_targets.len() == 1 {
          let (idx, req_count, targets) = group_targets.pop().unwrap();
          if (req_count - 1) * (targets.len() - 1) < min_saved_calls {
            selected.remove(&idx);
            dropped = true;
          } else {
            resolved.push((idx, targets));
          }
        } else {
          let active_set: FxHashSet<ModuleIdx> =
            group_targets.iter().map(|&(idx, _, _)| idx).collect();
          let req_count =
            group_targets.iter().map(|&(_, req_count, _)| req_count).max().unwrap_or(0);
          let mut external_targets = FxHashSet::default();
          let mut sum_targets = 0;
          for (_, _, targets) in &group_targets {
            sum_targets += targets.len();
            for &target in targets {
              if !active_set.contains(&target) {
                external_targets.insert(target);
              }
            }
          }
          let external_count = external_targets.len();
          let saved_calls = (req_count * external_count).saturating_sub(req_count + sum_targets);
          if external_count <= 1
            || saved_calls < min_saved_calls
            || saved_calls < 4 * group_targets.len()
          {
            for (idx, _, _) in group_targets {
              selected.remove(&idx);
            }
            dropped = true;
          } else {
            for (idx, _, targets) in group_targets {
              resolved.push((idx, targets));
            }
          }
        }
      }
      if !dropped {
        resolved.sort_unstable_by_key(|(idx, _)| *idx);
        return resolved;
      }
    }
  }

  /// A tracked wrapper lists its dependencies for the readiness check, e.g.
  /// `__esmState(() => { ... }, () => [init_y, init_z])`. This pass runs after tree shaking. When
  /// tree shaking removes the tracked module `y`, the list names the surviving tracked
  /// dependencies of `y` in its place, in the same order. In `x -> y -> z`, a read must still see
  /// that `z` is evaluating (spec `ReadyForSyncExecution`). Any tracked module whose completion
  /// after a deferred request is observable (`reference_deferred_completions`) or that dominates
  /// a surviving untracked module (`reference_tracked_dominators`) stays in the output, so a
  /// removed tracked module cannot stop a readiness walk or hide an untracked evaluation and the
  /// walk must enter its surviving dependencies. A shared lookup represents that walk without
  /// restoring an eager initializer or a completion state for the removed module.
  /// See internal-docs/import-defer/design.md ("Cycles").
  pub(super) fn contract_tracked_dependencies(&mut self) {
    let shared_eager_inits = self.shared_deferred_eager_inits();
    let mut shared_lists = self.shared_deferred_lists();
    let mut shared_list_set: FxHashSet<_> = shared_lists.iter().copied().collect();
    // An async `eager_*` helper can remain in state `4` (`evaluating-async`) after its TLA leaves
    // complete. Ensure every async `eager_*` barrel hosts a `deps_*` lookup so readiness and
    // preparation walks observe `eager_*` through `deps_*`.
    for &(idx, _) in &shared_eager_inits {
      if self.metas[idx].is_tla_or_contains_tla_dependency && shared_list_set.insert(idx) {
        shared_lists.push(idx);
      }
    }
    for idx in shared_lists {
      let module = self.module_table[idx].as_normal().unwrap();
      let symbol =
        self.symbols.create_facade_root_symbol_ref(idx, &format!("deps_{}", module.repr_name));
      let stmt = self.stmt_infos[idx].add_stmt_info(StmtInfo {
        declared_symbols: smallvec![TaggedSymbolRef::normal(symbol)],
        referenced_symbols: vec![self.runtime.resolve_symbol("__esmState").into()],
        ..Default::default()
      });
      let meta = &mut self.metas[idx];
      let mut included = IndexBitSet::new(self.stmt_infos[idx].len());
      included.extend(meta.stmt_info_included.index_of_one());
      included.set_bit(stmt);
      meta.stmt_info_included = included;
      meta.shared_deferred_deps =
        Some(SharedDeferredDeps { symbol, stmt, lookup_only: !meta.is_included });
      meta.is_included = true;
      self.used_symbol_refs_builder.insert(symbol);
    }
    let metas = &self.metas;
    let has_record = |idx: ModuleIdx| {
      metas[idx].shared_deferred_deps.is_some() || metas[idx].has_included_wrapper()
    };
    let mut seen = IndexBitSet::new(metas.len());
    let mut touched = Vec::new();
    let mut stack = Vec::new();
    let mut lists = Vec::new();
    for (idx, meta) in metas.iter_enumerated() {
      let Some(deps) = &meta.import_defer_tracked_deps else { continue };
      if !has_record(idx) {
        continue;
      }
      let mut list = Vec::with_capacity(deps.len());
      seen.set_bit(idx);
      touched.push(idx);
      stack.push(deps.iter());
      while let Some(frame) = stack.last_mut() {
        let Some(&dep) = frame.next() else {
          stack.pop();
          continue;
        };
        if !seen.set_bit(dep) {
          continue;
        }
        touched.push(dep);
        if has_record(dep) {
          list.push(dep);
        } else if let Some(dep_deps) = &metas[dep].import_defer_tracked_deps {
          stack.push(dep_deps.iter());
        }
      }
      for module in touched.drain(..) {
        seen.clear_bit(module);
      }
      lists.push((idx, list));
    }
    for (idx, list) in lists {
      let Some(stmt_idx) = self.metas[idx]
        .shared_deferred_deps
        .map(|lookup| lookup.stmt)
        .or(self.metas[idx].wrapper_stmt_info)
      else {
        continue;
      };
      let referenced_symbols = &mut self.stmt_infos[idx][stmt_idx].referenced_symbols;
      for &dep in &list {
        if let Some(readiness_ref) = self.metas[dep].deferred_readiness_ref() {
          self.used_symbol_refs_builder.insert(readiness_ref);
          referenced_symbols.push(readiness_ref.into());
        }
      }
      self.metas[idx].import_defer_tracked_deps = Some(list);
    }
    self.forward_removed_tracked_eager_inits(shared_eager_inits);
  }

  /// `collect_legacy_esm_init_targets` forwards excluded eager re-exports across chunks when
  /// walking through a removed tracked module. Materialize a shared eager initializer on wide
  /// removed tracked barrels first so `N` requesters reaching `M` leaves emit `N + M` calls
  /// instead of `N * M`, while keeping `deps_*` readiness lookups independent (and referencing
  /// async `eager_*` helpers from `deps_*` so `__esmPrepare`/`__esmDefer` observe their state `4`).
  /// Then record each forwarded wrapper (or shared eager initializer) on the live requester's
  /// wrapper statement and in `used_symbol_refs_builder` so `patch_module_dependencies`, static
  /// import prediction, and cross-chunk linking all see the edge.
  fn forward_removed_tracked_eager_inits(
    &mut self,
    shared_eager_inits: Vec<(ModuleIdx, Vec<ModuleIdx>)>,
  ) {
    let has_removed_tracked = self
      .metas
      .iter()
      .any(|meta| meta.import_defer_tracked_deps.is_some() && !meta.has_included_wrapper());
    if !has_removed_tracked {
      return;
    }
    if !shared_eager_inits.is_empty() {
      let mut shared_symbols = FxHashMap::default();
      let mut prepared = Vec::with_capacity(shared_eager_inits.len());
      for (idx, targets) in shared_eager_inits {
        let module = self.module_table[idx].as_normal().unwrap();
        let symbol =
          self.symbols.create_facade_root_symbol_ref(idx, &format!("eager_{}", module.repr_name));
        shared_symbols.insert(idx, symbol);
        prepared.push((idx, symbol, targets));
      }
      let esm_state_ref = self.runtime.resolve_symbol("__esmState");
      let esm_end_ref = self.runtime.resolve_symbol("__esmEnd");
      let esm_fail_ref = self.runtime.resolve_symbol("__esmFail");
      let esm_dep_done_ref = self.runtime.resolve_symbol("__esmDepDone");
      for (idx, symbol, targets) in prepared {
        let is_tla = self.metas[idx].is_tla_or_contains_tla_dependency;
        let mut referenced_symbols: Vec<SymbolOrMemberExprRef> = vec![esm_state_ref.into()];
        self.include_runtime_symbol_ref(esm_state_ref);
        if is_tla {
          referenced_symbols.push(esm_end_ref.into());
          referenced_symbols.push(esm_fail_ref.into());
          self.include_runtime_symbol_ref(esm_end_ref);
          self.include_runtime_symbol_ref(esm_fail_ref);
        }
        let mut needs_dep_done = false;
        for &target in &targets {
          if let Some(&nested_symbol) = shared_symbols.get(&target) {
            self.used_symbol_refs_builder.insert(nested_symbol);
            referenced_symbols.push(nested_symbol.into());
            if self.metas[target].is_tla_or_contains_tla_dependency {
              needs_dep_done = true;
            }
          } else if let Some(wrapper_ref) = self.metas[target].wrapper_ref {
            self.used_symbol_refs_builder.insert(wrapper_ref);
            referenced_symbols.push(wrapper_ref.into());
            if self.metas[target].import_defer_tracked_deps.is_some()
              && self.metas[target].is_tla_or_contains_tla_dependency
            {
              needs_dep_done = true;
            }
          }
        }
        if needs_dep_done {
          referenced_symbols.push(esm_dep_done_ref.into());
          self.include_runtime_symbol_ref(esm_dep_done_ref);
        }
        let stmt = self.stmt_infos[idx].add_stmt_info(StmtInfo {
          declared_symbols: smallvec![TaggedSymbolRef::normal(symbol)],
          referenced_symbols,
          ..Default::default()
        });
        if is_tla {
          let lookup = self.metas[idx]
            .shared_deferred_deps
            .expect("async shared eager init barrel should have a `deps_*` lookup");
          self.stmt_infos[idx][lookup.stmt].referenced_symbols.push(symbol.into());
        }
        let meta = &mut self.metas[idx];
        let synthetic_only =
          meta.shared_deferred_deps.map_or(!meta.is_included, |lookup| lookup.lookup_only);
        let mut included = IndexBitSet::new(self.stmt_infos[idx].len());
        included.extend(meta.stmt_info_included.index_of_one());
        included.set_bit(stmt);
        meta.stmt_info_included = included;
        meta.shared_deferred_eager_init =
          Some(SharedDeferredEagerInit { symbol, targets, synthetic_only });
        meta.is_included = true;
        self.used_symbol_refs_builder.insert(symbol);
      }
    }

    let esm_dep_done_ref = self.runtime.resolve_symbol("__esmDepDone");
    let mut forwarded_refs: Vec<(ModuleIdx, StmtInfoIdx, Vec<SymbolRef>, bool)> = Vec::new();
    let mut walk_visited = FxHashSet::default();
    let mut emitted = FxHashSet::default();
    let mut walk_stack = Vec::new();
    for (idx, meta) in self.metas.iter_enumerated() {
      if !meta.has_included_wrapper() || !matches!(meta.wrap_kind(), WrapKind::Esm) {
        continue;
      }
      let Some(wrapper_stmt_idx) = meta.wrapper_stmt_info else { continue };
      let Some(module) = self.module_table[idx].as_normal() else { continue };
      let importer_is_tracked = meta.import_defer_tracked_deps.is_some();
      let mut targets = Vec::new();
      let mut needs_dep_done = false;
      walk_visited.clear();
      emitted.clear();
      for (stmt_idx, stmt_info) in self.stmt_infos[idx].iter_enumerated_without_namespace_stmt() {
        if meta.stmt_info_included.has_bit(stmt_idx) {
          continue;
        }
        for &rec_idx in &stmt_info.import_records {
          let rec = &module.import_records[rec_idx];
          if rec.kind != ImportKind::Import
            || rec.is_defer_phase()
            || !rec
              .meta
              .intersects(ImportRecordMeta::IsExportStar | ImportRecordMeta::IsReExportOnly)
          {
            continue;
          }
          let Some(root) = rec.resolved_module else { continue };
          walk_stack.push((root, false));
          while let Some((module_idx, via_removed_tracked)) = walk_stack.pop() {
            let Some(importee) = self.module_table[module_idx].as_normal() else { continue };
            let importee_meta = &self.metas[importee.idx];
            if !matches!(importee_meta.wrap_kind(), WrapKind::Esm) {
              continue;
            }
            let has_included_wrapper = importee_meta.has_included_wrapper();
            // Normalize state on entry to a removed tracked module so a cyclic back edge sees
            // the same visited key as the initial entry instead of re-entering the cycle.
            let effective_via_removed_tracked = via_removed_tracked
              || (!has_included_wrapper && importee_meta.import_defer_tracked_deps.is_some());
            if !walk_visited.insert((importee.idx, effective_via_removed_tracked))
              || emitted.contains(&importee.idx)
            {
              continue;
            }
            if has_included_wrapper {
              if effective_via_removed_tracked {
                emitted.insert(importee.idx);
                if let Some(wrapper_ref) = importee_meta.wrapper_ref {
                  targets.push(wrapper_ref);
                  if importer_is_tracked
                    && importee_meta.import_defer_tracked_deps.is_some()
                    && importee_meta.is_tla_or_contains_tla_dependency
                  {
                    needs_dep_done = true;
                  }
                }
              }
              continue;
            }
            if let Some(eager_init) = &importee_meta.shared_deferred_eager_init {
              emitted.insert(importee.idx);
              targets.push(eager_init.symbol);
              if importer_is_tracked && importee_meta.is_tla_or_contains_tla_dependency {
                needs_dep_done = true;
              }
              continue;
            }
            for sub_rec in importee.import_records.iter().rev() {
              if sub_rec.is_defer_phase()
                || (effective_via_removed_tracked && sub_rec.kind != ImportKind::Import)
              {
                continue;
              }
              if let Some(sub_idx) = sub_rec.resolved_module {
                walk_stack.push((sub_idx, effective_via_removed_tracked));
              }
            }
          }
        }
      }
      if !targets.is_empty() {
        forwarded_refs.push((idx, wrapper_stmt_idx, targets, needs_dep_done));
      }
    }
    for (idx, wrapper_stmt_idx, targets, needs_dep_done) in forwarded_refs {
      if needs_dep_done {
        self.include_runtime_symbol_ref(esm_dep_done_ref);
      }
      let referenced_symbols = &mut self.stmt_infos[idx][wrapper_stmt_idx].referenced_symbols;
      for wrapper_ref in targets {
        self.used_symbol_refs_builder.insert(wrapper_ref);
        let sym_ref: SymbolOrMemberExprRef = wrapper_ref.into();
        if !referenced_symbols.contains(&sym_ref) {
          referenced_symbols.push(sym_ref);
        }
      }
      if needs_dep_done {
        let dep_done: SymbolOrMemberExprRef = esm_dep_done_ref.into();
        if !referenced_symbols.contains(&dep_done) {
          referenced_symbols.push(dep_done);
        }
      }
    }
  }
}

/// A set of targets that keeps at most two members: no target, exactly one target, or two or more
/// targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetSet {
  Empty,
  One(ModuleIdx),
  Many,
}

impl TargetSet {
  /// Adds the members of `other`. Returns true when the set changes.
  fn merge(&mut self, other: Self) -> bool {
    let merged = match (*self, other) {
      (Self::Many, _) | (_, Self::Empty) => return false,
      (Self::One(a), Self::One(b)) if a == b => return false,
      (Self::Empty, other) => other,
      _ => Self::Many,
    };
    *self = merged;
    true
  }
}

/// The modules that a target reaches and that no module other than the virtual root dominates:
/// the starters can enter such a module on separate paths. The dominator tree has a virtual root
/// with an edge to each starter. While a module is evaluating, each module that dominates it is
/// evaluating too, because the evaluation entered it through them. A read of a target walks from
/// the target through modules that are not evaluated. The target is a starter, so each dominator
/// of the first evaluating module is on the path of the walk, and is not evaluating. Thus the
/// virtual root is the only dominator of that module (spec `ReadyForSyncExecution`).
///
/// A preparation can also start a module with top-level `await`. Such a module and its importers
/// have records, so the walk finds that module.
///
/// An `import()` call of `importer` runs its target after the current evaluation ends. When each
/// target that shares a module with the reach of the call dominates `importer` and reaches no
/// top-level `await`, that target is evaluated (or failed) before the call can run, and a read of
/// it does not check its dependencies. Such a call is not a starter. Each target is a starter, so
/// the virtual root is its immediate dominator, and at most one target dominates a module. Thus a
/// call is a starter when its reach shares modules with two targets.
///
/// Also returns the dominator tree, with `sentinel` as the virtual root.
///
/// See internal-docs/import-defer/design.md ("Cycles").
fn independently_entered_modules(
  graph: &DiGraphMap<ModuleIdx, ()>,
  targets: &[ModuleIdx],
  mut starters: Vec<ModuleIdx>,
  dynamic_starts: Vec<(ModuleIdx, ModuleIdx)>,
  async_targets: &FxHashSet<ModuleIdx>,
  sentinel: ModuleIdx,
) -> (Vec<ModuleIdx>, Dominators<ModuleIdx>) {
  debug_assert!({
    let starters = starters.iter().collect::<FxHashSet<_>>();
    targets.iter().all(|target| !graph.contains_node(*target) || starters.contains(target))
  });
  let dominators_with = |starters: &[ModuleIdx]| {
    let mut rooted = graph.clone();
    rooted.add_node(sentinel);
    for &starter in starters {
      if graph.contains_node(starter) {
        rooted.add_edge(sentinel, starter, ());
      }
    }
    simple_fast(&rooted, sentinel)
  };
  let propagate =
    |sets: &mut IndexVec<ModuleIdx, TargetSet>, mut stack: Vec<ModuleIdx>, direction| {
      while let Some(idx) = stack.pop() {
        let set = sets[idx];
        for next in graph.neighbors_directed(idx, direction) {
          if sets[next].merge(set) {
            stack.push(next);
          }
        }
      }
    };
  // First the targets that reach each module, then the targets that share a module with the reach
  // of each module. A set changes at most two times, so each pass takes linear time.
  let mut shared = index_vec![TargetSet::Empty; sentinel.index()];
  let stack = targets
    .iter()
    .copied()
    .filter(|&target| graph.contains_node(target) && shared[target].merge(TargetSet::One(target)))
    .collect();
  propagate(&mut shared, stack, petgraph::Direction::Outgoing);
  let reached = graph.nodes().filter(|&idx| shared[idx] != TargetSet::Empty).collect::<Vec<_>>();
  propagate(&mut shared, reached.clone(), petgraph::Direction::Incoming);
  let mut calls = Vec::new();
  for (importer, dep) in dynamic_starts {
    match shared[dep] {
      TargetSet::Empty => {}
      TargetSet::One(target) if !async_targets.contains(&target) => {
        calls.push((importer, dep, target));
      }
      TargetSet::One(_) | TargetSet::Many => starters.push(dep),
    }
  }
  let mut dominators = dominators_with(&starters);
  if !calls.is_empty() {
    // The highest dominator of a module below the virtual root, or the module itself. A target
    // dominates a module only when it is this module.
    let mut tops = FxHashMap::default();
    let mut top = |idx| {
      let is_top = |module| dominators.immediate_dominator(module) == Some(sentinel);
      nearest_dominator(&dominators, sentinel, idx, is_top, &mut tops)
    };
    let mut waiting = FxHashMap::<ModuleIdx, Vec<(ModuleIdx, ModuleIdx)>>::default();
    let mut work = Vec::new();
    for (importer, dep, target) in calls {
      if top(importer) == Some(target) {
        waiting.entry(importer).or_default().push((dep, target));
      } else {
        work.push((dep, target));
      }
    }
    // A new starter also enters its reach on paths without its target. The target no longer
    // dominates the modules on those paths, so a call of such a module is a starter too. Only the
    // calls of a target change the modules that the target dominates: the target reaches each of
    // them, and it shares no module with the reach of a call of another target. Thus one dominator
    // tree is enough for the calls. A module that the target does not dominate has a path without
    // the target, and so does each module of its reach. The walk stops at such a module. A starter
    // reaches each module of the graph, so each module has one top, and the walks take linear time.
    let mut promoted = false;
    let mut visited = FxHashSet::default();
    let mut walk = Vec::new();
    while let Some((dep, target)) = work.pop() {
      starters.push(dep);
      promoted = true;
      walk.push(dep);
      while let Some(idx) = walk.pop() {
        if idx == target
          || top(idx).is_some_and(|top| top != target)
          || !visited.insert((target, idx))
        {
          continue;
        }
        if let Some(calls) = waiting.remove(&idx) {
          work.extend(calls);
        }
        walk.extend(graph.neighbors_directed(idx, petgraph::Direction::Outgoing));
      }
    }
    if promoted {
      dominators = dominators_with(&starters);
    }
  }
  let seeds = reached
    .into_iter()
    .filter(|&node| dominators.immediate_dominator(node) == Some(sentinel))
    .collect();
  (seeds, dominators)
}

/// The nearest module at or above `idx` in the dominator tree that `accepts`, or `None` when the
/// walk reaches the virtual root `sentinel` first. `memo` keeps the result of each module on the
/// walk, and a later walk stops at such a module. Thus the walks of all the modules of a graph take
/// linear time. The walks with one `memo` use the same `accepts`.
fn nearest_dominator(
  dominators: &Dominators<ModuleIdx>,
  sentinel: ModuleIdx,
  idx: ModuleIdx,
  accepts: impl Fn(ModuleIdx) -> bool,
  memo: &mut FxHashMap<ModuleIdx, Option<ModuleIdx>>,
) -> Option<ModuleIdx> {
  let mut path = Vec::new();
  let mut current = idx;
  let found = loop {
    if accepts(current) {
      break Some(current);
    }
    if let Some(&found) = memo.get(&current) {
      break found;
    }
    path.push(current);
    match dominators.immediate_dominator(current) {
      Some(parent) if parent != sentinel => current = parent,
      _ => break None,
    }
  };
  memo.extend(path.into_iter().map(|module| (module, found)));
  found
}

fn create_wrapper(
  module: &NormalModule,
  stmt_infos: &mut StmtInfos,
  linking_info: &mut LinkingMetadata,
  symbols: &mut SymbolRefDb,
  runtime: &RuntimeModuleBrief,
  options: &NormalizedBundlerOptions,
) {
  match linking_info.wrap_kind() {
    // If this is a CommonJS file, we're going to need to generate a wrapper
    // for the CommonJS closure. That will end up looking something like this:
    //
    //   var require_foo = __commonJS((exports, module) => {
    //     ...
    //   });
    //
    WrapKind::Cjs => {
      let wrapper_ref =
        symbols.create_facade_root_symbol_ref(module.idx, &format!("require_{}", module.repr_name));

      let mut declared_symbols = smallvec![TaggedSymbolRef::normal(wrapper_ref)];
      // Strict execution order can move the wrapper into a different chunk from its default
      // export. Lazy exports already declare their own default in `generate_lazy_export`.
      if options.preserve_modules
        && options.format.is_esm()
        && !options.is_strict_execution_order_enabled()
        && !module.meta.has_lazy_export()
      {
        linking_info.preserved_cjs_default_ref = Some(module.default_export_ref);
        declared_symbols.push(TaggedSymbolRef::normal(module.default_export_ref));
      }
      let stmt_info = StmtInfo {
        declared_symbols,
        referenced_symbols: vec![
          runtime
            .resolve_symbol(linking_info.commonjs_wrapper_helper(options.profiler_names))
            .into(),
        ],
        eval_flags: false.into(),
        import_records: Vec::new(),
        #[cfg(debug_assertions)]
        debug_label: None,
        meta: StmtInfoMeta::default(),

        force_tree_shaking: true,
      };

      linking_info.wrapper_stmt_info = Some(stmt_infos.add_stmt_info(stmt_info));
      linking_info.wrapper_ref = Some(wrapper_ref);
    }
    // If this is a lazily-initialized ESM file, we're going to need to
    // generate a wrapper for the ESM closure. That will end up looking
    // something like this:
    //
    //   var init_foo = __esm(() => {
    //     ...
    //   });
    //
    WrapKind::Esm => {
      let wrapper_ref =
        symbols.create_facade_root_symbol_ref(module.idx, &format!("init_{}", module.repr_name));

      let stmt_info = StmtInfo {
        declared_symbols: smallvec![TaggedSymbolRef::normal(wrapper_ref)],
        referenced_symbols: if linking_info.deferred_self_check {
          vec![runtime.resolve_symbol("__esmSync").into()]
        } else if linking_info.import_defer_tracked_deps.is_none() {
          // Ordinary ESM wrappers request their helper after tree shaking.
          Vec::new()
        } else if linking_info.is_tla_or_contains_tla_dependency {
          // An async body: `try { ... } catch (e) { throw __esmFail(init_x, e) } __esmEnd(init_x)`.
          vec![
            runtime.resolve_symbol("__esmState").into(),
            runtime.resolve_symbol("__esmEnd").into(),
            runtime.resolve_symbol("__esmFail").into(),
          ]
        } else {
          vec![runtime.resolve_symbol("__esmState").into()]
        },
        eval_flags: true.into(),
        import_records: Vec::new(),
        #[cfg(debug_assertions)]
        debug_label: None,
        meta: StmtInfoMeta::default(),
        force_tree_shaking: true,
      };

      linking_info.wrapper_stmt_info = Some(stmt_infos.add_stmt_info(stmt_info));
      linking_info.wrapper_ref = Some(wrapper_ref);
    }
    WrapKind::None => {}
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The definition that `independently_entered_modules` computes: rounds of the `import()` calls,
  /// with a new dominator tree in each round and the reach of each target and each call. Also
  /// returns the number of rounds.
  fn rounds_of_calls(
    graph: &DiGraphMap<ModuleIdx, ()>,
    targets: &[ModuleIdx],
    mut starters: Vec<ModuleIdx>,
    mut calls: Vec<(ModuleIdx, ModuleIdx)>,
    async_targets: &FxHashSet<ModuleIdx>,
    sentinel: ModuleIdx,
  ) -> (Vec<ModuleIdx>, Dominators<ModuleIdx>, usize) {
    let reach = |start: ModuleIdx| {
      let mut visited = FxHashSet::default();
      let mut stack = vec![start];
      while let Some(idx) = stack.pop() {
        if graph.contains_node(idx) && visited.insert(idx) {
          stack.extend(graph.neighbors_directed(idx, petgraph::Direction::Outgoing));
        }
      }
      visited
    };
    let mut rounds = 0;
    loop {
      rounds += 1;
      let mut rooted = graph.clone();
      rooted.add_node(sentinel);
      for &starter in &starters {
        if graph.contains_node(starter) {
          rooted.add_edge(sentinel, starter, ());
        }
      }
      let dominators = simple_fast(&rooted, sentinel);
      let dominates = |target: ModuleIdx, module: ModuleIdx| {
        let mut current = Some(module);
        while let Some(idx) = current
          && idx != sentinel
        {
          if idx == target {
            return true;
          }
          current = dominators.immediate_dominator(idx);
        }
        false
      };
      let count = calls.len();
      calls.retain(|&(importer, dep)| {
        let dep_reach = reach(dep);
        let is_starter = targets
          .iter()
          .filter(|&&target| reach(target).iter().any(|idx| dep_reach.contains(idx)))
          .any(|&target| async_targets.contains(&target) || !dominates(target, importer));
        if is_starter {
          starters.push(dep);
        }
        !is_starter
      });
      if calls.len() == count {
        let reached = targets.iter().flat_map(|&target| reach(target)).collect::<FxHashSet<_>>();
        let seeds = graph
          .nodes()
          .filter(|node| {
            reached.contains(node) && dominators.immediate_dominator(*node) == Some(sentinel)
          })
          .collect();
        return (seeds, dominators, rounds);
      }
    }
  }

  /// xorshift64.
  struct Random(u64);

  impl Random {
    fn below(&mut self, n: usize) -> usize {
      self.0 ^= self.0 << 13;
      self.0 ^= self.0 >> 7;
      self.0 ^= self.0 << 17;
      usize::try_from(self.0 % n as u64).unwrap()
    }

    fn percent(&mut self, chance: usize) -> bool {
      self.below(100) < chance
    }
  }

  struct Case {
    graph: DiGraphMap<ModuleIdx, ()>,
    targets: Vec<ModuleIdx>,
    starters: Vec<ModuleIdx>,
    calls: Vec<(ModuleIdx, ModuleIdx)>,
    async_targets: FxHashSet<ModuleIdx>,
    sentinel: ModuleIdx,
  }

  /// A random graph with cycles, modules that no starter reaches, and indexes outside the graph.
  /// Some cases have a chain of calls, where each call enters the importer of the next call:
  /// `t -> x0, d0, x1, d1, ...`, `di -> x(i+1)`, the call `(xi, di)`, and `x0` is a starter.
  fn random_case(random: &mut Random) -> Case {
    let idx = ModuleIdx::from_usize;
    let n = 1 + random.below(20);
    let capacity = n + random.below(3);
    let mut graph = DiGraphMap::new();
    for i in 0..n {
      graph.add_node(idx(i));
    }
    let mut targets = Vec::new();
    let mut starters = Vec::new();
    let mut calls = Vec::new();
    if n >= 5 && random.percent(30) {
      let mut order = (0..n).map(idx).collect::<Vec<_>>();
      for i in (1..n).rev() {
        order.swap(i, random.below(i + 1));
      }
      let target = order[0];
      targets.push(target);
      starters.push(order[1]);
      for (i, &[importer, dep]) in order[1..].as_chunks::<2>().0.iter().enumerate() {
        graph.add_edge(target, importer, ());
        graph.add_edge(target, dep, ());
        if i > 0 {
          graph.add_edge(order[2 * i], importer, ());
        }
        calls.push((importer, dep));
      }
    }
    let density = [2, 5, 10, 20, 35][random.below(5)];
    for a in 0..n {
      for b in 0..n {
        if (a != b || random.percent(10)) && random.percent(density) {
          graph.add_edge(idx(a), idx(b), ());
        }
      }
    }
    for _ in 0..=random.below(4) {
      targets.push(idx(random.below(n)));
    }
    starters.extend(&targets);
    for _ in 0..random.below(3) {
      starters.push(idx(random.below(capacity)));
    }
    for _ in 0..random.below(8) {
      let importer = if random.percent(10) {
        targets[random.below(targets.len())]
      } else {
        idx(random.below(n))
      };
      let dep = match random.below(10) {
        0 | 1 => targets[random.below(targets.len())],
        2 => starters[random.below(starters.len())],
        _ => idx(random.below(n)),
      };
      if graph.contains_node(dep) {
        calls.push((importer, dep));
        if random.percent(20) {
          calls.push((idx(random.below(n)), dep));
        }
      }
    }
    let async_targets = targets.iter().copied().filter(|_| random.percent(15)).collect();
    Case { graph, targets, starters, calls, async_targets, sentinel: idx(capacity) }
  }

  #[test]
  fn independently_entered_modules_matches_rounds_of_calls() {
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    let mut later_rounds = 0;
    for case_idx in 0..5_000 {
      let case = random_case(&mut random);
      let (seeds, dominators, rounds) = rounds_of_calls(
        &case.graph,
        &case.targets,
        case.starters.clone(),
        case.calls.clone(),
        &case.async_targets,
        case.sentinel,
      );
      later_rounds += usize::from(rounds > 2);
      let (actual_seeds, actual_dominators) = independently_entered_modules(
        &case.graph,
        &case.targets,
        case.starters,
        case.calls,
        &case.async_targets,
        case.sentinel,
      );
      assert_eq!(actual_seeds, seeds, "case {case_idx}");
      for node in (0..=case.sentinel.index()).map(ModuleIdx::from_usize) {
        assert_eq!(
          actual_dominators.immediate_dominator(node),
          dominators.immediate_dominator(node),
          "case {case_idx}, node {node:?}"
        );
      }
      let tracked = case.graph.nodes().filter(|_| random.percent(30)).collect::<FxHashSet<_>>();
      let mut memo = FxHashMap::default();
      for node in case.graph.nodes().filter(|node| !tracked.contains(node)) {
        let mut expected = None;
        let mut current = dominators.immediate_dominator(node);
        while let Some(dominator) = current
          && dominator != case.sentinel
        {
          if tracked.contains(&dominator) {
            expected = Some(dominator);
            break;
          }
          current = dominators.immediate_dominator(dominator);
        }
        let is_tracked = |module| tracked.contains(&module);
        let actual = nearest_dominator(&dominators, case.sentinel, node, is_tracked, &mut memo);
        assert_eq!(actual, expected, "case {case_idx}, node {node:?}");
      }
    }
    // Many cases have a call that becomes a starter only after another call.
    assert!(later_rounds > 100, "{later_rounds}");
  }
}
