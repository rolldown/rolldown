use arcstr::ArcStr;
use itertools::Itertools;
use oxc::span::Span;
use oxc_index::{IndexVec, index_vec};
#[cfg(debug_assertions)]
use rolldown_common::common_debug_symbol_ref;
use rolldown_common::{
  ConstExportMeta, DependedRuntimeHelperMap, EcmaViewMeta, EntryPoint, EntryPointKind, FlatOptions,
  ImportKind, ImportRecordIdx, ImportRecordMeta, Module, ModuleIdx, ModuleTable,
  PreserveEntrySignatures, RetainedExportSymbols, RuntimeModuleBrief, StmtInfoIdx, SymbolRef,
  SymbolRefDb, UsedExternalSymbols, UsedSymbolRefsBuilder,
  dynamic_import_usage::DynamicImportExportsUsage,
};
use rolldown_error::Diagnostics;
#[cfg(target_family = "wasm")]
use rolldown_utils::rayon::IteratorExt as _;
use rolldown_utils::{
  indexmap::{FxIndexMap, FxIndexSet},
  rayon::{IntoParallelRefIterator, IntoParallelRefMutIterator, ParallelIterator},
};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  SharedOptions,
  stages::link_stage::tree_shaking::determine_side_effects::ScanTimeSideEffects,
  type_alias::{IndexEcmaAst, IndexStmtInfos},
  types::{
    linking_metadata::{LinkingMetadata, LinkingMetadataVec},
    member_read_star_reexport_path::{MemberReadStarReexportPath, StarReexportPath},
  },
};

use super::scan_stage::NormalizedScanStageOutput;

mod bind_imports_and_exports;
mod compute_tla;
mod create_exports_for_ecma_modules;
mod cross_module_optimization;
mod determine_module_exports_kind;
mod drop_fetched_lazy_routes;
mod generate_lazy_export;
mod patch_module_dependencies;
mod promote_deferred_write_constants;
mod prune_constant_branches;
mod reference_needed_symbols;
mod refine_stmt_side_effects;
mod sort_modules;
mod tree_shaking;

pub use tree_shaking::{
  IncludeContext, ModuleInclusionVec, ModuleNamespaceReasonVec, StmtInclusionVec,
  SymbolIncludeReason, compute_body_demand_keys, include_runtime_symbol, include_symbol,
};
mod wrapping;

/// Information about safely merged CJS namespaces for a module
#[derive(Debug, Default, Clone)]
pub struct SafelyMergeCjsNsInfo {
  /// Namespace symbol refs that can be merged into a single binding
  pub namespace_refs: Vec<SymbolRef>,
  /// Whether this CJS module needs `__toESM` interop (has namespace or default imports)
  pub needs_interop: bool,
}

#[derive(Debug)]
pub struct LinkStageOutput {
  pub module_table: ModuleTable,
  pub entries: FxIndexMap<ModuleIdx, Vec<EntryPoint>>,
  pub sorted_modules: Vec<ModuleIdx>,
  /// Through an import cycle, a module can reach a module with a higher `exec_order`. Only the
  /// modules from this `exec_order` on can reach the module. `u32::MAX`: no such cycle.
  pub reachable_since: IndexVec<ModuleIdx, u32>,
  pub metas: LinkingMetadataVec,
  pub symbol_db: SymbolRefDb,
  /// Per-module statement-info table; see `LinkStage.stmt_infos`.
  pub stmt_infos: IndexStmtInfos,
  pub runtime: RuntimeModuleBrief,
  pub diagnostics: Diagnostics,
  pub used_external_symbols: UsedExternalSymbols,
  /// `ImportRecord::namespace_ref` symbols (for bundled CJS imports and lazy deferred-closure
  /// external imports) reached by at least one surviving whole-namespace read (`* as ns` /
  /// `export * as ns`, not only through a property `namespace_alias`). Used to decide bit `2`
  /// (`Symbol.toStringTag: 'Module'`) on `__toESM` / `__toESMCached` calls.
  pub exposed_import_record_namespaces: FxHashSet<SymbolRef>,
  /// See [`RetainedExportSymbols`]; empty until the generate stage projects it.
  pub retained_export_symbols: RetainedExportSymbols,
  pub dynamic_import_exports_usage_map: FxHashMap<ModuleIdx, DynamicImportExportsUsage>,
  pub safely_merge_cjs_ns_map: FxHashMap<ModuleIdx, SafelyMergeCjsNsInfo>,
  pub external_import_namespace_merger: FxHashMap<ModuleIdx, FxIndexSet<SymbolRef>>,
  pub external_import_source_merger: FxHashMap<ModuleIdx, FxIndexSet<SymbolRef>>,
  /// https://rollupjs.org/plugin-development/#this-emitfile
  /// Used to store `preserveSignature` specified with `this.emitFile` in plugins.
  pub overrode_preserve_entry_signature_map: FxHashMap<ModuleIdx, PreserveEntrySignatures>,
  pub async_fallback_importers: Vec<ModuleIdx>,
  pub entry_point_to_reference_ids: FxHashMap<EntryPoint, Vec<ArcStr>>,
  pub global_constant_symbol_map: FxHashMap<SymbolRef, ConstExportMeta>,
  pub normal_symbol_exports_chain_map: FxHashMap<SymbolRef, Vec<SymbolRef>>,
  pub star_reexport_records_by_imported_symbol: FxHashMap<SymbolRef, Vec<StarReexportPath>>,
  pub member_read_star_reexport_paths: Vec<MemberReadStarReexportPath>,
  /// See `IncludeContext::kept_inlined_constant_reads`.
  pub kept_inlined_constant_reads: FxHashSet<SymbolRef>,
  /// See `IncludeContext::inlined_constant_folded_owners`.
  pub inlined_constant_folded_owners: FxHashMap<SymbolRef, FxIndexSet<ModuleIdx>>,
  pub user_defined_entry_modules: FxHashSet<ModuleIdx>,
  /// Redirected dynamic `import.source()` calls `(importer_idx, rec_idx)` → original builtin
  /// `preserve`/`default-import` wrapper module `ModuleIdx`.
  /// See internal-docs/source-phase-imports/implementation.md.
  pub direct_wasm_source_dynamic_imports: FxHashMap<(ModuleIdx, ImportRecordIdx), ModuleIdx>,
  /// True if any module has enum member values to inline. Computed once to avoid
  /// repeated full module table scans.
  pub has_enum_inlining: bool,
}

#[derive(Debug)]
pub struct LinkStage<'a> {
  pub module_table: ModuleTable,
  pub entries: FxIndexMap<ModuleIdx, Vec<EntryPoint>>,
  pub symbols: SymbolRefDb,
  /// Per-module runtime-helper-dependency map. Detached from `EcmaView` so the
  /// parallel walk in `reference_needed_symbols` can mutate it through `&mut`
  /// from a zipped iterator without aliasing tricks.
  pub depended_runtime_helper: IndexVec<ModuleIdx, DependedRuntimeHelperMap>,
  /// Per-module statement-info table. Detached from `EcmaView` at `LinkStage::new`
  /// (the field on `EcmaView` is left as an empty placeholder) so the parallel
  /// walk in `reference_needed_symbols` can mutate it through `&mut` from a
  /// zipped iterator without aliasing tricks. Threaded through `LinkStageOutput`
  /// to the generate stage and module finalizers, which used to read
  /// `module.stmt_infos` directly.
  pub stmt_infos: IndexStmtInfos,
  pub runtime: RuntimeModuleBrief,
  pub sorted_modules: Vec<ModuleIdx>,
  pub reachable_since: IndexVec<ModuleIdx, u32>,
  pub metas: LinkingMetadataVec,
  pub diagnostics: Diagnostics,
  pub ast_table: IndexEcmaAst,
  pub options: &'a SharedOptions,
  pub used_symbol_refs_builder: UsedSymbolRefsBuilder,
  pub used_external_symbols: UsedExternalSymbols,
  pub exposed_import_record_namespaces: FxHashSet<SymbolRef>,
  pub safely_merge_cjs_ns_map: FxHashMap<ModuleIdx, SafelyMergeCjsNsInfo>,
  /// Filled in by `create_exports_for_ecma_modules`.
  pub dynamic_import_exports_usage_map: FxHashMap<ModuleIdx, DynamicImportExportsUsage>,
  pub normal_symbol_exports_chain_map: FxHashMap<SymbolRef, Vec<SymbolRef>>,
  pub star_reexport_records_by_imported_symbol: FxHashMap<SymbolRef, Vec<StarReexportPath>>,
  pub member_read_star_reexport_paths: Vec<MemberReadStarReexportPath>,
  pub kept_inlined_constant_reads: FxHashSet<SymbolRef>,
  /// See `IncludeContext::inlined_constant_folded_owners`.
  pub inlined_constant_folded_owners: FxHashMap<SymbolRef, FxIndexSet<ModuleIdx>>,
  pub external_import_namespace_merger: FxHashMap<ModuleIdx, FxIndexSet<SymbolRef>>,
  pub external_import_source_merger: FxHashMap<ModuleIdx, FxIndexSet<SymbolRef>>,
  pub overrode_preserve_entry_signature_map: FxHashMap<ModuleIdx, PreserveEntrySignatures>,
  pub async_fallback_importers: Vec<ModuleIdx>,
  pub entry_point_to_reference_ids: FxHashMap<EntryPoint, Vec<ArcStr>>,
  pub global_constant_symbol_map: FxHashMap<SymbolRef, ConstExportMeta>,
  /// Imports whose binding lazy barrel left uncertain by skipping a record they depend on.
  pub lazy_barrel_uncertain_bindings: Vec<SymbolRef>,
  pub flat_options: FlatOptions,
  pub user_defined_entry_modules: FxHashSet<ModuleIdx>,
  pub direct_wasm_source_dynamic_imports: FxHashMap<(ModuleIdx, ImportRecordIdx), ModuleIdx>,
  pub tla_module_count: usize,
  /// Centralized map of modules that use top-level `await` → span of the
  /// first TLA keyword. Populated during the scan stage.
  pub tla_keyword_span_map: FxHashMap<ModuleIdx, Span>,
  /// Computed during `include_statements`, reused when building `LinkStageOutput`.
  pub has_enum_inlining: bool,
  /// The writer statements of each constant that `promote_deferred_write_constants` added.
  promoted_constant_writers: Vec<(ModuleIdx, Vec<StmtInfoIdx>)>,
  /// Module side-effect verdicts as the scan stage left them. See
  /// `recompute_analyzed_side_effects`.
  pub scan_time_side_effects: IndexVec<ModuleIdx, ScanTimeSideEffects>,
  /// Modules in which a link pass relaxed statement flags after `determine_side_effects` ran.
  pub relaxed_side_effect_modules: FxHashSet<ModuleIdx>,
  /// Lazily computed static-import components for entry-independent constant lookups.
  import_cycles: refine_stmt_side_effects::ImportCycles,
}

impl<'a> LinkStage<'a> {
  pub fn new(mut scan_stage_output: NormalizedScanStageOutput, options: &'a SharedOptions) -> Self {
    scan_stage_output.symbol_ref_db.begin_link();
    // since constant export is spared in most of time, aggregate them would make searching more efficient
    let constant_symbol_map = if options.optimization.is_inline_const_enabled() {
      scan_stage_output
        .module_table
        .modules
        .par_iter_mut()
        .filter_map(|m| {
          let m = m.as_normal_mut()?;
          Some(std::mem::take(&mut m.constant_export_map).into_iter().map(|(symbol_id, v)| {
            let symbol_ref = SymbolRef { owner: m.idx, symbol: symbol_id };
            (symbol_ref, v)
          }))
        })
        .flatten_iter()
        .collect::<FxHashMap<SymbolRef, ConstExportMeta>>()
    } else {
      FxHashMap::default()
    };

    // Redirect live `import.source()` calls targeting untouched builtin `preserve` /
    // `default-import` wasm wrappers directly to the wrapper's external asset placeholder, so
    // code splitting does not emit an extra wrapper chunk and `codeSplitting: false` does not
    // hoist a static `import source` / `import` declaration to the importer's top level.
    // See internal-docs/source-phase-imports/implementation.md.
    let direct_wasm_source_dynamic_imports = redirect_builtin_wasm_source_dynamic_imports(
      &mut scan_stage_output.module_table,
      &mut scan_stage_output.entry_points,
    );

    // We need to preserve the original order of user defined entry points.
    let mut rest = scan_stage_output
      .entry_points
      .extract_if(0.., |item| !matches!(item.kind, EntryPointKind::UserDefined))
      .collect_vec();

    rest.sort_by_cached_key(|item| {
      (item.kind, scan_stage_output.module_table.modules[item.idx].id().as_str())
    });

    scan_stage_output.entry_points.extend(rest);

    let module_count = scan_stage_output.module_table.modules.len();
    let stmt_infos = std::mem::take(&mut scan_stage_output.stmt_infos);
    let modules_ref = &scan_stage_output.module_table.modules;
    let stmt_infos_ref = &stmt_infos;

    let build_side_effect = |module: &rolldown_common::Module| ScanTimeSideEffects {
      side_effects: *module.side_effects(),
      stmt_info_count: stmt_infos_ref[module.idx()].len(),
    };
    let build_meta = |module: &rolldown_common::Module| {
      let mut meta = LinkingMetadata::default();
      meta.dependencies = module
        .import_records()
        .iter()
        .filter_map(|rec| match rec.kind {
          // Dynamically imported modules are included automatically by `include_statements`
          // when code splitting is disabled (`codeSplitting: false`).
          //
          // HotAccept is an HMR-only edge that should be filtered out here.
          // NewUrl needs at most the emitted asset's filename; it never executes the target
          // module. See internal-docs/plugin-asset-module/implementation.md.
          ImportKind::DynamicImport
          | ImportKind::Require
          | ImportKind::HotAccept
          | ImportKind::NewUrl => None,
          // A source phase import of a bundled module has no side effects (Principle 6 of
          // internal-docs/source-phase-imports/design.md). A derived source module runs only
          // when code reads its `default` export, and then `patch_module_dependencies` adds the
          // owner of that symbol as a dependency. Without tree shaking, every source phase
          // import stays, so the edge stays too. An external stays a dependency, as for an
          // evaluation import.
          _ if rec.is_source_phase()
            && options.treeshake.is_some()
            && rec.resolved_module.is_some_and(|idx| !modules_ref[idx].is_external()) =>
          {
            None
          }
          _ => rec.resolved_module,
        })
        .collect();
      meta.star_exports_from_external_modules = module
        .as_normal()
        .map_or(vec![], |inner| inner.star_exports_from_external_modules(modules_ref).collect());
      meta
    };

    let (scan_time_side_effects, metas) = if module_count >= 256 {
      let (side_effects_vec, metas_vec): (Vec<_>, Vec<_>) = modules_ref
        .par_iter()
        .map(|module| (build_side_effect(module), build_meta(module)))
        .unzip();
      (IndexVec::from_vec(side_effects_vec), IndexVec::from_vec(metas_vec))
    } else {
      (
        modules_ref.iter().map(build_side_effect).collect::<IndexVec<ModuleIdx, _>>(),
        modules_ref.iter().map(build_meta).collect::<IndexVec<ModuleIdx, _>>(),
      )
    };

    Self {
      sorted_modules: Vec::new(),
      reachable_since: index_vec![u32::MAX; module_count],
      scan_time_side_effects,
      relaxed_side_effect_modules: FxHashSet::default(),
      import_cycles: refine_stmt_side_effects::ImportCycles::default(),
      global_constant_symbol_map: constant_symbol_map,
      depended_runtime_helper: index_vec![
        DependedRuntimeHelperMap::default();
        module_count
      ],
      // `stmt_infos` is produced by the scan stage on the side (in
      // `NormalizedScanStageOutput.stmt_infos`) rather than living on each
      // `EcmaView`, so we can move it directly here.
      stmt_infos,
      metas,
      module_table: scan_stage_output.module_table,
      entries: {
        let mut entries: FxIndexMap<ModuleIdx, Vec<EntryPoint>> = FxIndexMap::default();
        for entry in scan_stage_output.entry_points {
          entries.entry(entry.idx).or_default().push(entry);
        }
        entries
      },
      symbols: scan_stage_output.symbol_ref_db,
      runtime: scan_stage_output.runtime,
      diagnostics: scan_stage_output.warnings.into(),
      ast_table: scan_stage_output.index_ecma_ast,
      dynamic_import_exports_usage_map: FxHashMap::default(),
      options,
      used_symbol_refs_builder: UsedSymbolRefsBuilder::default(),
      used_external_symbols: UsedExternalSymbols::default(),
      exposed_import_record_namespaces: FxHashSet::default(),
      safely_merge_cjs_ns_map: FxHashMap::default(),
      normal_symbol_exports_chain_map: FxHashMap::default(),
      star_reexport_records_by_imported_symbol: FxHashMap::default(),
      member_read_star_reexport_paths: Vec::new(),
      kept_inlined_constant_reads: FxHashSet::default(),
      inlined_constant_folded_owners: FxHashMap::default(),
      lazy_barrel_uncertain_bindings: Vec::new(),
      external_import_namespace_merger: FxHashMap::default(),
      external_import_source_merger: FxHashMap::default(),
      overrode_preserve_entry_signature_map: scan_stage_output
        .overrode_preserve_entry_signature_map,
      async_fallback_importers: scan_stage_output.async_fallback_importers,
      entry_point_to_reference_ids: scan_stage_output.entry_point_to_reference_ids,
      flat_options: scan_stage_output.flat_options,
      user_defined_entry_modules: scan_stage_output.user_defined_entry_modules,
      direct_wasm_source_dynamic_imports,
      tla_module_count: scan_stage_output.tla_module_count,
      tla_keyword_span_map: scan_stage_output.tla_keyword_span_map,
      has_enum_inlining: false,
      promoted_constant_writers: Vec::new(),
    }
  }

  #[tracing::instrument(level = "debug", skip_all)]
  pub fn link(mut self) -> (LinkStageOutput, IndexEcmaAst, UsedSymbolRefsBuilder) {
    self.sort_modules();
    if self.options.experimental.is_import_defer_enabled() {
      self.mark_tla_before_tree_shaking();
    }
    self.determine_module_exports_kind();
    self.determine_safely_merge_cjs_ns();
    let (deferred_esm_targets, dominated_modules) = self.wrap_modules();
    self.generate_lazy_export();
    self.create_deferred_namespaces(&deferred_esm_targets);
    self.normalize_dynamic_cjs_star_reexports();
    self.determine_side_effects();
    self.bind_imports_and_exports();
    self.create_exports_for_ecma_modules();
    self.promote_deferred_write_constants();
    self.exclude_cyclic_vars_from_inline_const();
    let unreachable_import_expression_node_ids = self.cross_module_optimization();
    self.exclude_jsx_element_names_from_inline_const();
    self.refine_stmt_side_effects_with_imported_constants();
    // The passes above only relax statement flags. Module verdicts must follow before
    // `reference_needed_symbols` derives import flags from them.
    self.recompute_analyzed_side_effects();
    if self.options.experimental.is_import_defer_enabled() {
      self.reference_deferred_completions();
    }
    self.reference_needed_symbols();
    self.prune_constant_branches();
    self.drop_fetched_lazy_routes();
    let dominator_refs = self.reference_tracked_dominators(&dominated_modules);
    self.include_statements(&unreachable_import_expression_node_ids);
    self.unreference_tracked_dominators(dominator_refs);
    if self.options.experimental.is_import_defer_enabled() {
      self.contract_tracked_dependencies();
    }
    self.assert_promoted_writers_excluded();
    self.check_lazy_barrel_uncertain_bindings();
    self.mark_lazy_namespace_externals();
    self.patch_module_dependencies();

    tracing::trace!(
      modules = self.metas.len(),
      included_modules = self.metas.iter().filter(|meta| meta.is_included).count(),
      resolved_exports = self.metas.iter().map(|meta| meta.resolved_exports.len()).sum::<usize>(),
      "link metadata ready"
    );

    (
      LinkStageOutput {
        module_table: self.module_table,
        entries: self.entries,
        sorted_modules: self.sorted_modules,
        reachable_since: self.reachable_since,
        metas: self.metas,
        symbol_db: self.symbols,
        stmt_infos: self.stmt_infos,
        runtime: self.runtime,
        diagnostics: self.diagnostics,
        used_external_symbols: self.used_external_symbols,
        exposed_import_record_namespaces: self.exposed_import_record_namespaces,
        retained_export_symbols: RetainedExportSymbols::default(),
        dynamic_import_exports_usage_map: self.dynamic_import_exports_usage_map,
        safely_merge_cjs_ns_map: self.safely_merge_cjs_ns_map,
        external_import_namespace_merger: self.external_import_namespace_merger,
        external_import_source_merger: self.external_import_source_merger,
        overrode_preserve_entry_signature_map: self.overrode_preserve_entry_signature_map,
        async_fallback_importers: self.async_fallback_importers,
        entry_point_to_reference_ids: self.entry_point_to_reference_ids,
        global_constant_symbol_map: self.global_constant_symbol_map,
        normal_symbol_exports_chain_map: self.normal_symbol_exports_chain_map,
        star_reexport_records_by_imported_symbol: self.star_reexport_records_by_imported_symbol,
        member_read_star_reexport_paths: self.member_read_star_reexport_paths,
        kept_inlined_constant_reads: self.kept_inlined_constant_reads,
        inlined_constant_folded_owners: self.inlined_constant_folded_owners,
        user_defined_entry_modules: self.user_defined_entry_modules,
        direct_wasm_source_dynamic_imports: self.direct_wasm_source_dynamic_imports,
        has_enum_inlining: self.has_enum_inlining,
      },
      self.ast_table,
      self.used_symbol_refs_builder,
    )
  }

  /// A helper function used to debug symbol in link process
  /// given any `SymbolRef` the function will return the string representation of the symbol
  /// format: `${stable_id} -> ${symbol_name}`
  #[cfg(debug_assertions)]
  #[cfg_attr(debug_assertions, expect(unused))]
  pub fn debug_symbol_ref(&self, symbol_ref: SymbolRef) -> String {
    common_debug_symbol_ref(symbol_ref, &self.module_table.modules, &self.symbols)
  }
}

/// Redirects dynamic `import.source()` records targeting untouched builtin `preserve` /
/// `default-import` wasm wrapper modules to their external asset placeholder modules, and drops
/// dynamic entry points that are only kept alive by those redirected calls.
fn redirect_builtin_wasm_source_dynamic_imports(
  module_table: &mut ModuleTable,
  entry_points: &mut Vec<EntryPoint>,
) -> FxHashMap<(ModuleIdx, ImportRecordIdx), ModuleIdx> {
  let wrapper_to_external: FxHashMap<ModuleIdx, ModuleIdx> = module_table
    .modules
    .iter()
    .filter_map(Module::as_normal)
    .filter(|module| module.meta.contains(EcmaViewMeta::BuiltinWasmSourceWrapper))
    .filter_map(|module| {
      let ext_idx = module.import_records.first()?.resolved_module?;
      module_table[ext_idx].is_external().then_some((module.idx, ext_idx))
    })
    .collect();

  if wrapper_to_external.is_empty() {
    return FxHashMap::default();
  }

  let mut redirected = FxHashMap::default();
  for module in module_table.modules.iter_mut().filter_map(Module::as_normal_mut) {
    let importer_idx = module.idx;
    for (rec_idx, rec) in module.import_records.iter_mut_enumerated() {
      if rec.kind == ImportKind::DynamicImport
        && rec.is_source_phase()
        && let Some(wrapper_idx) = rec.resolved_module
        && let Some(&ext_idx) = wrapper_to_external.get(&wrapper_idx)
      {
        rec.resolved_module = Some(ext_idx);
        rec.meta.insert(ImportRecordMeta::DirectWasmSourceDynamicImport);
        redirected.insert((importer_idx, rec_idx), wrapper_idx);
      }
    }
  }

  if !redirected.is_empty() {
    entry_points.retain_mut(|entry| {
      if entry.kind != EntryPointKind::DynamicImport
        || !wrapper_to_external.contains_key(&entry.idx)
      {
        return true;
      }
      entry.related_stmt_infos.retain(|(importer_idx, _, _, rec_idx)| {
        !redirected.contains_key(&(*importer_idx, *rec_idx))
      });
      !entry.related_stmt_infos.is_empty()
    });
  }

  redirected
}
