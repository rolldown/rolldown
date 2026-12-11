use rolldown_common::{
  ChunkIdx, ChunkKind, ModuleIdx, ModuleNamespaceIncludedReason, OutputFormat, RuntimeHelper,
  StmtInfos, SymbolRef, UsedSymbolRefsBuilder, WrapKind,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  chunk_graph::ChunkGraph,
  stages::link_stage::{
    IncludeContext, SymbolIncludeReason, compute_body_demand_keys, include_runtime_symbol,
    include_symbol,
  },
  types::linking_metadata::{
    included_info_to_linking_metadata_vec, linking_metadata_vec_to_included_info,
  },
};

use super::GenerateStage;

impl GenerateStage<'_> {
  /// Whether an absorbed or collapsed dynamic entry `entry_module_idx` hosted in `host_chunk_idx`
  /// still needs a synthesized facade namespace object (`var x_exports = __exportAll(...)`).
  pub(super) fn dynamic_entry_needs_simulated_facade_namespace(
    &self,
    chunk_graph: &ChunkGraph,
    host_chunk_idx: ChunkIdx,
    entry_module_idx: ModuleIdx,
    merged_to: Option<&FxHashMap<ChunkIdx, ChunkIdx>>,
    live_chunk_count: &mut Option<usize>,
    removed_chunks: usize,
  ) -> bool {
    let Some(entry_module) = self.link_output.module_table[entry_module_idx].as_normal() else {
      return true;
    };
    let entry_meta = &self.link_output.metas[entry_module_idx];
    if entry_meta.source_phase_default_symbol(entry_module).is_none()
      || chunk_graph.dynamic_import_reads_defer_bindings(entry_module_idx, entry_meta, false)
      || !self.link_output.async_fallback_importers.is_empty()
    {
      return true;
    }
    let resolve_chunk = |mut chunk_idx: ChunkIdx| {
      if let Some(map) = merged_to {
        while let Some(&next) = map.get(&chunk_idx) {
          chunk_idx = next;
        }
      }
      chunk_idx
    };
    let final_host = resolve_chunk(host_chunk_idx);
    let is_cjs_output = matches!(self.options.format, OutputFormat::Cjs);

    for &importer_idx in &entry_module.dynamic_importers_idx {
      if !self.link_output.metas[importer_idx].is_included {
        continue;
      }
      let Some(importer) = self.link_output.module_table[importer_idx].as_normal() else {
        continue;
      };
      for rec in &importer.import_records {
        if rec.resolved_module != Some(entry_module_idx)
          || !self.is_live_dynamic_import(importer_idx, rec, entry_module_idx)
        {
          continue;
        }
        if !rec.is_source_phase()
          || chunk_graph.module_to_chunk[importer_idx].map(resolve_chunk) != Some(final_host)
        {
          return true;
        }
        // `create_entry_facade` can later move an unwrapped CJS entry out of `final_host`.
        if is_cjs_output
          && importer.exports_kind.is_commonjs()
          && self.link_output.metas[importer_idx].wrap_kind().is_none()
          && matches!(
            chunk_graph.chunk_table[final_host].kind,
            ChunkKind::EntryPoint { module, .. } if module == importer_idx
          )
        {
          let live_chunks = *live_chunk_count.get_or_insert_with(|| {
            chunk_graph.chunk_table.indices().filter(|&idx| chunk_graph.chunk_is_live(idx)).count()
          });
          if live_chunks.saturating_sub(removed_chunks) > 1 {
            return true;
          }
        }
      }
    }
    false
  }

  /// Namespace symbols by default reference all exported symbols from the module.
  /// To preserve dynamic import tree shaking, we should only include symbols that were actually used during the linking stage.
  /// This ensures that including a namespace symbol doesn't inadvertently add unused exported symbols
  pub(super) fn narrow_namespace_stmt_to_used_symbols(
    &mut self,
    entry_module_idx: ModuleIdx,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) {
    let runtime_module_idx = self.link_output.runtime.id();
    let wrap_kind = self.link_output.metas[entry_module_idx].wrap_kind();
    if self.link_output.module_table[entry_module_idx].as_normal().is_none() {
      return;
    }
    // For CJS modules, we don't need to include `__exportAll` and the namespace symbols.
    // Instead, we should include the wrapper_ref (`require_xxx`), which will be handled
    // in the `include_simulated_facade_namespace` call.
    if !matches!(wrap_kind, WrapKind::Cjs) {
      let dynamically_read_names = self.link_output.metas[entry_module_idx]
        .dynamically_read_export_names(
          self.link_output.dynamic_import_exports_usage_map.get(&entry_module_idx),
        );
      let dynamically_read = dynamically_read_names.map(|names| {
        let meta = &self.link_output.metas[entry_module_idx];
        names
          .iter()
          .filter_map(|name| meta.resolved_exports.get(name))
          .map(|export| self.link_output.symbol_db.canonical_ref_for(export.symbol_ref))
          .collect::<FxHashSet<SymbolRef>>()
      });
      // Filter in place to avoid cloning
      self.link_output.stmt_infos[entry_module_idx][StmtInfos::NAMESPACE_STMT_IDX]
        .referenced_symbols
        .retain(|item| match item {
          rolldown_common::SymbolOrMemberExprRef::Symbol(symbol_ref) => {
            // module namespace symbol requires `__exportAll` runtime helper
            symbol_ref.owner == runtime_module_idx
              || (used_symbol_refs_builder.contains(symbol_ref)
                && dynamically_read.as_ref().is_none_or(|read| {
                  read.contains(&self.link_output.symbol_db.canonical_ref_for(*symbol_ref))
                }))
          }
          rolldown_common::SymbolOrMemberExprRef::MemberExpr(_member_expr_ref) => true,
        });
    }
  }

  /// Replay the link-stage inclusion semantics: side-effectful statements of
  /// user-declared side-effect-free modules join only through body demand.
  /// Already-included statements make the replayed edges no-ops.
  /// When `f` returns `true`, the `__exportAll` runtime helper is included as well.
  pub(super) fn replay_link_stage_inclusion(
    &mut self,
    used_symbol_refs_builder: &mut UsedSymbolRefsBuilder,
    f: impl FnOnce(&mut IncludeContext<'_>) -> bool,
  ) {
    let (mut stmt_info_included_vec, mut module_included_vec, mut module_namespace_reason_vec) =
      linking_metadata_vec_to_included_info(&mut self.link_output.metas);

    let body_demand_keys = compute_body_demand_keys(
      &self.link_output.module_table.modules,
      &self.link_output.stmt_infos,
      &self.link_output.symbol_db,
      self.options.treeshake.is_some(),
      &self.link_output.user_defined_entry_modules,
    );

    let runtime = &self.link_output.runtime;
    let context = &mut IncludeContext::new(
      &self.link_output.module_table.modules,
      &self.link_output.stmt_infos,
      &self.link_output.symbol_db,
      &mut stmt_info_included_vec,
      &mut module_included_vec,
      self.link_output.runtime.id(),
      &self.link_output.metas,
      used_symbol_refs_builder,
      &mut self.link_output.used_external_symbols,
      &self.link_output.global_constant_symbol_map,
      self.options,
      &self.link_output.normal_symbol_exports_chain_map,
      &mut module_namespace_reason_vec,
      &self.link_output.user_defined_entry_modules,
      &body_demand_keys,
      self.link_output.has_enum_inlining,
      false,
    );

    if f(context) {
      include_runtime_symbol(context, runtime, RuntimeHelper::ExportAll);
    }

    // Restore the included info before materializing the runtime chunk, because
    // this replay may be the first pass that includes a runtime helper.
    included_info_to_linking_metadata_vec(
      &mut self.link_output.metas,
      stmt_info_included_vec,
      &module_included_vec,
      &module_namespace_reason_vec,
    );
  }
}

/// Include the symbols an absorbed dynamic entry needs so its chunk can simulate the removed
/// facade. Returns whether the namespace object was included — the caller then owes the
/// chunk-level `__exportAll` bookkeeping (`depended_runtime_helper`) and must make
/// [`GenerateStage::replay_link_stage_inclusion`]'s closure return `true`.
pub(super) fn include_simulated_facade_namespace(
  context: &mut IncludeContext<'_>,
  entry_module_idx: ModuleIdx,
  include_namespace: bool,
) -> bool {
  let Some(module) = context.modules[entry_module_idx].as_normal() else {
    return false;
  };
  let namespace_object_ref = module.namespace_object_ref;
  let wrap_kind = context.metas[entry_module_idx].wrap_kind();

  // For CJS modules, include the wrapper_ref (require_xxx) instead of namespace
  // and use ToEsm runtime helper instead of ExportAll
  if matches!(wrap_kind, WrapKind::Cjs | WrapKind::Esm) {
    if let Some(wrapper_ref) = context.metas[entry_module_idx].wrapper_ref {
      include_symbol(context, wrapper_ref, SymbolIncludeReason::SimulatedFacadeChunk);
    }
  }
  if include_namespace && matches!(wrap_kind, WrapKind::Esm | WrapKind::None) {
    include_symbol(context, namespace_object_ref, SymbolIncludeReason::SimulatedFacadeChunk);
    context.module_namespace_included_reason[entry_module_idx]
      .insert(ModuleNamespaceIncludedReason::SimulateFacadeChunk);
    true
  } else {
    false
  }
}
