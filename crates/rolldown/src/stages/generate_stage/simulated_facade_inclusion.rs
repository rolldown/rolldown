use rolldown_common::{
  ChunkIdx, ImportKind, ImportRecordMeta, ModuleIdx, ModuleNamespaceIncludedReason, RuntimeHelper,
  StmtInfos, SymbolRef, UsedSymbolRefsBuilder, WrapKind,
};
use rustc_hash::FxHashSet;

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

  /// Whether only `import.source()` calls in `host_chunk`, the chunk that absorbs the dynamic entry
  /// `module_idx`, import it. Each such call reads the `default` export directly
  /// (`LinkingMetadata::source_phase_default_export`), so the chunk needs no namespace object for
  /// the removed facade. Only a derived source module can be the target of a source phase import,
  /// so the check stops at once for other modules. A dropped call (`DeadDynamicImport`) reads
  /// nothing. An importer that tree shaking removed is in no chunk and does not count. See
  /// internal-docs/source-phase-imports/implementation.md.
  pub(super) fn only_same_chunk_source_calls_import(
    &self,
    chunk_graph: &ChunkGraph,
    module_idx: ModuleIdx,
    host_chunk: ChunkIdx,
  ) -> bool {
    let module_table = &self.link_output.module_table;
    let Some(module) = module_table[module_idx].as_normal() else {
      return false;
    };
    if !module.id.is_source_phase() {
      return false;
    }
    if chunk_graph.module_to_chunk[module_idx] != Some(host_chunk)
      || self.link_output.metas[module_idx].source_phase_default_export(module).is_none()
    {
      return false;
    }
    module.dynamic_importers_idx.iter().all(|&importer_idx| {
      let (Some(importer), Some(importer_chunk)) =
        (module_table[importer_idx].as_normal(), chunk_graph.module_to_chunk[importer_idx])
      else {
        return true;
      };
      importer
        .import_records
        .iter()
        .filter(|rec| {
          rec.kind == ImportKind::DynamicImport
            && rec.resolved_module == Some(module_idx)
            && !rec.meta.contains(ImportRecordMeta::DeadDynamicImport)
        })
        .all(|rec| rec.is_source_phase() && importer_chunk == host_chunk)
    })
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
///
/// `include_namespace` is `false` when no `import()` reads the namespace object
/// ([`GenerateStage::only_same_chunk_source_calls_import`]). Then only the wrapper is included.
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
