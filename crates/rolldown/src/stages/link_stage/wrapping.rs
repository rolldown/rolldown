use oxc::semantic::ScopeFlags;
use oxc_index::{IndexVec, index_vec};
use petgraph::prelude::DiGraphMap;
use rolldown_common::{
  ExportsKind, GetLocalDb, ImportKind, ImportRecordIdx, ImportRecordMeta, IndexModules, Module,
  ModuleIdx, ModuleNamespaceIncludedReason, NormalModule, NormalizedBundlerOptions, OutputFormat,
  RuntimeHelper, RuntimeModuleBrief, Specifier, StmtInfo, StmtInfoIdx, StmtInfoMeta, StmtInfos,
  SymbolOrMemberExprRef, SymbolRefDb, TaggedSymbolRef, UsedSymbolRefsBuilder, WrapKind,
};
use rolldown_utils::IndexBitSet;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::smallvec;

use crate::types::linking_metadata::{DeferredCjsNamespace, LinkingMetadata, LinkingMetadataVec};

use super::LinkStage;

/// Tracks `codeSplitting: false` dynamic-import wrapping provenance so `include_statements` can
/// unwrap `WrapKind::Esm` modules whose only dynamic importers were tree-shaken (issue #11692),
/// without touching modules wrapped for `require()`, CommonJS, `import defer`, or live `import()`.
#[derive(Debug, Default)]
pub(in crate::stages::link_stage) struct DeadDynamicImportUnwrapState {
  pub dynamic_import_records: Vec<(ModuleIdx, ImportRecordIdx, ModuleIdx)>,
  pub require_wrap_roots: Vec<ModuleIdx>,
  pub permanent_wrapped: IndexBitSet<ModuleIdx>,
  pub visited_via_dynamic_in_sort: IndexBitSet<ModuleIdx>,
  pub did_unwrap: bool,
}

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
  /// Returns the ESM targets of `import defer`, sorted. `create_deferred_namespaces` gives them a
  /// deferred namespace object after `generate_lazy_export`.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn wrap_modules(&mut self) -> Vec<ModuleIdx> {
    let mut visited_modules_for_wrapping = IndexBitSet::new(self.module_table.modules.len());
    determine_has_dynamic_exports(&self.module_table.modules, &mut self.metas);
    let (deferred_esm_targets, mut deferred_closure) =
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

    self.record_permanent_wrapped_modules();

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
      self.reference_tracked_dependency_wrappers();
    }
    deferred_esm_targets
  }

  #[inline]
  pub(in crate::stages::link_stage) fn can_unwrap_dead_dynamic_import_esm(&self) -> bool {
    self.options.code_splitting.is_disabled()
      && !self.options.is_dev_mode_enabled()
      && self.options.treeshake.is_some()
  }

  /// Marks every module wrapped for any non-dynamic reason (`require()`, `WrapKind::Cjs`,
  /// `import defer`) and its transitive non-dynamic dependencies as permanently wrapped.
  /// Drops tracking state immediately if no dynamic-import-only `WrapKind::Esm` candidate exists.
  fn record_permanent_wrapped_modules(&mut self) {
    let Some(mut state) = self.dead_dynamic_import_unwrap.take() else {
      return;
    };
    let runtime_idx = self.runtime.id();
    let module_count = self.module_table.modules.len();
    let mut permanent_wrapped = IndexBitSet::new(module_count);
    let mut stack = Vec::new();
    let push_root = |idx: ModuleIdx,
                     permanent_wrapped: &mut IndexBitSet<ModuleIdx>,
                     stack: &mut Vec<ModuleIdx>,
                     modules: &IndexModules| {
      if idx != runtime_idx && modules[idx].is_normal() && permanent_wrapped.set_bit(idx) {
        stack.push(idx);
      }
    };

    for &idx in &state.require_wrap_roots {
      push_root(idx, &mut permanent_wrapped, &mut stack, &self.module_table.modules);
    }
    state.require_wrap_roots.clear();
    state.require_wrap_roots.shrink_to_fit();

    for (idx, meta) in self.metas.iter_enumerated() {
      if matches!(meta.wrap_kind(), WrapKind::Cjs) || meta.wrapped_by_import_defer {
        push_root(idx, &mut permanent_wrapped, &mut stack, &self.module_table.modules);
      }
    }

    while let Some(idx) = stack.pop() {
      let Module::Normal(module) = &self.module_table[idx] else { continue };
      for rec in &module.import_records {
        if rec.kind != ImportKind::DynamicImport
          && let Some(dep_idx) = rec.resolved_module
        {
          push_root(dep_idx, &mut permanent_wrapped, &mut stack, &self.module_table.modules);
        }
      }
    }

    let mut has_candidate = false;
    let mut visited = IndexBitSet::new(module_count);
    for &(_, _, target_idx) in &state.dynamic_import_records {
      if target_idx != runtime_idx
        && !permanent_wrapped.has_bit(target_idx)
        && self.module_table[target_idx].is_normal()
        && visited.set_bit(target_idx)
      {
        stack.push(target_idx);
      }
    }
    while let Some(idx) = stack.pop() {
      if matches!(self.metas[idx].wrap_kind(), WrapKind::Esm) {
        has_candidate = true;
        break;
      }
      let Module::Normal(module) = &self.module_table[idx] else { continue };
      for rec in &module.import_records {
        if rec.kind != ImportKind::DynamicImport
          && let Some(dep_idx) = rec.resolved_module
          && dep_idx != runtime_idx
          && !permanent_wrapped.has_bit(dep_idx)
          && self.module_table[dep_idx].is_normal()
          && visited.set_bit(dep_idx)
        {
          stack.push(dep_idx);
        }
      }
    }

    if has_candidate {
      state.permanent_wrapped = permanent_wrapped;
      self.dead_dynamic_import_unwrap = Some(state);
    }
  }

  /// Surgically unwraps `WrapKind::Esm` modules that were wrapped solely due to
  /// `codeSplitting: false` `import()` calls that tree-shaking eliminated (issue #11692).
  /// Never unwraps modules reachable from `require()`, `WrapKind::Cjs`, `import defer`, or
  /// surviving `import()` edges, and touches only the unwrapped subgraph and its direct importers.
  pub(in crate::stages::link_stage) fn unwrap_dead_dynamic_import_esm_modules(
    &mut self,
    is_module_included_vec: &mut IndexBitSet<ModuleIdx>,
    is_stmt_info_included_vec: &mut IndexVec<ModuleIdx, IndexBitSet<StmtInfoIdx>>,
    used_symbol_refs_builder: &mut UsedSymbolRefsBuilder,
  ) {
    let Some(state) = self.dead_dynamic_import_unwrap.take() else {
      return;
    };
    let runtime_idx = self.runtime.id();
    let module_count = self.module_table.modules.len();

    let mut live_dynamic_roots = Vec::new();
    let mut dead_dynamic_records = Vec::new();
    for &(importer_idx, rec_idx, target_idx) in &state.dynamic_import_records {
      let is_live = is_module_included_vec.has_bit(importer_idx)
        && self.module_table[importer_idx].as_normal().is_some_and(|importer| {
          let rec = &importer.import_records[rec_idx];
          if rec.meta.contains(ImportRecordMeta::DeadDynamicImport) {
            return false;
          }
          self.stmt_infos[importer_idx]
            .iter_enumerated()
            .find(|(_, stmt_info)| stmt_info.import_records.contains(&rec_idx))
            .is_none_or(|(stmt_idx, _)| is_stmt_info_included_vec[importer_idx].has_bit(stmt_idx))
        });
      if is_live {
        live_dynamic_roots.push(target_idx);
      } else {
        dead_dynamic_records.push((importer_idx, rec_idx, target_idx));
      }
    }

    if dead_dynamic_records.is_empty() {
      return;
    }

    let mut must_stay_wrapped = state.permanent_wrapped;
    let mut stack = Vec::new();
    for target_idx in live_dynamic_roots {
      if target_idx != runtime_idx
        && self.module_table[target_idx].is_normal()
        && must_stay_wrapped.set_bit(target_idx)
      {
        stack.push(target_idx);
      }
    }
    while let Some(idx) = stack.pop() {
      let Module::Normal(module) = &self.module_table[idx] else { continue };
      for rec in &module.import_records {
        if rec.kind != ImportKind::DynamicImport
          && let Some(dep_idx) = rec.resolved_module
          && dep_idx != runtime_idx
          && self.module_table[dep_idx].is_normal()
          && must_stay_wrapped.set_bit(dep_idx)
        {
          stack.push(dep_idx);
        }
      }
    }

    let mut unwrapped_modules = IndexBitSet::new(module_count);
    let mut unwrapped_list = Vec::new();
    for &(_, _, target_idx) in &dead_dynamic_records {
      if target_idx != runtime_idx
        && !must_stay_wrapped.has_bit(target_idx)
        && matches!(self.metas[target_idx].wrap_kind(), WrapKind::Esm)
        && unwrapped_modules.set_bit(target_idx)
      {
        stack.push(target_idx);
      }
    }
    while let Some(idx) = stack.pop() {
      unwrapped_list.push(idx);
      let Module::Normal(module) = &self.module_table[idx] else { continue };
      for rec in &module.import_records {
        if rec.kind != ImportKind::DynamicImport
          && let Some(dep_idx) = rec.resolved_module
          && dep_idx != runtime_idx
          && !must_stay_wrapped.has_bit(dep_idx)
          && matches!(self.metas[dep_idx].wrap_kind(), WrapKind::Esm)
          && unwrapped_modules.set_bit(dep_idx)
        {
          stack.push(dep_idx);
        }
      }
    }

    if unwrapped_list.is_empty() {
      return;
    }

    let mut unwrapped_wrapper_refs = FxHashSet::default();
    let mut affected_importers = FxHashSet::default();
    let mut needs_resort = false;
    for &idx in &unwrapped_list {
      if is_module_included_vec.has_bit(idx) && state.visited_via_dynamic_in_sort.has_bit(idx) {
        needs_resort = true;
      }
      let meta = &mut self.metas[idx];
      meta.set_wrap_kind(WrapKind::None);
      if let Some(wrapper_ref) = meta.wrapper_ref.take() {
        unwrapped_wrapper_refs.insert(wrapper_ref);
        used_symbol_refs_builder.remove(wrapper_ref);
        meta.referenced_symbols_by_entry_point_chunk.retain(|(sym_ref, _)| *sym_ref != wrapper_ref);
      }
      if let Some(wrapper_stmt_idx) = meta.wrapper_stmt_info.take() {
        *self.stmt_infos[idx].get_mut(wrapper_stmt_idx) = StmtInfo::default();
        is_stmt_info_included_vec[idx].clear_bit(wrapper_stmt_idx);
      }
      if let Module::Normal(module) = &self.module_table[idx] {
        affected_importers.extend(module.importers_idx.iter().copied());
        affected_importers.extend(module.dynamic_importers_idx.iter().copied());
      }
    }
    for &(importer_idx, _, target_idx) in &dead_dynamic_records {
      if unwrapped_modules.has_bit(target_idx) {
        affected_importers.insert(importer_idx);
      }
    }

    for importer_idx in affected_importers {
      let Module::Normal(importer) = &self.module_table[importer_idx] else { continue };
      for stmt_info in &mut self.stmt_infos[importer_idx].infos {
        if stmt_info.import_records.is_empty() {
          continue;
        }
        stmt_info.referenced_symbols.retain(|reference| match reference {
          SymbolOrMemberExprRef::Symbol(sym_ref) => !unwrapped_wrapper_refs.contains(sym_ref),
          SymbolOrMemberExprRef::MemberExpr(_) => true,
        });
        for &rec_idx in &stmt_info.import_records {
          let rec = &importer.import_records[rec_idx];
          let Some(importee_idx) = rec.resolved_module else { continue };
          if !unwrapped_modules.has_bit(importee_idx) {
            continue;
          }
          match rec.kind {
            ImportKind::Import => {
              let is_reexport_all = rec.meta.contains(ImportRecordMeta::IsExportStar);
              stmt_info.eval_flags =
                (is_reexport_all && self.metas[importee_idx].has_dynamic_exports).into();
            }
            ImportKind::DynamicImport if rec.meta.contains(ImportRecordMeta::DeadDynamicImport) => {
              if let Module::Normal(importee) = &self.module_table[importee_idx] {
                let has_other_live_ref_to_importee =
                  stmt_info.import_records.iter().any(|&other| {
                    other != rec_idx
                      && importer.import_records[other].resolved_module == Some(importee_idx)
                      && !importer.import_records[other]
                        .meta
                        .contains(ImportRecordMeta::DeadDynamicImport)
                  });
                if !has_other_live_ref_to_importee {
                  let ns_ref = importee.namespace_object_ref;
                  stmt_info.referenced_symbols.retain(|reference| match reference {
                    SymbolOrMemberExprRef::Symbol(sym_ref) => *sym_ref != ns_ref,
                    SymbolOrMemberExprRef::MemberExpr(_) => true,
                  });
                }
              }
            }
            _ => {}
          }
        }
      }
    }

    let any_remaining_esm_wrapper = must_stay_wrapped.index_of_one().any(|idx| {
      let meta = &self.metas[idx];
      is_module_included_vec.has_bit(idx)
        && matches!(meta.wrap_kind(), WrapKind::Esm)
        && meta.import_defer_tracked_deps.is_none()
        && !meta.deferred_self_check
    });
    if !any_remaining_esm_wrapper {
      let helper_name = if self.options.profiler_names { "__esm" } else { "__esmMin" };
      let esm_helper_ref = self.runtime.resolve_symbol(helper_name);
      for &stmt_idx in self.stmt_infos[runtime_idx].declared_stmts_by_symbol(&esm_helper_ref) {
        is_stmt_info_included_vec[runtime_idx].clear_bit(stmt_idx);
      }
      used_symbol_refs_builder.remove(esm_helper_ref);
      if is_stmt_info_included_vec[runtime_idx].bit_count() == 0
        && !self.module_table[runtime_idx].side_effects().has_side_effects()
      {
        is_module_included_vec.clear_bit(runtime_idx);
      }
    }

    if needs_resort {
      let dead_record_set: FxHashSet<(ModuleIdx, ImportRecordIdx)> = dead_dynamic_records
        .iter()
        .map(|&(importer_idx, rec_idx, _)| (importer_idx, rec_idx))
        .collect();
      let mut extra_roots = Vec::new();
      let mut seen_extra = IndexBitSet::new(module_count);
      for &(_, _, target_idx) in &dead_dynamic_records {
        if !self.entries.contains_key(&target_idx) && seen_extra.set_bit(target_idx) {
          extra_roots.push(target_idx);
        }
      }
      self.resort_modules_ignoring_dead_dynamic_imports(&dead_record_set, &extra_roots);
    }

    self.dead_dynamic_import_unwrap =
      Some(DeadDynamicImportUnwrapState { did_unwrap: true, ..Default::default() });
  }

  /// Drops modules that became unreachable from any entry once dead dynamic-import wrappers were
  /// removed, preserving code-splitting's invariant that every included normal module has
  /// non-empty reachability bits.
  pub(in crate::stages::link_stage) fn prune_unreachable_modules_after_unwrapping(&mut self) {
    if !self.dead_dynamic_import_unwrap.as_ref().is_some_and(|state| state.did_unwrap) {
      return;
    }
    let runtime_idx = self.runtime.id();
    let mut reachable = IndexBitSet::new(self.module_table.modules.len());
    let mut stack = Vec::new();
    for &entry_idx in self.entries.keys() {
      if self.module_table[entry_idx].is_normal()
        && self.metas[entry_idx].is_included
        && reachable.set_bit(entry_idx)
      {
        stack.push(entry_idx);
      }
    }
    while let Some(idx) = stack.pop() {
      for &dep_idx in &self.metas[idx].load_dependencies {
        if self.module_table[dep_idx].is_normal()
          && self.metas[dep_idx].is_included
          && reachable.set_bit(dep_idx)
        {
          stack.push(dep_idx);
        }
      }
    }
    for idx in self.metas.indices() {
      if !self.metas[idx].is_included || reachable.has_bit(idx) {
        continue;
      }
      if self.module_table[idx].is_normal() {
        let meta = &mut self.metas[idx];
        meta.is_included = false;
        meta.stmt_info_included = IndexBitSet::new(self.stmt_infos[idx].len());
        meta.module_namespace_included_reason = ModuleNamespaceIncludedReason::empty();
        meta.depended_runtime_helper = RuntimeHelper::default();
        if idx == runtime_idx {
          self.used_symbol_refs_builder.remove_owned_by(runtime_idx);
        }
      }
    }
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
  fn wrap_import_defer_closures(&mut self) -> (Vec<ModuleIdx>, IndexBitSet<ModuleIdx>) {
    let runtime_idx = self.runtime.id();
    let mut stack = vec![];
    let mut esm_targets = vec![];
    let mut dynamic_targets = vec![];
    let mut cjs_targets = FxHashSet::default();
    for module in self.module_table.modules.iter().filter_map(Module::as_normal) {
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
          if !cjs_targets.insert(target) {
            self.metas[target].shared_deferred_cjs_target = true;
          }
          self.metas[module.idx]
            .deferred_cjs_namespace_imports
            .insert(*local_ref, named_import.record_idx);
        } else {
          esm_targets.push(target);
        }
      }
      // `import.defer('./x')`. `apply_import_defer_support` lowers the deferred imports of a build
      // with an `import.defer()` of a CommonJS module, so a CommonJS target keeps `import()`.
      for rec in &module.import_records {
        if rec.kind != ImportKind::DynamicImport || !rec.is_defer_phase() {
          continue;
        }
        let Some(target) = rec.resolved_module else { continue };
        let Module::Normal(target_module) = &self.module_table.modules[target] else { continue };
        if target == runtime_idx || matches!(target_module.exports_kind, ExportsKind::CommonJs) {
          continue;
        }
        stack.push(target);
        esm_targets.push(target);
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
    if !esm_targets.is_empty() {
      self.track_import_defer_modules(&visited, &esm_targets);
    }
    (esm_targets, visited)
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
  /// See internal-docs/import-defer/design.md.
  fn track_import_defer_modules(
    &mut self,
    closure: &IndexBitSet<ModuleIdx>,
    targets: &[ModuleIdx],
  ) {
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
    // A require, entry, or another importer can start a dependency before the deferred root.
    // In particular, this includes a dependency that user code enters through another chunk.
    for module in self.module_table.modules.iter().filter_map(Module::as_normal) {
      if graph.contains_node(module.idx)
        && (self.entries.contains_key(&module.idx)
          || self.metas[module.idx].is_tla_or_contains_tla_dependency
          || module.importers_idx.len() > 1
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
        }
      }
    }
    let mut tracked = FxHashSet::default();
    while let Some(idx) = work.pop() {
      if graph.contains_node(idx) && tracked.insert(idx) {
        work.extend(graph.neighbors_directed(idx, petgraph::Direction::Incoming));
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

  /// Creates the deferred namespace object of each `import defer * as ns from './x'` where `./x`
  /// is a CommonJS module. The importer owns the object, because the interop mode of `__toESM`
  /// comes from the importer. The finalizer declares it with `import_x`, when tree shaking keeps
  /// the facade statement:
  /// `var import_x, x_deferred = __deferNs(() => import_x || (import_x = __toESM(require_x())))`.
  /// Only an escape (`f(ns)`, `export { ns }`) reads the object. An access through the local
  /// binding reads `import_x` directly. An external module in CommonJS output gets its object
  /// from `__deferNsCached`, with `require("ext")` in place of `require_x()`: one object for each
  /// external module and interop mode, in all chunks. Repeated imports of a bundled CommonJS
  /// module share one reader and deferred object per interop mode.
  fn create_deferred_cjs_namespaces(&mut self) {
    let defer_ns_ref = self.runtime.resolve_symbol("__deferNs");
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
        let mut referenced_symbols = vec![rec.namespace_ref.into()];
        let name = match &self.module_table.modules[target] {
          Module::Normal(target_module) => {
            let Some(wrapper_ref) = self.metas[target].wrapper_ref else { continue };
            let helper = if self.metas[target].shared_deferred_cjs_target {
              defer_cjs_ref
            } else {
              defer_ns_ref
            };
            referenced_symbols.extend([helper.into(), wrapper_ref.into()]);
            target_module.repr_name.as_str()
          }
          // The import statement declares `import_ext` and references `__toESMCached`.
          Module::External(external) => {
            referenced_symbols.push(defer_ns_cached_ref.into());
            external.identifier_name.as_str()
          }
        };
        let symbol_ref =
          self.symbols.create_facade_root_symbol_ref(importer_idx, &format!("{name}_deferred"));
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
        let stmt_info_idx = self.stmt_infos[importer_idx].add_stmt_info(stmt_info);
        // The object calls `__toESM(require_x())` at its first key access, so this statement
        // keeps `__toESM`. The record is an `import defer * as ns` (see
        // `wrap_import_defer_closures`), and a namespace import always needs interop. The import
        // statement does not keep `__toESM` for a deferred record.
        // See internal-docs/import-defer/implementation.md.
        if matches!(self.module_table.modules[target], Module::Normal(_)) {
          let helper = if self.metas[target].shared_deferred_cjs_target {
            RuntimeHelper::CjsNamespace
          } else {
            RuntimeHelper::ToEsm
          };
          self.depended_runtime_helper[importer_idx].push(helper, stmt_info_idx);
        }
        self.metas[importer_idx]
          .deferred_cjs_namespaces
          .insert(rec_idx, DeferredCjsNamespace { symbol_ref, stmt_info_idx });
      }
    }
  }

  /// The wrapper of a tracked module lists the init functions of its tracked dependencies, for the
  /// ready check: `__esmState(() => { ... }, () => [init_y, init_z])`.
  fn reference_tracked_dependency_wrappers(&mut self) {
    for idx in self.metas.indices() {
      let Some(deps) = &self.metas[idx].import_defer_tracked_deps else { continue };
      let Some(stmt_idx) = self.metas[idx].wrapper_stmt_info else { continue };
      let wrappers = deps
        .iter()
        .filter_map(|&dep| self.metas[dep].wrapper_ref)
        .map(Into::into)
        .collect::<Vec<_>>();
      self.stmt_infos[idx][stmt_idx].referenced_symbols.extend(wrappers);
    }
  }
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

      let stmt_info = StmtInfo {
        declared_symbols: smallvec![TaggedSymbolRef::normal(wrapper_ref)],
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
          vec![if options.profiler_names {
            runtime.resolve_symbol("__esm").into()
          } else {
            runtime.resolve_symbol("__esmMin").into()
          }]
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
