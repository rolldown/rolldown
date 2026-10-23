#[cfg(debug_assertions)]
use rolldown_common::ChunkIdx;
use rolldown_common::{
  ChunkKind, ChunkReasonType, ImportRecordMeta, ModuleIdx, OutputFormat,
  PostChunkOptimizationOperation, UsedSymbolRefsBuilder, UsedSymbolRefsView, WrapKind,
};
use rolldown_error::BuildResult;
use rustc_hash::FxHashSet;

use crate::{
  chunk_graph::ChunkGraph,
  utils::chunk::validate_options_for_multi_chunk_output::validate_options_for_multi_chunk_output,
};

use super::compute_cross_chunk_links::{CrossChunkLinkState, FinalEsmInitMetadataAvailability};
#[cfg(debug_assertions)]
use super::order_analysis::OrderWrapPlan;
use super::order_wrap_state::OrderWrapState;
use super::{FinalEsmInitMetadata, GenerateStage, Sealed};

pub(super) struct FinalizedChunkPlan {
  pub(super) order_state: OrderWrapState,
  pub(super) final_esm_init_metadata: Sealed<FinalEsmInitMetadata>,
  pub(super) link_state: CrossChunkLinkState,
}

impl GenerateStage<'_> {
  /// Records redirected builtin `preserve` / `default-import` dynamic `import.source()` calls
  /// whose original wrapper module is already statically included in the same chunk and emits a
  /// hoisted top-level static import of the `.wasm` asset (`import source wasm` / `import wasm`).
  /// Reusing that hoisted import binding (`Promise.resolve().then(() => wasm)`) avoids emitting a
  /// redundant dynamic import (including under `strictExecutionOrder`) and is always initialized
  /// before any module body or sibling top-level `await` runs.
  fn record_same_chunk_direct_wasm_source_defaults(
    &self,
    chunk_graph: &mut ChunkGraph,
    used_symbol_refs: UsedSymbolRefsView<'_>,
  ) {
    if self.link_output.direct_wasm_source_dynamic_imports.is_empty() {
      return;
    }
    let symbol_db = &self.link_output.symbol_db;
    for (&(importer_idx, rec_idx), &wrapper_idx) in
      &self.link_output.direct_wasm_source_dynamic_imports
    {
      let importer_meta = &self.link_output.metas[importer_idx];
      let Some(importer) = self.link_output.module_table[importer_idx].as_normal() else {
        continue;
      };
      let rec = &importer.import_records[rec_idx];
      let Some(host_chunk) = chunk_graph.module_to_chunk[importer_idx] else {
        continue;
      };
      if !importer_meta.is_included
        || rec.meta.contains(ImportRecordMeta::DeadDynamicImport)
        || rec
          .dynamic_import_expr_info
          .as_ref()
          .is_some_and(|info| !importer_meta.stmt_info_included.has_bit(info.stmt_info_idx))
        || chunk_graph.module_to_chunk[wrapper_idx] != Some(host_chunk)
        || !self.link_output.metas[wrapper_idx].is_included
      {
        continue;
      }
      let Some(wrapper) = self.link_output.module_table[wrapper_idx].as_normal() else {
        continue;
      };
      let Some((&imported_as, _)) = wrapper.named_imports.iter().next() else {
        continue;
      };
      let canonical_ref = symbol_db.canonical_ref_for(imported_as);
      let is_live_import = if self.link_output.module_table[canonical_ref.owner].is_external() {
        used_symbol_refs.contains(&imported_as)
          && self.link_output.used_external_symbols.contains(&canonical_ref)
      } else {
        chunk_graph.module_to_chunk[canonical_ref.owner] == Some(host_chunk)
          && used_symbol_refs.contains(&canonical_ref)
      };
      if !is_live_import {
        continue;
      }
      chunk_graph
        .direct_wasm_source_same_chunk_defaults
        .insert((importer_idx, rec_idx), imported_as);
    }
  }

  /// Finalize entry facades, runtime liveness and the links for the completed chunk layout.
  pub(super) fn finalize_chunk_plan(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    used_symbol_refs_builder: &mut UsedSymbolRefsBuilder,
    cyclic_modules: &FxHashSet<ModuleIdx>,
  ) -> BuildResult<FinalizedChunkPlan> {
    // The order analysis reuses cross-chunk linking logic, which reads finalized namespace and
    // external-export facts. Prepare those inputs on the provisional topology first.
    self.find_entry_level_external_module(chunk_graph);
    let mut order_state = OrderWrapState::default();
    self.finalized_module_namespace_ref_usage(chunk_graph, &order_state);

    let mut order_analysis = self.analyze_execution_order(chunk_graph, used_symbol_refs_builder);
    let runtime_evicted_for_analysis = self.options.experimental.is_on_demand_wrapping_enabled()
      && !self.options.code_splitting.is_disabled()
      && chunk_graph.module_to_chunk[self.link_output.runtime.id()]
        .is_some_and(|chunk_idx| chunk_graph.chunk_table[chunk_idx].modules.len() > 1)
      && order_analysis.as_ref().is_some_and(|analysis| {
        !analysis.plan.is_empty()
          || self
            .pre_chunk_order_state(used_symbol_refs_builder)
            .has_consumer_local_reexport_routes()
      });
    if runtime_evicted_for_analysis {
      self.ensure_runtime_module_for_order_wraps(chunk_graph);
      chunk_graph.rebuild_sorted_chunk_idx_vec(true);
      self.find_entry_level_external_module(chunk_graph);
      self.finalized_module_namespace_ref_usage(chunk_graph, &order_state);
      order_analysis = self.analyze_execution_order(chunk_graph, used_symbol_refs_builder);
    }
    let order_analysis =
      order_analysis.or_else(|| self.plan_grouped_dynamic_imports(chunk_graph, &mut order_state));
    if let Some(analysis) = &order_analysis
      && self.apply_order_wraps(chunk_graph, analysis, used_symbol_refs_builder, &mut order_state)
    {
      #[cfg(debug_assertions)]
      self.assert_order_wrap_plan_applied(chunk_graph, &analysis.plan, &order_state);
      self.find_entry_level_external_module(chunk_graph);
      self.finalized_module_namespace_ref_usage(chunk_graph, &order_state);
    }

    if runtime_evicted_for_analysis
      && order_analysis.as_ref().is_some_and(|analysis| analysis.plan.is_empty())
      && !order_state.has_consumer_local_reexport_routes()
    {
      self.fold_runtime_chunk_after_order_lowering(
        chunk_graph,
        &order_state,
        used_symbol_refs_builder,
      );
      chunk_graph.sort_chunk_modules(self.link_output, self.options);
      self.renumber_live_chunks(chunk_graph);
    }

    self.extract_retained_dynamic_entry_namespaces(chunk_graph);

    // Decide which preserved modules can expose their native chunk namespace instead of
    // synthesizing `__exportAll` objects, before the unused-runtime sweep checks helper demand.
    self.finalize_native_chunk_namespaces(
      chunk_graph,
      used_symbol_refs_builder.view(),
      &order_state,
      cyclic_modules,
    );

    // The runtime sweep must observe the final namespace/external facts above. Order wrappers
    // carry their runtime demand in `OrderWrapState`, outside the link-stage metadata inspected
    // by the sweep, so conservatively keep the runtime whenever that synthetic demand exists.
    // `inlineChunks` without strict execution order can select chunks whose
    // members demand no helper, and its registry lives in the runtime chunk. Selection runs after
    // liveness is sealed, so keep the runtime only when some common chunk could still be selected.
    let inline_without_wrappers = self.options.inline_common_chunks.is_some()
      && !self.options.is_strict_execution_order_enabled()
      && chunk_graph.chunk_table.iter_enumerated().any(|(chunk_idx, chunk)| {
        matches!(chunk.kind, ChunkKind::Common)
          && matches!(*chunk.chunk_reason_type, ChunkReasonType::Common)
          && !chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx)
          && self.prefers_inline_common_chunk(&chunk.modules)
      });
    if order_state.required_runtime_helpers().is_empty() && !inline_without_wrappers {
      let runtime_idx = self.link_output.runtime.id();
      let runtime_chunk_before = chunk_graph.module_to_chunk[runtime_idx];
      self.sweep_unused_runtime_module(chunk_graph, used_symbol_refs_builder);
      if runtime_chunk_before.is_some() && chunk_graph.module_to_chunk[runtime_idx].is_none() {
        // Removing a co-hosted runtime changes the chunk's lead module and its execution order.
        self.assign_chunk_exec_orders(chunk_graph);
        chunk_graph.rebuild_sorted_chunk_idx_vec(true);
      }
    }

    self
      .record_same_chunk_direct_wasm_source_defaults(chunk_graph, used_symbol_refs_builder.view());

    let (mut final_esm_init_metadata, mut link_state) =
      self.compute_final_chunk_links(chunk_graph, used_symbol_refs_builder.view(), &order_state);
    // See internal-docs/code-splitting/implementation.md: derived exports include generated
    // bindings that strict entries must keep behind a public facade. A deferred entry module
    // gets the same facade, so that another chunk can load its code without evaluating it.
    if self.preserve_strict_entry_signatures(
      chunk_graph,
      used_symbol_refs_builder.view(),
      &link_state,
    ) {
      // The common implementation chunk can export helpers without extending the entry signature.
      // Strict execution order leaves runtime placement to order lowering.
      if !self.options.is_strict_execution_order_enabled() {
        self.try_merge_runtime_chunk(
          chunk_graph,
          None,
          super::chunk_optimizer::RuntimeMergeCascade::Full,
          used_symbol_refs_builder,
        );
      }
      chunk_graph.sort_chunk_modules(self.link_output, self.options);
      self.assign_chunk_exec_orders(chunk_graph);
      chunk_graph.rebuild_sorted_chunk_idx_vec(true);
      self.find_entry_level_external_module(chunk_graph);
      self.finalized_module_namespace_ref_usage(chunk_graph, &order_state);
      // Release the old tables before allocating their replacements.
      drop((final_esm_init_metadata, link_state));
      (final_esm_init_metadata, link_state) =
        self.compute_final_chunk_links(chunk_graph, used_symbol_refs_builder.view(), &order_state);
    }

    // An emitted entry's facade calls its ESM initializer when the file returned by `getFileName()` loads.
    if self.options.file.is_none()
      && matches!(self.options.format, OutputFormat::Esm | OutputFormat::Cjs)
    {
      let chunks = &chunk_graph.chunk_table;
      let destinations = &chunk_graph.entry_module_to_entry_chunk;
      let operations = &mut chunk_graph.post_chunk_optimization_operations;
      let before = operations.len();
      operations.retain(|idx, operation| {
        if !matches!(operation, PostChunkOptimizationOperation::RemovedWithPreservedExports)
          || !chunk_graph.chunk_idx_to_reference_ids.contains_key(idx)
        {
          return true;
        }
        let Some(module) = chunks[*idx].entry_module_idx() else { return true };
        let Some(&host) = destinations.get(&module) else { return true };
        chunks[host].entry_module_idx() == Some(module)
          || !matches!(self.link_output.metas[module].wrap_kind(), WrapKind::Esm)
      });
      if operations.len() != before {
        chunk_graph.rebuild_sorted_chunk_idx_vec(true);
        self.find_entry_level_external_module(chunk_graph);
        self.finalized_module_namespace_ref_usage(chunk_graph, &order_state);
        drop((final_esm_init_metadata, link_state));
        (final_esm_init_metadata, link_state) = self.compute_final_chunk_links(
          chunk_graph,
          used_symbol_refs_builder.view(),
          &order_state,
        );
      }
    }

    #[cfg(debug_assertions)]
    self.debug_assert_dynamic_entry_namespaces(
      chunk_graph,
      used_symbol_refs_builder.view(),
      &link_state,
    );

    let rendered_chunk_count = chunk_graph
      .chunk_table
      .len()
      .saturating_sub(chunk_graph.post_chunk_optimization_operations.len());
    if rendered_chunk_count > 1 {
      validate_options_for_multi_chunk_output(self.options)?;
    }

    Ok(FinalizedChunkPlan { order_state, final_esm_init_metadata, link_state })
  }

  fn compute_final_chunk_links(
    &self,
    chunk_graph: &ChunkGraph,
    used_symbol_refs: UsedSymbolRefsView<'_>,
    order_state: &OrderWrapState,
  ) -> (Sealed<FinalEsmInitMetadata>, CrossChunkLinkState) {
    let metadata = self.compute_wrapped_esm_init_metadata(
      &self.ast_table,
      chunk_graph,
      order_state,
      used_symbol_refs,
    );
    let links = self.compute_cross_chunk_link_state(
      chunk_graph,
      used_symbol_refs,
      order_state,
      FinalEsmInitMetadataAvailability::Sealed(&metadata),
    );
    (metadata, links)
  }

  #[cfg(debug_assertions)]
  fn assert_order_wrap_plan_applied(
    &self,
    chunk_graph: &ChunkGraph,
    plan: &OrderWrapPlan,
    order_state: &OrderWrapState,
  ) {
    if plan.is_empty() {
      return;
    }

    for module_idx in plan.modules() {
      let meta = &self.link_output.metas[module_idx];
      debug_assert!(matches!(meta.wrap_kind(), WrapKind::None));
      debug_assert!(meta.wrapper_ref.is_none());
      debug_assert!(meta.wrapper_stmt_info.is_none());
      debug_assert!(order_state.has_order_wrapper(module_idx));
      debug_assert!(matches!(
        order_state.esm_init_target(module_idx, meta).map(|target| target.origin),
        Some(super::order_wrap_state::EsmInitOrigin::ExecutionOrder)
      ));
      debug_assert!(chunk_graph.module_to_chunk[module_idx].is_some_and(|chunk_idx| {
        is_rendered_chunk(chunk_graph, chunk_idx)
          && chunk_graph.chunk_table[chunk_idx].modules.contains(&module_idx)
      }));

      if self.link_output.entries.contains_key(&module_idx) {
        let entry_chunk_idx = chunk_graph.entry_module_to_entry_chunk[&module_idx];
        debug_assert!(is_rendered_chunk(chunk_graph, entry_chunk_idx));
        match chunk_graph.chunk_table[entry_chunk_idx].kind {
          // A dynamic entry merged into a user-defined entry chunk keeps that host chunk as
          // its entry chunk (the facade stays eliminated); the host must contain the module.
          ChunkKind::EntryPoint { module, .. } => debug_assert!(
            module == module_idx
              || chunk_graph.chunk_table[entry_chunk_idx].modules.contains(&module_idx)
          ),
          ChunkKind::Common => {
            debug_assert!(chunk_graph.chunk_table[entry_chunk_idx].modules.contains(&module_idx));
          }
        }
      }
    }
    let runtime_idx = self.link_output.runtime.id();
    if self.link_output.metas[runtime_idx].is_included
      || !order_state.required_runtime_helpers().is_empty()
    {
      debug_assert!(chunk_graph.module_to_chunk[runtime_idx].is_some_and(|chunk_idx| {
        is_rendered_chunk(chunk_graph, chunk_idx)
          && chunk_graph.chunk_table[chunk_idx].modules.contains(&runtime_idx)
      }));
    }

    let mut sorted_chunks = FxHashSet::default();
    for chunk_idx in &chunk_graph.sorted_chunk_idx_vec {
      let inserted = sorted_chunks.insert(*chunk_idx);
      debug_assert!(inserted, "chunk appears twice in sorted order");
    }
    for (chunk_idx, _) in chunk_graph.chunk_table.iter_enumerated() {
      if is_rendered_chunk(chunk_graph, chunk_idx) {
        debug_assert!(
          sorted_chunks.contains(&chunk_idx),
          "rendered chunk missing from sorted order"
        );
      }
    }
  }
}

#[cfg(debug_assertions)]
fn is_rendered_chunk(chunk_graph: &ChunkGraph, chunk_idx: ChunkIdx) -> bool {
  !chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx)
}
