use itertools::Itertools;
use oxc::semantic::{NodeId, ReferenceId, SymbolId};
use oxc_index::IndexVec;
use rolldown_common::{
  ConstExportMeta, EcmaViewMeta, ExportsKind, ExternalInteropUse, GetLocalDb, ImportKind,
  ImportRecordIdx, ImportRecordMeta, IndexModules, MemberExprRef, Module, ModuleIdx,
  ModuleNamespaceIncludedReason, ModuleTable, ModuleType, NormalModule, NormalizedBundlerOptions,
  RUNTIME_MODULE_ID, RuntimeHelper, StmtEvalFlags, StmtInfo, StmtInfoIdx, StmtInfoMeta, StmtInfos,
  SymbolOrMemberExprRef, SymbolRef, SymbolRefDb, UsedExternalSymbols, UsedSymbolRefsBuilder,
  WrapKind, is_lazy_proxy, side_effects::DeterminedSideEffects,
};
#[cfg(not(target_family = "wasm"))]
use rolldown_utils::rayon::IndexedParallelIterator;
use rolldown_utils::rayon::{
  IntoParallelRefIterator, IntoParallelRefMutIterator, ParallelIterator,
};

use rolldown_utils::IndexBitSet;
use rolldown_utils::indexmap::{FxIndexMap, FxIndexSet};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  stages::link_stage::LinkStage,
  type_alias::{IndexEcmaAst, IndexStmtInfos},
  types::linking_metadata::LinkingMetadataVec,
  utils::{
    external_import_interop::import_record_needs_interop,
    reachable_namespace_bindings::{ModuleReachableExposure, analyze_module_reachable_exposure},
  },
};

use super::{
  dynamic_entries::is_dropped_source_phase_call,
  on_demand::{
    compute_body_demand_keys, is_gated_side_effect_stmt, side_effects_included_on_demand,
  },
  passes::{
    collect_depended_runtime_helpers, include_runtime_symbol, preserve_reexported_interfaces,
  },
};

pub type StmtInclusionVec = IndexVec<ModuleIdx, IndexBitSet<StmtInfoIdx>>;
pub type ModuleInclusionVec = IndexBitSet<ModuleIdx>;
pub type ModuleNamespaceReasonVec = IndexVec<ModuleIdx, ModuleNamespaceIncludedReason>;

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy)]
    pub struct SymbolIncludeReason: u8 {
        const Normal = 1;
        const EntryExport = 1 << 1;
        /// See `has_dynamic_exports` in [`crate::types::linking_metadata::LinkingMetadata`]
        /// 1. https://github.com/rolldown/rolldown/blob/8bc7dca5a09047b6b494e3fa7b6b7564aa465372/crates/rolldown/src/stages/link_stage/reference_needed_symbols.rs?plain=1#L122-L134
        /// 2. https://github.com/rolldown/rolldown/blob/8bc7dca5a09047b6b494e3fa7b6b7564aa465372/crates/rolldown/src/stages/link_stage/reference_needed_symbols.rs?plain=1#L188-L197
        const ReExportDynamicExports = 1 << 2;
        /// After transforming a JSON module to an ESM module, a default export is created that
        /// references all top-level properties of the JSON object. This flag tracks whether a
        /// property is being referenced by the export default object itself (self-reference).
        /// If a top-level property is only referenced by the export default object and not by
        /// any outer modules, it can be safely inlined in the final output.
        const JsonDefaultExportSelfReference = 1 << 3;
        /// Indicates that a symbol is included because it is used by a simulated facade chunk.
        /// Currently only used to track namespace symbol inclusion.
        /// https://github.com/rolldown/rolldown/blob/d6d65f9080e427cd9feef56eb7a110fbcf6c1414/crates/rolldown/src/stages/generate_stage/chunk_optimizer.rs#L422
        const SimulatedFacadeChunk = 1 << 4;
    }
}

const SYM_VISITED: u8 = 1 << 5;
const SYM_CJS_CHECKED: u8 = 1 << 6;
const SYM_FORWARDING_RETAINED: u8 = 1 << 7;

/// Converts `SymbolIncludeReason` into a monotone 5-bit mask where 1-bits always represent
/// strictly broader inclusion obligations (inverting negative modifier flags like
/// `SimulatedFacadeChunk` and `JsonDefaultExportSelfReference`).
#[inline]
fn effective_reason_mask(reason: SymbolIncludeReason) -> u8 {
  let mut mask = 0u8;
  if !reason.contains(SymbolIncludeReason::SimulatedFacadeChunk) {
    mask |= 1 << 0;
  }
  if !reason.contains(SymbolIncludeReason::JsonDefaultExportSelfReference) {
    mask |= 1 << 1;
  }
  if reason.intersects(SymbolIncludeReason::Normal | SymbolIncludeReason::EntryExport) {
    mask |= 1 << 2;
  }
  if reason.contains(SymbolIncludeReason::EntryExport) {
    mask |= 1 << 3;
  }
  if reason.contains(SymbolIncludeReason::ReExportDynamicExports) {
    mask |= 1 << 4;
  }
  mask
}

/// Dense flat per-symbol state table avoiding repeated hash-map lookups and queue pushes on hot
/// shared symbols (such as `jsx` or `React` referenced tens of thousands of times).
pub(in crate::stages) struct SymbolInclusionCache {
  module_offsets: Vec<u32>,
  symbol_state: Vec<u8>,
}

impl SymbolInclusionCache {
  fn new(symbols: &SymbolRefDb) -> Self {
    let inner = symbols.inner();
    let mut module_offsets = Vec::with_capacity(inner.len() + 1);
    let mut total = 0u32;
    for db in inner {
      module_offsets.push(total);
      if let Some(db) = db {
        #[expect(clippy::cast_possible_truncation)]
        {
          total += db.classic_data.len() as u32;
        }
      }
    }
    module_offsets.push(total);
    Self { module_offsets, symbol_state: vec![0u8; total as usize] }
  }

  #[inline]
  fn idx_of(&self, sym: SymbolRef) -> Option<usize> {
    let owner = sym.owner.index();
    let start = *self.module_offsets.get(owner)? as usize;
    let end = *self.module_offsets.get(owner + 1)? as usize;
    let idx = start + sym.symbol.index();
    (idx < end).then_some(idx)
  }
}

pub struct IncludeContext<'a> {
  pub modules: &'a IndexModules,
  /// Per-module statement-info table, detached from `EcmaView` and held on
  /// `LinkStage` for the duration of the link/generate stages.
  pub stmt_infos: &'a IndexStmtInfos,
  pub ast_table: Option<&'a mut IndexEcmaAst>,
  pub symbols: &'a SymbolRefDb,
  pub is_included_vec: &'a mut StmtInclusionVec,
  pub is_module_included_vec: &'a mut ModuleInclusionVec,
  pub tree_shaking: bool,
  pub inline_const_smart: bool,
  pub has_enum_inlining: bool,
  pub runtime_idx: ModuleIdx,
  pub metas: &'a LinkingMetadataVec,
  pub used_symbol_refs_builder: &'a mut UsedSymbolRefsBuilder,
  pub used_external_symbols: &'a mut UsedExternalSymbols,
  pub exposed_import_record_namespaces: &'a mut FxHashSet<SymbolRef>,
  pub constant_symbol_map: &'a FxHashMap<SymbolRef, ConstExportMeta>,
  pub options: &'a NormalizedBundlerOptions,
  pub normal_symbol_exports_chain_map: &'a FxHashMap<SymbolRef, Vec<SymbolRef>>,
  /// It is necessary since we can't mutate `module.meta` during the tree shaking process.
  /// see [rolldown_common::ecmascript::ecma_view::EcmaViewMeta]
  pub bailout_cjs_tree_shaking_modules: FxHashSet<ModuleIdx>,
  /// Cache for [`external_importer_modes`], keyed by external module.
  pub external_importer_modes: FxHashMap<ModuleIdx, ExternalInteropUse>,
  /// Per-module index of lazy external `ImportRecord::namespace_ref`s (with `ImportsNamespace`)
  /// inside `wrapped_by_import_defer` modules in CommonJS output, built once per owner module so
  /// checking live locals stays O(1) instead of rescanning `import_records`.
  pub deferred_external_namespace_refs: FxHashMap<ModuleIdx, FxHashSet<SymbolRef>>,
  /// Lazily computed per-module reachable body reads and unshadowed direct `eval` visibility,
  /// populated only for modules that have direct `eval` or a body reference to a namespace-exposing
  /// binding.
  pub module_reachable_exposure: FxHashMap<ModuleIdx, Option<ModuleReachableExposure>>,
  /// Cache for whether the module that declares an inlined constant, or one of its dependencies,
  /// has side effects (see [`handle_include_symbol`]), keyed by that module.
  pub inlined_constant_owner_side_effects: FxHashMap<ModuleIdx, bool>,
  /// The reads of inlined constants whose declaring module the bypass keeps, as the binding read
  /// (an import binding, or the resolved member of `ns.SIZE`) and its canonical symbol. Order
  /// wrapping reads them in `collect_frozen_reexport_usage`.
  pub kept_inlined_constant_reads: FxHashSet<SymbolRef>,
  /// The canonical symbol of an inlined constant to the modules that a read of it keeps, other
  /// than the module that declares it: a later `inlineConst` pass folded their constants into its
  /// value. Each module whose included code reads the constant loads them, so the key is the
  /// constant and not the binding read: `ns.SIZE` resolves to the declaring module's own symbol.
  /// See internal-docs/inline-const/design.md.
  pub inlined_constant_folded_owners: FxHashMap<SymbolRef, FxIndexSet<ModuleIdx>>,
  pub pending_dynamic_entries: FxIndexSet<ModuleIdx>,
  pub module_namespace_included_reason: &'a mut ModuleNamespaceReasonVec,
  pub json_module_none_self_reference_included_symbol: FxHashMap<ModuleIdx, FxHashSet<SymbolRef>>,
  /// User-defined entry modules (static and emitted, NOT dynamic). Exempt from
  /// on-demand side-effect inclusion: they are the requested program. Dynamic
  /// entries join through namespace/own-export body demand instead.
  pub entry_module_idxs: &'a FxHashSet<ModuleIdx>,
  /// Body-demand key (a module's own export or namespace object) -> the module whose gated
  /// side-effect statements using that key demands (see
  /// [`side_effects_included_on_demand`]). Consulted by [`include_symbol`] as symbols become
  /// used.
  pub body_demand_keys: &'a FxHashMap<SymbolRef, ModuleIdx>,
  /// The second module-inclusion bit: modules whose *gated* side-effect statements have joined
  /// because their body was demanded. Distinct from `is_module_included_vec` (structural
  /// inclusion), which deliberately skips those statements for
  /// [`side_effects_included_on_demand`] modules.
  pub body_demand_swept: FxHashSet<ModuleIdx>,
  /// Forwarding declarations (see [`retain_forwarding_declarations`]) whose owner module is not
  /// included yet, keyed by that owner; [`handle_include_module`] drains them when it includes
  /// the module.
  pub deferred_forwarding_refs: FxHashMap<ModuleIdx, FxIndexSet<SymbolRef>>,
  /// Work queue of the inclusion engine (see [`drain_work_items`]). Edge producers push typed
  /// work items here instead of recursing; the public `include_*` entry points drain it to
  /// empty before returning. Invariant (debug-asserted at every public entry point): empty
  /// whenever control is outside the engine.
  pub(in crate::stages) pending: Vec<WorkItem>,
  pub(in crate::stages) symbol_cache: Option<SymbolInclusionCache>,
}

impl<'a> IncludeContext<'a> {
  #[expect(clippy::too_many_arguments)]
  pub fn new(
    modules: &'a IndexModules,
    stmt_infos: &'a IndexStmtInfos,
    ast_table: Option<&'a mut IndexEcmaAst>,
    symbols: &'a SymbolRefDb,
    is_included_vec: &'a mut StmtInclusionVec,
    is_module_included_vec: &'a mut ModuleInclusionVec,
    runtime_idx: ModuleIdx,
    metas: &'a LinkingMetadataVec,
    used_symbol_refs_builder: &'a mut UsedSymbolRefsBuilder,
    used_external_symbols: &'a mut UsedExternalSymbols,
    exposed_import_record_namespaces: &'a mut FxHashSet<SymbolRef>,
    constant_symbol_map: &'a FxHashMap<SymbolRef, ConstExportMeta>,
    options: &'a NormalizedBundlerOptions,
    normal_symbol_exports_chain_map: &'a FxHashMap<SymbolRef, Vec<SymbolRef>>,
    module_namespace_included_reason: &'a mut ModuleNamespaceReasonVec,
    entry_module_idxs: &'a FxHashSet<ModuleIdx>,
    body_demand_keys: &'a FxHashMap<SymbolRef, ModuleIdx>,
    has_enum_inlining: bool,
    enable_symbol_cache: bool,
  ) -> Self {
    let symbol_cache = enable_symbol_cache.then(|| SymbolInclusionCache::new(symbols));
    Self {
      modules,
      stmt_infos,
      ast_table,
      symbols,
      is_included_vec,
      is_module_included_vec,
      tree_shaking: options.treeshake.is_some(),
      inline_const_smart: options.optimization.is_inline_const_smart_mode(),
      has_enum_inlining,
      runtime_idx,
      metas,
      used_symbol_refs_builder,
      used_external_symbols,
      exposed_import_record_namespaces,
      constant_symbol_map,
      options,
      normal_symbol_exports_chain_map,
      bailout_cjs_tree_shaking_modules: FxHashSet::default(),
      external_importer_modes: FxHashMap::default(),
      deferred_external_namespace_refs: FxHashMap::default(),
      module_reachable_exposure: FxHashMap::default(),
      inlined_constant_owner_side_effects: FxHashMap::default(),
      kept_inlined_constant_reads: FxHashSet::default(),
      inlined_constant_folded_owners: FxHashMap::default(),
      pending_dynamic_entries: FxIndexSet::default(),
      module_namespace_included_reason,
      json_module_none_self_reference_included_symbol: FxHashMap::default(),
      entry_module_idxs,
      body_demand_keys,
      body_demand_swept: FxHashSet::default(),
      deferred_forwarding_refs: FxHashMap::default(),
      pending: Vec::new(),
      symbol_cache,
    }
  }
}

/// A unit of inclusion work. Edge producers push these instead of recursing, which keeps the
/// engine iterative (no stack-depth limit on deep graphs) and makes the traversal a visible
/// queue rather than an implicit call stack. Visible outside this module only as the `pending`
/// field's type; not part of the module's API.
#[derive(Debug, Clone, Copy)]
pub(in crate::stages) enum WorkItem {
  /// Structurally include a module: sweep its side-effect statements and evaluate its
  /// side-effectful dependencies.
  Module(ModuleIdx),
  /// A symbol became used: retain its declaration, wrapper, and owner module.
  Symbol(SymbolRef, SymbolIncludeReason),
  /// Include one statement and follow everything it references.
  Statement(ModuleIdx, StmtInfoIdx),
}

/// Drain the work queue to empty. LIFO order mirrors the depth-first shape of the recursion this
/// engine replaced; the final inclusion sets are a monotone closure over the pushed edges, so
/// drain order affects only traversal order, never the result.
fn drain_work_items(ctx: &mut IncludeContext) {
  while let Some(item) = ctx.pending.pop() {
    match item {
      WorkItem::Module(module_idx) => handle_include_module(ctx, module_idx),
      WorkItem::Symbol(symbol_ref, reason) => handle_include_symbol(ctx, symbol_ref, reason),
      WorkItem::Statement(module_idx, stmt_info_idx) => {
        handle_include_statement(ctx, module_idx, stmt_info_idx);
      }
    }
  }
}

/// Include a symbol and check for CJS tree-shaking bailout.
///
/// Use this at most call sites. Only use bare [`include_symbol`] when you
/// explicitly want to skip the bailout check (e.g., for partial CJS member-
/// expression access or runtime symbols).
pub(super) fn include_symbol_and_check_cjs_bailout(
  ctx: &mut IncludeContext,
  symbol_ref: SymbolRef,
  include_reason: SymbolIncludeReason,
) {
  debug_assert!(ctx.pending.is_empty(), "engine queue must be empty between public entry points");
  push_symbol_and_check_cjs_bailout(ctx, symbol_ref, include_reason);
  drain_work_items(ctx);
  debug_assert!(ctx.pending.is_empty(), "public entry points must drain the queue to empty");
}

#[inline]
fn push_symbol_work_item(
  ctx: &mut IncludeContext,
  symbol_ref: SymbolRef,
  include_reason: SymbolIncludeReason,
) {
  if let Some(cache) = &ctx.symbol_cache
    && let Some(idx) = cache.idx_of(symbol_ref)
  {
    let state = cache.symbol_state[idx];
    let req = SYM_VISITED | effective_reason_mask(include_reason);
    if (state & req) == req {
      return;
    }
  }
  ctx.pending.push(WorkItem::Symbol(symbol_ref, include_reason));
}

/// Engine-internal variant of [`include_symbol_and_check_cjs_bailout`]: enqueues the symbol and
/// runs the (order-independent) bailout check immediately, without draining. Handlers and edge
/// producers must use this — only the public entry points drain.
fn push_symbol_and_check_cjs_bailout(
  ctx: &mut IncludeContext,
  symbol_ref: SymbolRef,
  include_reason: SymbolIncludeReason,
) {
  push_symbol_work_item(ctx, symbol_ref, include_reason);
  check_cjs_bailout(ctx, symbol_ref);
}

/// Check if including this symbol should trigger CJS tree-shaking bailout.
/// This is called at `include_symbol` call sites where the symbol is NOT accessed
/// via a resolved member expression on a CJS namespace (i.e., where the full namespace
/// might be used opaquely). When we know only a specific property is accessed
/// (member expression with `target_commonjs_exported_symbol`), we skip this check
/// to allow CJS tree-shaking.
fn check_cjs_bailout(ctx: &mut IncludeContext, symbol_ref: SymbolRef) {
  if let Some(cache) = &mut ctx.symbol_cache
    && let Some(sym_idx) = cache.idx_of(symbol_ref)
  {
    if (cache.symbol_state[sym_idx] & SYM_CJS_CHECKED) != 0 {
      return;
    }
    cache.symbol_state[sym_idx] |= SYM_CJS_CHECKED;
  }

  let canonical_ref = ctx.symbols.canonical_ref_for(symbol_ref);

  // If the symbol is a CJS namespace import ref, bail out the target CJS module.
  if let Some(idx) =
    ctx.metas[canonical_ref.owner].import_record_ns_to_cjs_module.get(&canonical_ref)
  {
    ctx.bailout_cjs_tree_shaking_modules.insert(*idx);
  }
  // Both the namespace and a preserved CommonJS chunk's default can expose all exports.
  if ctx.modules[canonical_ref.owner].namespace_object_ref() == Some(canonical_ref)
    || ctx.metas[canonical_ref.owner].preserved_cjs_default_ref == Some(canonical_ref)
  {
    ctx.bailout_cjs_tree_shaking_modules.insert(canonical_ref.owner);
  }

  // If the symbol has a namespace_alias importing "default" from a CJS module,
  // bail out that module (default import is the whole module.exports).
  let canonical_ref_symbol = ctx.symbols.get(canonical_ref);
  if let Some(namespace_alias) = &canonical_ref_symbol.namespace_alias {
    if let Some(idx) = ctx.metas[namespace_alias.namespace_ref.owner]
      .import_record_ns_to_cjs_module
      .get(&namespace_alias.namespace_ref)
    {
      if namespace_alias.property_name.as_str() == "default" {
        ctx.bailout_cjs_tree_shaking_modules.insert(*idx);
      }
    }
  }
}

impl LinkStage<'_> {
  #[tracing::instrument(level = "debug", skip_all)]
  #[expect(clippy::too_many_lines)]
  pub fn include_statements(
    &mut self,
    unreachable_import_expression_node_ids: &FxHashSet<(ModuleIdx, NodeId)>,
  ) {
    let mut is_stmt_info_included_vec: StmtInclusionVec = self
      .module_table
      .modules
      .iter()
      .zip(self.stmt_infos.iter())
      .map(|(m, stmt_infos)| {
        m.as_normal().map_or(IndexBitSet::default(), |_| IndexBitSet::new(stmt_infos.len()))
      })
      .collect::<IndexVec<ModuleIdx, _>>();
    let mut used_symbol_refs_builder =
      UsedSymbolRefsBuilder::with_module_count(self.module_table.modules.len());
    let mut used_external_symbols = UsedExternalSymbols::default();
    let mut exposed_import_record_namespaces = FxHashSet::default();
    let mut is_module_included_vec: ModuleInclusionVec =
      IndexBitSet::new(self.module_table.modules.len());
    let mut module_namespace_included_reason: ModuleNamespaceReasonVec =
      oxc_index::index_vec![ModuleNamespaceIncludedReason::empty(); self.module_table.len()];
    self.has_enum_inlining = self
      .module_table
      .modules
      .iter()
      .any(|m| m.as_normal().is_some_and(|n| !n.ecma_view.enum_member_value_map.is_empty()));
    let entry_module_idxs = self.user_defined_entry_module_idxs();
    let body_demand_keys = compute_body_demand_keys(
      &self.module_table.modules,
      &self.stmt_infos,
      &self.symbols,
      self.options.treeshake.is_some(),
      &entry_module_idxs,
    );
    let mut ast_table = std::mem::take(&mut self.ast_table);
    let context = &mut IncludeContext::new(
      &self.module_table.modules,
      &self.stmt_infos,
      Some(&mut ast_table),
      &self.symbols,
      &mut is_stmt_info_included_vec,
      &mut is_module_included_vec,
      self.runtime.id(),
      &self.metas,
      &mut used_symbol_refs_builder,
      &mut used_external_symbols,
      &mut exposed_import_record_namespaces,
      &self.global_constant_symbol_map,
      self.options,
      &self.normal_symbol_exports_chain_map,
      &mut module_namespace_included_reason,
      &entry_module_idxs,
      &body_demand_keys,
      self.has_enum_inlining,
      true,
    );

    let (user_defined_entries, mut dynamic_entries): (Vec<_>, Vec<_>) =
      std::mem::take(&mut self.entries)
        .into_values()
        .flatten()
        .partition(|item| item.kind.is_user_defined());
    user_defined_entries.iter().for_each(|entry| {
      let module = match &self.module_table[entry.idx] {
        Module::Normal(module) => module,
        Module::External(_module) => {
          // Case: import('external').
          return;
        }
      };
      context.bailout_cjs_tree_shaking_modules.insert(module.idx);
      let meta = &self.metas[entry.idx];
      meta.referenced_symbols_by_entry_point_chunk.iter().for_each(
        |(symbol_ref, _came_from_cjs)| {
          if let Module::Normal(_) = &context.modules[symbol_ref.owner] {
            note_symbol_observation(
              context,
              *symbol_ref,
              entry.idx,
              ExternalInteropReadSite::ChunkExport,
              true,
            );
            include_declaring_statements(context, symbol_ref);
            include_symbol_and_check_cjs_bailout(
              context,
              *symbol_ref,
              SymbolIncludeReason::EntryExport,
            );
          }
        },
      );
      include_module(context, module);
    });

    let (included_dynamic_entry, unused_record_idxs) = self.include_dynamic_entries(
      &mut dynamic_entries,
      context,
      unreachable_import_expression_node_ids,
    );

    // Under `preserveModules`, preserve each module's re-exports whose canonical value survived
    // tree-shaking, so every emitted file mirrors its source's export interface (issue #9122).
    preserve_reexported_interfaces(context);

    dynamic_entries.retain(|entry| included_dynamic_entry.contains(&entry.idx));

    // update entries with lived only.
    self.entries = {
      let mut entries = FxIndexMap::default();
      for entry in
        user_defined_entries.into_iter().chain(if self.options.code_splitting.is_disabled() {
          itertools::Either::Left(std::iter::empty())
        } else {
          itertools::Either::Right(dynamic_entries.into_iter())
        })
      {
        entries.entry(entry.idx).or_insert_with(Vec::new).push(entry);
      }
      entries
    };

    self.kept_inlined_constant_reads = std::mem::take(&mut context.kept_inlined_constant_reads);
    self.inlined_constant_folded_owners =
      std::mem::take(&mut context.inlined_constant_folded_owners);

    // Setting the json module none self reference included symbol map
    for (mi, set) in std::mem::take(&mut context.json_module_none_self_reference_included_symbol) {
      let module = self.module_table[mi].as_normal_mut().expect("should be a normal module");
      _ = module.ecma_view.json_module_none_self_reference_included_symbol.insert(Box::new(set));
    }

    let dropped_source_phase_calls = if self.options.treeshake.is_some() {
      dropped_source_phase_calls(&self.module_table)
    } else {
      vec![]
    };

    // mark those dynamic import records as dead, in case we could eliminate them later in ast
    // visitor.
    for (mi, record_idx) in unused_record_idxs.into_iter().chain(dropped_source_phase_calls) {
      let module = self.module_table[mi].as_normal_mut().expect("should be a normal module");
      let rec = &mut module.import_records[record_idx];
      rec.meta.insert(ImportRecordMeta::DeadDynamicImport);
    }

    // The statements are settled, so the modules that are, or depend on, a top-level `await` are
    // final. Only runtime statements are included after this point.
    self.compute_tla(|module, stmt| is_stmt_info_included_vec[module].has_bit(stmt));
    self.select_async_esm_wrappers(false, |module, record| {
      !record.meta.contains(ImportRecordMeta::DeadDynamicImport)
        && record.dynamic_import_expr_info.as_ref().is_none_or(|info| {
          is_stmt_info_included_vec[module].has_bit(info.stmt_info_idx)
            && !unreachable_import_expression_node_ids.contains(&(module, info.node_id))
        })
    });
    let profiler_names = self.options.profiler_names;
    self
      .module_table
      .modules
      .par_iter_mut()
      .zip_eq(self.metas.par_iter_mut())
      .zip_eq(self.depended_runtime_helper.par_iter())
      .filter_map(|((m, meta), depended_helper)| {
        m.as_normal_mut().map(|m| (m, meta, depended_helper))
      })
      .for_each(|(module, meta, depended_helper)| {
        let idx = module.idx;
        // We also need to process the runtime helper of an eliminated module so that we
        // can propagate it to its importers later.
        let eliminated = module.id != RUNTIME_MODULE_ID && !is_module_included_vec.has_bit(idx);
        meta.depended_runtime_helper = depended_helper
          .iter()
          .filter(|(_, stmt_info_idx)| {
            eliminated || is_stmt_info_included_vec[idx].has_bit(*stmt_info_idx)
          })
          .map(|(helper, _)| helper)
          .collect();
        // Ordinary wrappers select their runtime helper after tree shaking.
        if meta.wrap_kind() == WrapKind::Esm
          && !meta.deferred_self_check
          && meta.import_defer_tracked_deps.is_none()
          && meta.wrapper_stmt_info.is_some_and(|stmt| is_stmt_info_included_vec[idx].has_bit(stmt))
        {
          meta.depended_runtime_helper.insert(if meta.uses_esm_async {
            RuntimeHelper::EsmAsync
          } else if profiler_names {
            RuntimeHelper::Esm
          } else {
            RuntimeHelper::EsmMin
          });
        }
        meta.module_namespace_included_reason = module_namespace_included_reason[module.idx];
      });

    let mut depended_runtime_helper = collect_depended_runtime_helpers(
      &self.module_table.modules,
      &self.metas,
      &is_module_included_vec,
    );
    // `__toESM` is otherwise requested by the *statement* that wrote `import ... from 'external'`,
    // so it dies with the module holding it — routinely a re-export shim that tree-shaking drops
    // while the `<external_ns>.default` reference it produced lives on elsewhere (issue #10069).
    // The recorded uses are the post-linking truth about who still reads the external as an ES
    // module, so they keep the helper alive on their own.
    if used_external_symbols.has_interop_use() {
      depended_runtime_helper |= RuntimeHelper::ToEsm;
    }
    self.ast_table = ast_table;
    let context = &mut IncludeContext::new(
      &self.module_table.modules,
      &self.stmt_infos,
      None,
      &self.symbols,
      &mut is_stmt_info_included_vec,
      &mut is_module_included_vec,
      self.runtime.id(),
      &self.metas,
      &mut used_symbol_refs_builder,
      &mut used_external_symbols,
      &mut exposed_import_record_namespaces,
      &self.global_constant_symbol_map,
      self.options,
      &self.normal_symbol_exports_chain_map,
      &mut module_namespace_included_reason,
      &entry_module_idxs,
      &body_demand_keys,
      self.has_enum_inlining,
      false,
    );
    include_runtime_symbol(context, &self.runtime, depended_runtime_helper);

    self.used_symbol_refs_builder = used_symbol_refs_builder;
    self.used_external_symbols = used_external_symbols;
    self.exposed_import_record_namespaces = exposed_import_record_namespaces;
    // Store the final statement inclusion results back to metas.
    is_stmt_info_included_vec.into_iter_enumerated().for_each(|(module_idx, stmt_included_vec)| {
      self.metas[module_idx].stmt_info_included = stmt_included_vec;
    });
    // Store the final module inclusion results back to metas.
    for (module_idx, meta) in self.metas.iter_mut_enumerated() {
      meta.is_included = is_module_included_vec.has_bit(module_idx);
      meta.inlined_dynamic_namespace = None;
      if meta.module_namespace_included_reason
        == ModuleNamespaceIncludedReason::InlinedDynamicImport
      {
        // Keep getters for known reads and for bindings kept by other code.
        let used = &mut self.used_symbol_refs_builder;
        self.stmt_infos[module_idx][StmtInfos::NAMESPACE_STMT_IDX].referenced_symbols.retain(
          |reference| {
            let symbol_ref = *reference.symbol_ref();
            if used.contains(&self.symbols.canonical_ref_for(symbol_ref)) {
              used.insert(symbol_ref);
            }
            used.contains(&symbol_ref)
          },
        );
      }
    }

    tracing::trace!(
      included_modules = self.metas.iter().filter(|meta| meta.is_included).count(),
      included_statements =
        self.metas.iter().map(|meta| meta.stmt_info_included.bit_count()).sum::<u32>(),
      "tree shaking inclusion ready"
    );
  }
}

/// Public-entry variant of [`enqueue_declaring_statements`]: include every statement that
/// declares `symbol_ref` in its owner module, draining the queue like the other `include_*`
/// entry points. Use this from outside the engine (driver, dynamic entries); handlers use the
/// enqueue-only variant.
pub(super) fn include_declaring_statements(ctx: &mut IncludeContext, symbol_ref: &SymbolRef) {
  debug_assert!(ctx.pending.is_empty(), "engine queue must be empty between public entry points");
  enqueue_declaring_statements(ctx, symbol_ref);
  drain_work_items(ctx);
  debug_assert!(ctx.pending.is_empty(), "public entry points must drain the queue to empty");
}

/// Enqueue every statement that declares `symbol_ref` in its owner module (no-op for external
/// owners). This is the "a used binding keeps its declaration" edge, applied at every reference
/// site. Engine-internal: enqueues without draining.
fn enqueue_declaring_statements(ctx: &mut IncludeContext, symbol_ref: &SymbolRef) {
  if let Module::Normal(_) = &ctx.modules[symbol_ref.owner] {
    ctx.stmt_infos[symbol_ref.owner].declared_stmts_by_symbol(symbol_ref).iter().copied().for_each(
      |stmt_info_id| {
        ctx.pending.push(WorkItem::Statement(symbol_ref.owner, stmt_info_id));
      },
    );
  }
}

/// Retain the statements that forward `symbol_ref` from its canonical owner: its own import or
/// re-export declaration and the intermediates in `normal_symbol_exports_chain_map`. A statement is
/// retained only once its owner module is included; until then it waits in
/// `deferred_forwarding_refs`. See internal-docs/linking/reference-needed-symbols/implementation.md.
fn retain_forwarding_declarations(ctx: &mut IncludeContext, symbol_ref: SymbolRef) {
  if let Some(cache) = &mut ctx.symbol_cache
    && let Some(idx) = cache.idx_of(symbol_ref)
  {
    if (cache.symbol_state[idx] & SYM_FORWARDING_RETAINED) != 0 {
      return;
    }
    cache.symbol_state[idx] |= SYM_FORWARDING_RETAINED;
  }
  retain_forwarding_declaration(ctx, symbol_ref);
  if let Some(forwarding_refs) = ctx.normal_symbol_exports_chain_map.get(&symbol_ref) {
    for forwarding_ref in forwarding_refs {
      retain_forwarding_declaration(ctx, *forwarding_ref);
    }
  }
}

fn retain_forwarding_declaration(ctx: &mut IncludeContext, forwarding_ref: SymbolRef) {
  if ctx.is_module_included_vec.has_bit(forwarding_ref.owner) {
    enqueue_declaring_statements(ctx, &forwarding_ref);
  } else {
    ctx.deferred_forwarding_refs.entry(forwarding_ref.owner).or_default().insert(forwarding_ref);
  }
}

pub fn include_module(ctx: &mut IncludeContext, module: &NormalModule) {
  debug_assert!(ctx.pending.is_empty(), "engine queue must be empty between public entry points");
  ctx.pending.push(WorkItem::Module(module.idx));
  drain_work_items(ctx);
  debug_assert!(ctx.pending.is_empty(), "public entry points must drain the queue to empty");
}

/// A call that drops the result of `import.source()` of a bundled module is dead, also when its
/// importee is a user-defined or emitted entry, which `include_dynamic_entries` does not visit.
/// See `is_dropped_source_phase_call`. Call it only with tree shaking: without it, no call is
/// dropped.
fn dropped_source_phase_calls(module_table: &ModuleTable) -> Vec<(ModuleIdx, ImportRecordIdx)> {
  module_table
    .modules
    .iter()
    .filter_map(Module::as_normal)
    .flat_map(|module| {
      module.import_records.iter_enumerated().filter_map(move |(record_idx, rec)| {
        (rec.kind == ImportKind::DynamicImport
          && is_dropped_source_phase_call(true, rec)
          && rec.resolved_module.is_some_and(|idx| {
            module_table[idx].is_normal()
              || rec.meta.contains(ImportRecordMeta::DirectWasmSourceDynamicImport)
          }))
        .then_some((module.idx, record_idx))
      })
    })
    .collect()
}

fn handle_include_module(ctx: &mut IncludeContext, module_idx: ModuleIdx) {
  let Module::Normal(module) = &ctx.modules[module_idx] else {
    return;
  };
  if !ctx.is_module_included_vec.set_bit(module.idx) {
    return;
  }
  if let Some(forwarding_refs) = ctx.deferred_forwarding_refs.remove(&module_idx) {
    for forwarding_ref in &forwarding_refs {
      enqueue_declaring_statements(ctx, forwarding_ref);
    }
  }

  if module.idx == ctx.runtime_idx && !module.side_effects.has_side_effects() {
    // Unmodified runtime: statements included only via references.
    return;
  }

  let forced_no_treeshake = matches!(module.side_effects, DeterminedSideEffects::NoTreeshake);
  if ctx.tree_shaking && !forced_no_treeshake {
    sweep_side_effect_statements(ctx, module);
  } else {
    include_statements_without_treeshaking(ctx, module);
  }

  include_side_effectful_dependencies(ctx, module);

  // An unused source phase import of an external with side effects stays, as Rollup keeps
  // `import 'ext'`. Without tree shaking, every unused source phase import stays. The output keeps
  // `import source x from 'ext'`, which needs its binding. A bundled source also keeps the code of
  // its derived module, which `LinkingMetadata::dependencies` includes.
  // See internal-docs/source-phase-imports/design.md, principle 6.
  //
  // An unused `import defer * as ns from 'ext'` in `esm` output also stays when the external has
  // side effects (or without tree shaking), so the runtime still runs its top-level `await`.
  // See internal-docs/import-defer/implementation.md ("External modules").
  let is_esm = ctx.options.format.is_esm();
  module.named_imports.iter().for_each(|(symbol, named_import)| {
    let rec = &module.import_records[named_import.record_idx];
    let keep_source = rec.is_source_phase()
      && (!ctx.tree_shaking
        || rec.resolved_module.is_some_and(|idx| {
          let importee = &ctx.modules[idx];
          importee.is_external() && importee.side_effects().has_side_effects()
        }));
    let keep_external_defer = is_esm
      && rec.is_defer_phase()
      && rec.resolved_module.is_some_and(|idx| {
        let importee = &ctx.modules[idx];
        importee.is_external() && (!ctx.tree_shaking || importee.side_effects().has_side_effects())
      });
    if keep_source || keep_external_defer {
      push_symbol_and_check_cjs_bailout(ctx, *symbol, SymbolIncludeReason::Normal);
    }
  });

  if module.meta.has_eval() && matches!(module.module_type, ModuleType::Js | ModuleType::Jsx) {
    // Keep ordinary import retention independent of `Symbol.toStringTag` exposure: every import
    // still survives `eval`, while bit 2 (`expose_namespace`) is only granted when
    // `generatedCode.symbols` is enabled and a namespace-exposing binding is lexically visible at
    // a reachable code-executing direct `eval` site.
    let symbols_enabled = ctx.options.generated_code.symbols;
    for &symbol in module.named_imports.keys() {
      let expose_namespace = symbols_enabled && is_eval_namespace_exposed(ctx, module, symbol);
      note_symbol_observation(
        ctx,
        symbol,
        module.idx,
        ExternalInteropReadSite::ModuleBody,
        expose_namespace,
      );
      push_symbol_and_check_cjs_bailout(ctx, symbol, SymbolIncludeReason::Normal);
    }
  }

  ctx.metas[module.idx].included_commonjs_export_symbol.iter().for_each(|symbol_ref| {
    note_symbol_observation(
      ctx,
      *symbol_ref,
      module.idx,
      ExternalInteropReadSite::ModuleBody,
      true,
    );
    push_symbol_and_check_cjs_bailout(ctx, *symbol_ref, SymbolIncludeReason::Normal);
  });

  // With enabling HMR, rolldown will register included esm module's namespace object to the runtime.
  if ctx.options.is_dev_mode_enabled()
    && module.idx != ctx.runtime_idx
    && matches!(module.exports_kind, ExportsKind::Esm)
  {
    ctx.pending.push(WorkItem::Statement(module.idx, StmtInfos::NAMESPACE_STMT_IDX));
    ctx.module_namespace_included_reason[module.idx].insert(ModuleNamespaceIncludedReason::Unknown);
  }
}

/// The unconditional side-effect sweep of an included module under tree shaking: force-include
/// every top-level statement that evaluates side effects (plus `eval` bail statements).
///
/// Binding-reading side-effect statements of a user-declared side-effect-free module join only
/// through body demand instead of this sweep; see `side_effects_included_on_demand`. Statements
/// without symbol references (e.g. a bare `console.log()`) and import/re-export statements cannot
/// dangle an import and keep today's behavior.
fn sweep_side_effect_statements(ctx: &mut IncludeContext, module: &NormalModule) {
  let on_demand_side_effects = side_effects_included_on_demand(module, ctx.entry_module_idxs);
  ctx.stmt_infos[module.idx].iter_enumerated_without_namespace_stmt().for_each(
    |(stmt_info_id, stmt_info)| {
      // No need to handle the namespace statement specially, because it doesn't have side effects and will only be included if it is used.
      let bail_eval = module.meta.has_eval()
        && !stmt_info.declared_symbols.is_empty()
        && stmt_info_id.index() != 0;
      let has_side_effects = if module.meta.contains(EcmaViewMeta::SafelyTreeshakeCommonjs)
        && ctx.options.treeshake.commonjs()
      {
        stmt_info.eval_flags.contains(StmtEvalFlags::UnknownSideEffect)
      } else {
        stmt_info.eval_flags.has_side_effect_for_tree_shaking()
      };
      if (has_side_effects && !(on_demand_side_effects && is_gated_side_effect_stmt(stmt_info)))
        || bail_eval
      {
        ctx.pending.push(WorkItem::Statement(module.idx, stmt_info_id));
      }
    },
  );
}

/// With tree shaking disabled (or `moduleSideEffects: "no-treeshake"`), every statement of an
/// included module is kept, except `force_tree_shaking` statements which still join only via side
/// effects or references.
fn include_statements_without_treeshaking(ctx: &mut IncludeContext, module: &NormalModule) {
  // Skip the namespace statement. It should be included only if it is used no matter tree shaking is enabled or not.
  ctx.stmt_infos[module.idx].iter_enumerated_without_namespace_stmt().for_each(
    |(stmt_info_id, stmt_info)| {
      if stmt_info.force_tree_shaking {
        if stmt_info.eval_flags.has_side_effect_for_tree_shaking() {
          // If `force_tree_shaking` is true, the statement should be included either by itself having side effects
          // or by other statements referencing it.
          ctx.pending.push(WorkItem::Statement(module.idx, stmt_info_id));
        }
      } else {
        ctx.pending.push(WorkItem::Statement(module.idx, stmt_info_id));
      }
    },
  );
}

/// Include imported modules for their side effects: an included module evaluates each dependency
/// that has (or may have) side effects, even when none of its bindings are used.
fn include_side_effectful_dependencies(ctx: &mut IncludeContext, module: &NormalModule) {
  let module_meta = &ctx.metas[module.idx];

  module_meta.dependencies.iter().copied().for_each(|dependency_idx| {
    // Guard-hoist: skip already-included dependencies before paying the
    // `ctx.modules[idx]` match + `has_side_effects()` check. The authoritative
    // dedup is still `set_bit` inside `include_module`; this is a pure work-skip.
    if ctx.is_module_included_vec.has_bit(dependency_idx) {
      return;
    }
    match &ctx.modules[dependency_idx] {
      Module::Normal(importee) => {
        if !ctx.tree_shaking || importee.side_effects.has_side_effects() {
          ctx.pending.push(WorkItem::Module(importee.idx));
        }
      }
      Module::External(_) => {}
    }
  });
  tracing::trace!(
    module = %module.stable_id,
    dependencies = %module_meta
      .dependencies
      .iter()
      .map(|idx| ctx.modules[*idx].id())
      .join(", "),
    "module dependencies"
  );
}

pub fn include_symbol(
  ctx: &mut IncludeContext,
  symbol_ref: SymbolRef,
  include_reason: SymbolIncludeReason,
) {
  debug_assert!(ctx.pending.is_empty(), "engine queue must be empty between public entry points");
  push_symbol_work_item(ctx, symbol_ref, include_reason);
  drain_work_items(ctx);
  debug_assert!(ctx.pending.is_empty(), "public entry points must drain the queue to empty");
}

fn handle_include_symbol(
  ctx: &mut IncludeContext,
  symbol_ref: SymbolRef,
  include_reason: SymbolIncludeReason,
) {
  if let Some(cache) = &mut ctx.symbol_cache
    && let Some(sym_idx) = cache.idx_of(symbol_ref)
  {
    let state = cache.symbol_state[sym_idx];
    let req = SYM_VISITED | effective_reason_mask(include_reason);
    if (state & req) == req {
      return;
    }
    cache.symbol_state[sym_idx] = state | req;
  }

  let mut canonical_ref = ctx.symbols.canonical_ref_for(symbol_ref);

  if is_bypassed_inlined_constant(ctx, canonical_ref, include_reason) {
    // Reading the constant still evaluates its module, so the module's side effects and those of
    // its dependencies stay, as when the constant is not inlined. A later `inlineConst` pass folds
    // this value from other constants and drops the declaration, so those constants are visited
    // here too. See internal-docs/inline-const/design.md.
    retain_inlined_constant_side_effects(ctx, symbol_ref, canonical_ref);
    return;
  }

  // A simulated-facade include only materializes the eliminated facade's namespace object
  // as a chunk export; it is not a semantic observation of the module, so it must not
  // body-demand it (the namespace statement's getters were already narrowed to link-time
  // used symbols, mirroring the `WorkItem::Module` gate below). Resurrecting gated
  // statements here would also let inclusion grow after chunk assignment finished (#10337).
  if !include_reason.contains(SymbolIncludeReason::SimulatedFacadeChunk) {
    drain_body_demand_stmts(ctx, canonical_ref);
  }

  // Also include the symbol that points to the canonical ref.
  ctx.used_symbol_refs_builder.insert(symbol_ref);
  if ctx.modules[symbol_ref.owner].is_external() {
    ctx.used_external_symbols.insert(symbol_ref);
  }

  // CJS bailout checks are handled by `include_symbol_and_check_cjs_bailout`
  // at most call sites. This keeps `include_symbol` focused on inclusion only.

  follow_cjs_namespace_alias(ctx, &mut canonical_ref);

  let is_simulated_facade_chunk =
    note_namespace_inclusion_reason(ctx, symbol_ref, canonical_ref, include_reason);

  ctx.used_symbol_refs_builder.insert(canonical_ref);
  if ctx.modules[canonical_ref.owner].is_external() {
    ctx.used_external_symbols.insert(canonical_ref);
  }
  if let Module::Normal(module) = &ctx.modules[canonical_ref.owner] {
    demand_esm_initialization(ctx, symbol_ref, canonical_ref);
    note_json_self_reference(ctx, module, canonical_ref, include_reason);
    enqueue_declaring_statements(ctx, &canonical_ref);
    if !is_simulated_facade_chunk && !ctx.is_module_included_vec.has_bit(module.idx) {
      ctx.pending.push(WorkItem::Module(module.idx));
    }
  }

  include_property_write_referencing_stmts(ctx, symbol_ref);
}

/// Mirror of the finalizer's constant inlining: a constant value is always inlined at its
/// reference sites, so the reference does not retain the declaration.
///
/// If the symbol is a constant value and it is not a commonjs module export, we don't need to
/// include it since it would be always inlined. In smart mode, we only skip if `safe_to_inline`
/// is true (meaning it will be inlined regardless of context). We don't need to add any flag
/// since if `inlineConst` is disabled, the test expr will always return `false`.
fn is_bypassed_inlined_constant(
  ctx: &IncludeContext,
  canonical_ref: SymbolRef,
  include_reason: SymbolIncludeReason,
) -> bool {
  if let Some(v) = ctx.constant_symbol_map.get(&canonical_ref)
    && !include_reason.contains(SymbolIncludeReason::EntryExport)
    && (!ctx.inline_const_smart || v.safe_to_inline)
    && !v.commonjs_export
  {
    return true;
  }
  false
}

/// Keep the module that declares `canonical_ref`, and the modules that declare constants folded
/// into it by a later `inlineConst` pass, when that module or one of its dependencies has side
/// effects.
///
/// `reader_symbol` is the binding the included code actually reads. The kept modules other than
/// the owner of `canonical_ref` go to `inlined_constant_folded_owners`, so code splitting can still
/// reach a declaring module that no included statement names.
fn retain_inlined_constant_side_effects(
  ctx: &mut IncludeContext<'_>,
  reader_symbol: SymbolRef,
  canonical_ref: SymbolRef,
) {
  let mut kept_owners = FxHashSet::default();
  retain_inlined_constant_owner(ctx, reader_symbol, canonical_ref, canonical_ref, &mut kept_owners);
  let mut pending = constituent_inlined_constants(ctx, canonical_ref);
  if pending.is_empty() {
    return;
  }
  // Depth-first, in source order, and each constant only once: several folded constants can name
  // the same constant, and a walk per path grows with the number of paths, not of constants.
  let mut visited = FxHashSet::default();
  visited.insert(canonical_ref);
  pending.reverse();
  while let Some(constant_ref) = pending.pop() {
    if !visited.insert(constant_ref) {
      continue;
    }
    retain_inlined_constant_owner(
      ctx,
      reader_symbol,
      canonical_ref,
      constant_ref,
      &mut kept_owners,
    );
    pending.extend(constituent_inlined_constants(ctx, constant_ref).into_iter().rev());
  }
}

/// The part of [`retain_inlined_constant_side_effects`] for one constant: `constant_ref` is
/// `canonical_ref`, or a constant that a later `inlineConst` pass folded into it.
fn retain_inlined_constant_owner(
  ctx: &mut IncludeContext<'_>,
  reader_symbol: SymbolRef,
  canonical_ref: SymbolRef,
  constant_ref: SymbolRef,
  kept_owners: &mut FxHashSet<ModuleIdx>,
) {
  let owner = constant_ref.owner;
  if !inlined_constant_owner_has_side_effects(ctx, owner) || !kept_owners.insert(owner) {
    return;
  }
  ctx.kept_inlined_constant_reads.insert(reader_symbol);
  ctx.kept_inlined_constant_reads.insert(constant_ref);
  // As for a constant that is not inlined, a module declared side-effect free runs its whole
  // body, not only the side-effect statements that read no binding, and a wrapped module runs
  // when the reader calls its `init_*`.
  drain_body_demand_stmts(ctx, constant_ref);
  demand_esm_initialization(ctx, reader_symbol, constant_ref);
  if !ctx.is_module_included_vec.has_bit(owner) {
    ctx.pending.push(WorkItem::Module(owner));
  }
  if owner != canonical_ref.owner {
    ctx.inlined_constant_folded_owners.entry(canonical_ref).or_default().insert(owner);
  }
}

fn inlined_constant_owner_has_side_effects(ctx: &mut IncludeContext<'_>, owner: ModuleIdx) -> bool {
  let (modules, metas) = (ctx.modules, ctx.metas);
  *ctx.inlined_constant_owner_side_effects.entry(owner).or_insert_with(|| {
    modules[owner].side_effects().has_side_effects()
      || metas[owner].has_side_effectful_dependency(modules)
  })
}

/// Constants named by the declaration of `canonical_ref`. A later inline pass substitutes them
/// into the value, and the declaration itself is not included.
fn constituent_inlined_constants(
  ctx: &IncludeContext<'_>,
  canonical_ref: SymbolRef,
) -> Vec<SymbolRef> {
  let owner = canonical_ref.owner;
  if ctx.modules[owner].as_normal().is_none() {
    return Vec::new();
  }
  let mut next = Vec::new();
  for &stmt_idx in ctx.stmt_infos[owner].declared_stmts_by_symbol(&canonical_ref) {
    for reference in &ctx.stmt_infos[owner][stmt_idx].referenced_symbols {
      let Some(symbol_ref) = (match reference {
        SymbolOrMemberExprRef::Symbol(symbol_ref) => Some(*symbol_ref),
        SymbolOrMemberExprRef::MemberExpr(member_expr) => {
          member_expr.represent_symbol_ref(&ctx.metas[owner].resolved_member_expr_refs)
        }
      }) else {
        continue;
      };
      let next_canonical = ctx.symbols.canonical_ref_for(symbol_ref);
      if next_canonical != canonical_ref
        && ctx.constant_symbol_map.contains_key(&next_canonical)
        && !next.contains(&next_canonical)
      {
        next.push(next_canonical);
      }
    }
  }
  next
}

/// Demanding a user-declared side-effect-free module's own export (or its
/// namespace) makes the module's body observable, so its gated side-effect
/// statements join now (e.g. `foo.bar = 1` once `foo` is demanded); see
/// `side_effects_included_on_demand`. Must sit after the inlined-constant
/// bypass: demand satisfied by inlining demands the module's body only when the
/// bypass keeps the module, because it or a dependency has side effects.
/// The `body_demand_swept` bit keeps each module swept at most once.
fn drain_body_demand_stmts(ctx: &mut IncludeContext, canonical_ref: SymbolRef) {
  let Some(&module_idx) = ctx.body_demand_keys.get(&canonical_ref) else {
    return;
  };
  if !ctx.body_demand_swept.insert(module_idx) {
    return;
  }
  if let Module::Normal(_) = &ctx.modules[module_idx] {
    ctx.stmt_infos[module_idx].iter_enumerated_without_namespace_stmt().for_each(
      |(stmt_info_idx, stmt_info)| {
        if is_gated_side_effect_stmt(stmt_info) {
          ctx.pending.push(WorkItem::Statement(module_idx, stmt_info_idx));
        }
      },
    );
  }
}

/// Whether `canonical_ref` is an `ImportRecord::namespace_ref` whose `__toESM` / `__toESMCached`
/// call needs bit `2` (`Symbol.toStringTag: 'Module'`) when reached directly (not via a property
/// `namespace_alias`): bundled CJS import records and lazy external import records inside an
/// `import defer` closure in CommonJS output.
fn is_import_record_namespace_ref(ctx: &mut IncludeContext, canonical_ref: SymbolRef) -> bool {
  let owner = canonical_ref.owner;
  let owner_meta = &ctx.metas[owner];
  if owner_meta.import_record_ns_to_cjs_module.contains_key(&canonical_ref) {
    return true;
  }
  if !matches!(ctx.options.format, rolldown_common::OutputFormat::Cjs)
    || !owner_meta.wrapped_by_import_defer
  {
    return false;
  }
  let refs = ctx.deferred_external_namespace_refs.entry(owner).or_insert_with(|| {
    let Some(module) = ctx.modules[owner].as_normal() else {
      return FxHashSet::default();
    };
    module
      .import_records
      .iter()
      .filter(|rec| {
        !rec.is_defer_phase()
          && rec.meta.contains(ImportRecordMeta::ImportsNamespace)
          && rec.resolved_module.is_some_and(|idx| ctx.modules[idx].is_external())
      })
      .map(|rec| rec.namespace_ref)
      .collect()
  });
  refs.contains(&canonical_ref)
}

/// Follow the CJS-interop alias: the canonical of `import { a } from './cjs.js'` points at the
/// interop namespace binding (`import_cjs`) via `namespace_alias`. Rewrites `canonical_ref` to
/// the alias target and includes the specific named export of the CJS module.
fn follow_cjs_namespace_alias(ctx: &mut IncludeContext, canonical_ref: &mut SymbolRef) {
  let canonical_ref_symbol = ctx.symbols.get(*canonical_ref);
  if let Some(namespace_alias) = &canonical_ref_symbol.namespace_alias {
    *canonical_ref = namespace_alias.namespace_ref;
    if let Some(idx) =
      ctx.metas[canonical_ref.owner].import_record_ns_to_cjs_module.get(canonical_ref)
    {
      // Include specific named export from CJS module.
      // Default import bailout is handled by check_cjs_bailout at call sites.
      // ```js
      // import {a} from './cjs.js'
      // console.log(a)
      // ```
      ctx.modules[*idx].as_normal().inspect(|_| {
        let Some(export_symbol) =
          ctx.metas[*idx].resolved_exports.get(&namespace_alias.property_name)
        else {
          return;
        };
        if namespace_alias.property_name.as_str() != "default" {
          note_symbol_observation(
            ctx,
            export_symbol.symbol_ref,
            *idx,
            ExternalInteropReadSite::ModuleBody,
            true,
          );
          push_symbol_work_item(ctx, export_symbol.symbol_ref, SymbolIncludeReason::Normal);
        }
      });
    }
  }
}

/// Where an external namespace reference is rendered, which decides which `__toESM` binding view
/// it reads in a mixed-mode chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExternalInteropReadSite {
  /// Rendered inside a module body (`module_finalizers/mod.rs`), which selects the Node-mode view
  /// when the rendering module has `should_consider_node_esm_spec_for_static_import()` and the
  /// plain view otherwise.
  ModuleBody,
  /// Rendered by `render_chunk_exports` (`finalized_string_pattern_for_symbol_ref`), which always
  /// emits the chunk's plain external namespace binding even for `.mjs` entry modules.
  ChunkExport,
}

/// Record both bundled/deferred import-record namespace exposure (`exposed_import_record_namespaces`)
/// and external interop/tag observations (`used_external_symbols`) at a symbol reference or
/// entry-export site, before `symbol_cache` deduplication.
///
/// When `expose_namespace` is `false` (an unreachable body reference under `treeshake: false` or
/// dev mode), the binding itself is still retained for valid output when `minify: false`, while
/// bit `2` (`Symbol.toStringTag: 'Module'`) is omitted.
pub(super) fn note_symbol_observation(
  ctx: &mut IncludeContext,
  symbol_ref: SymbolRef,
  observer: ModuleIdx,
  read_site: ExternalInteropReadSite,
  expose_namespace: bool,
) {
  if expose_namespace && ctx.options.generated_code.symbols {
    let alias_holder_ref = ctx.symbols.canonical_ref_for(symbol_ref);
    if ctx.symbols.get(alias_holder_ref).namespace_alias.is_none()
      && is_import_record_namespace_ref(ctx, alias_holder_ref)
    {
      ctx.exposed_import_record_namespaces.insert(alias_holder_ref);
    }
  }
  note_external_interop_use(ctx, symbol_ref, observer, read_site, expose_namespace);
}

/// Record whether `observer`'s reference to `symbol_ref` makes an external module observable *as
/// an ES module*, which decides the `__toESM` wrapper and per-view `Symbol.toStringTag` flag in
/// non-ESM formats (issue #10069).
///
/// See internal-docs/runtime-helpers/implementation.md.
///
/// The renderers cannot re-derive this from the static imports the chunk's own modules carry: a
/// re-export shim (`import d from 'external'; export { d }`) is routinely tree-shaken away while
/// the `<external_ns>.default` reference it produced survives in another module. So the inclusion
/// pass — the one place that walks the reference *after* linking resolved it — records it.
///
/// Called at every referencing / entry-export site with the referencing module as `observer`
/// (before `symbol_cache` deduplication), rather than inside `handle_include_symbol` using
/// `symbol_ref.owner`: a `MemberExprRef` (`shim.ext`), an `export *` barrel's `NAMESPACE_STMT_IDX`,
/// or an entry re-export holds a `symbol_ref` owned by the re-exported shim, not the module whose
/// chunk actually renders the read.
///
/// - Reached through a `namespace_alias`, the alias names the property: only `default` needs the
///   wrapper, a named import reads the CommonJS object directly.
/// - Reached without one, the reference *is* the namespace object (`import * as ns`), which always
///   needs the wrapper and sets `NODE_ESM_NAMESPACE` or `NON_NODE_ESM_NAMESPACE` matching the view
///   that `read_site` / `observer` actually reads in a mixed-mode chunk (when `expose_namespace`
///   is `true`).
pub(super) fn note_external_interop_use(
  ctx: &mut IncludeContext,
  symbol_ref: SymbolRef,
  observer: ModuleIdx,
  read_site: ExternalInteropReadSite,
  expose_namespace: bool,
) {
  if ctx.options.format.keep_esm_import_export_syntax() {
    return;
  }
  let alias_holder_ref = ctx.symbols.canonical_ref_for(symbol_ref);
  let alias = ctx.symbols.get(alias_holder_ref).namespace_alias.as_ref();
  let external_ref = alias.map_or(alias_holder_ref, |ns| ns.namespace_ref);
  // Only the module-level namespace binding is wrapped. The per-name facade symbols minted by the
  // external import binding merger are read off that (already wrapped) namespace. Key the record
  // by the canonical ref, which is what readers query with.
  let Some(external) = ctx.modules[external_ref.owner].as_external() else {
    return;
  };
  let namespace_ref = ctx.symbols.canonical_ref_for(external.namespace_ref);
  if namespace_ref != ctx.symbols.canonical_ref_for(external_ref) {
    return;
  }

  if let Some(alias) = alias {
    if alias.property_name.as_str() != "default" {
      return;
    }
    // The alias holder is where the `namespace_alias` lives, which makes it the union-find root
    // rather than an intermediate — so unlike the namespace case below, its owner really is the
    // module that wrote the import, and path compression cannot move it.
    let node_esm = ctx.modules[alias_holder_ref.owner]
      .as_normal()
      .is_some_and(NormalModule::should_consider_node_esm_spec_for_static_import);
    ctx.used_external_symbols.note_interop_use(
      namespace_ref,
      if node_esm { ExternalInteropUse::NODE_ESM } else { ExternalInteropUse::NON_NODE_ESM },
      observer,
    );
    return;
  }

  // A whole-namespace reference (`import * as ns from 'external'`). The importing binding was
  // linked straight to the external namespace, and `link` is a union-find parent rather than a
  // provenance chain — resolving it path-compresses, so the shim that wrote the import may no
  // longer appear between the reference and the external at all. Ask the import records who
  // actually imported this external instead of trying to recover it from the symbol graph.
  let modes = external_importer_modes(ctx, external_ref.owner);
  let tag_flag = match read_site {
    ExternalInteropReadSite::ModuleBody
      if ctx.modules[observer]
        .as_normal()
        .is_some_and(NormalModule::should_consider_node_esm_spec_for_static_import) =>
    {
      ExternalInteropUse::NODE_ESM_NAMESPACE
    }
    ExternalInteropReadSite::ModuleBody | ExternalInteropReadSite::ChunkExport => {
      ExternalInteropUse::NON_NODE_ESM_NAMESPACE
    }
  };
  let mut use_ = if expose_namespace { tag_flag } else { ExternalInteropUse::default() };
  // Writers disagreeing is genuinely mixed mode; the chunk renders whichever it needs.
  if modes.contains(ExternalInteropUse::NODE_ESM) {
    use_.insert(ExternalInteropUse::NODE_ESM);
  }
  // No recoverable importer only costs the node-mode flag — the use itself must still be
  // recorded, because that is what keeps `__toESM` alive at all (issue #10069).
  if modes.contains(ExternalInteropUse::NON_NODE_ESM)
    || !modes.contains(ExternalInteropUse::NODE_ESM)
  {
    use_.insert(ExternalInteropUse::NON_NODE_ESM);
  }
  ctx.used_external_symbols.note_interop_use(namespace_ref, use_, observer);
}

/// The interop modes implied by the modules that actually write `import ... from 'external'`.
///
/// Used where the symbol graph cannot name the importer (see the namespace case in
/// [`note_external_interop_use`]). Import records survive linking untouched, so they are a stable
/// source for provenance where `SymbolRefDb::link` is not.
fn external_importer_modes(
  ctx: &mut IncludeContext,
  external_idx: ModuleIdx,
) -> ExternalInteropUse {
  if let Some(cached) = ctx.external_importer_modes.get(&external_idx) {
    return *cached;
  }
  let mut modes = ExternalInteropUse::default();
  for module in ctx.modules.iter().filter_map(Module::as_normal) {
    let imports_it = module.import_records.iter_enumerated().any(|(rec_idx, rec)| {
      rec.resolved_module == Some(external_idx) && import_record_needs_interop(module, rec_idx)
    });
    if !imports_it {
      continue;
    }
    if module.should_consider_node_esm_spec_for_static_import() {
      modes.insert(ExternalInteropUse::NODE_ESM);
    } else {
      modes.insert(ExternalInteropUse::NON_NODE_ESM);
    }
    if modes.contains(ExternalInteropUse::NODE_ESM | ExternalInteropUse::NON_NODE_ESM) {
      break;
    }
  }
  ctx.external_importer_modes.insert(external_idx, modes);
  modes
}

/// When the canonical is a module-namespace object, record *why* the namespace is included (the
/// finalizer emits it differently per reason). Returns whether this inclusion originates from a
/// simulated facade chunk, in which case the owner module itself must not be structurally
/// included.
fn note_namespace_inclusion_reason(
  ctx: &mut IncludeContext,
  symbol_ref: SymbolRef,
  canonical_ref: SymbolRef,
  include_reason: SymbolIncludeReason,
) -> bool {
  let is_module_namespace =
    ctx.modules[canonical_ref.owner].namespace_object_ref() == Some(canonical_ref);
  if is_module_namespace {
    let owner = canonical_ref.owner;
    let reasons = &mut ctx.module_namespace_included_reason[owner];
    let was_partial = *reasons == ModuleNamespaceIncludedReason::InlinedDynamicImport;
    if ctx.metas[owner]
      .inlined_dynamic_namespace
      .as_ref()
      .is_some_and(|namespace| namespace.alias == symbol_ref)
    {
      reasons.insert(ModuleNamespaceIncludedReason::InlinedDynamicImport);
    } else if include_reason
      .intersects(SymbolIncludeReason::Normal | SymbolIncludeReason::EntryExport)
    {
      reasons.insert(ModuleNamespaceIncludedReason::Unknown);
    } else if include_reason.contains(SymbolIncludeReason::ReExportDynamicExports) {
      reasons.insert(ModuleNamespaceIncludedReason::ReExportDynamicExports);
    }
    if was_partial && *reasons != ModuleNamespaceIncludedReason::InlinedDynamicImport {
      // A later opaque read must visit the full namespace's dependencies.
      ctx.is_included_vec[owner].clear_bit(StmtInfos::NAMESPACE_STMT_IDX);
    }
    include_reason.intersects(SymbolIncludeReason::SimulatedFacadeChunk)
  } else {
    false
  }
}

/// A wrapped ESM binding needs its wrapper and the forwarding declarations that call it.
/// See internal-docs/linking/reference-needed-symbols/implementation.md.
fn demand_esm_initialization(
  ctx: &mut IncludeContext,
  symbol_ref: SymbolRef,
  canonical_ref: SymbolRef,
) {
  let wrapper_ref = {
    let meta = &ctx.metas[canonical_ref.owner];
    matches!(meta.wrap_kind(), WrapKind::Esm)
      .then_some(meta.wrapper_ref)
      .flatten()
      .filter(|wrapper_ref| *wrapper_ref != canonical_ref)
  };
  if let Some(wrapper_ref) = wrapper_ref {
    push_symbol_work_item(ctx, wrapper_ref, SymbolIncludeReason::Normal);
    retain_forwarding_declarations(ctx, symbol_ref);
  }
}

/// Track which of a JSON module's top-level properties are referenced from *outside* its own
/// synthesized default export, so the finalizer knows which properties cannot be inlined.
fn note_json_self_reference(
  ctx: &mut IncludeContext,
  module: &NormalModule,
  canonical_ref: SymbolRef,
  include_reason: SymbolIncludeReason,
) {
  if !include_reason.contains(SymbolIncludeReason::JsonDefaultExportSelfReference)
    && module.module_type == ModuleType::Json
  {
    ctx
      .json_module_none_self_reference_included_symbol
      .entry(module.idx)
      .or_default()
      .insert(canonical_ref);
  }
}

/// With `propertyWriteSideEffects: false`, property-write statements are not side effects — but
/// once the written-to symbol is included, its write statements must come along.
fn include_property_write_referencing_stmts(ctx: &mut IncludeContext, symbol_ref: SymbolRef) {
  if matches!(
    ctx.options.treeshake.property_write_side_effects(),
    rolldown_common::PropertyWriteSideEffects::False
  ) {
    let stmt_ids: &[StmtInfoIdx] =
      ctx.stmt_infos[symbol_ref.owner].referenced_stmts_by_symbol(&symbol_ref);
    if ctx.modules[symbol_ref.owner].as_normal().is_some() {
      for stmt_info_id in stmt_ids.iter().copied() {
        ctx.pending.push(WorkItem::Statement(symbol_ref.owner, stmt_info_id));
      }
    }
  }
}

pub fn include_statement(
  ctx: &mut IncludeContext,
  module: &NormalModule,
  stmt_info_idx: StmtInfoIdx,
) {
  debug_assert!(ctx.pending.is_empty(), "engine queue must be empty between public entry points");
  ctx.pending.push(WorkItem::Statement(module.idx, stmt_info_idx));
  drain_work_items(ctx);
  debug_assert!(ctx.pending.is_empty(), "public entry points must drain the queue to empty");
}

fn handle_include_statement(
  ctx: &mut IncludeContext,
  module_idx: ModuleIdx,
  stmt_info_idx: StmtInfoIdx,
) {
  let Module::Normal(module) = &ctx.modules[module_idx] else {
    return;
  };
  // include the statement itself
  if !ctx.is_included_vec[module.idx].set_bit(stmt_info_idx) {
    return;
  }

  let stmt_info = ctx.stmt_infos[module.idx].get(stmt_info_idx);

  for &record_idx in &stmt_info.import_records {
    let record = &module.import_records[record_idx];
    if record.kind == ImportKind::DynamicImport
      && let Some(module_idx) = record.resolved_module
    {
      ctx.pending_dynamic_entries.insert(module_idx);
    }
  }

  scan_import_records_for_cjs_bailout(ctx, module, stmt_info);
  let mut include_kind = if stmt_info.meta.contains(StmtInfoMeta::ReExportDynamicExports) {
    SymbolIncludeReason::ReExportDynamicExports
  } else if stmt_info_idx == StmtInfos::NAMESPACE_STMT_IDX
    && ctx.options.preserve_modules
    && matches!(ctx.options.format, rolldown_common::OutputFormat::Esm)
  {
    // Under `preserveModules` + ESM, another chunk may import this module's native ESM namespace
    // (`import * as ns from './M.js'`) instead of a synthesized `__exportAll` object. Keep every
    // exported binding — including inlinable constants — materialized as a live export rather
    // than letting `is_bypassed_inlined_constant` drop it.
    SymbolIncludeReason::EntryExport
  } else {
    SymbolIncludeReason::Normal
  };

  let is_json_module = module.module_type == ModuleType::Json;

  // For a transformed json module
  if is_json_module
    && stmt_info_idx != StmtInfos::NAMESPACE_STMT_IDX
    && !stmt_info.referenced_symbols.is_empty()
  {
    include_kind |= SymbolIncludeReason::JsonDefaultExportSelfReference;
  }

  let referenced_symbols = if stmt_info_idx == StmtInfos::NAMESPACE_STMT_IDX
    && ctx.module_namespace_included_reason[module_idx]
      == ModuleNamespaceIncludedReason::InlinedDynamicImport
    && let Some(namespace) = &ctx.metas[module_idx].inlined_dynamic_namespace
  {
    &namespace.referenced_symbols
  } else {
    &stmt_info.referenced_symbols
  };
  let is_body_stmt = stmt_info_idx != StmtInfos::NAMESPACE_STMT_IDX;
  referenced_symbols.iter().for_each(|reference_ref| {
    if let Some(member_expr_resolution) = match reference_ref {
      SymbolOrMemberExprRef::Symbol(_) => None,
      SymbolOrMemberExprRef::MemberExpr(member_expr_ref) => {
        member_expr_ref.resolution(&ctx.metas[module.idx].resolved_member_expr_refs)
      }
    } {
      // Caveat: If we can get the `MemberExprRefResolution` from the `resolved_member_expr_refs`,
      // it means this member expr definitely contains module namespace ref.
      if let Some(resolved_ref) = member_expr_resolution.resolved {
        let expose_namespace =
          !is_body_stmt || is_body_ref_reachable(ctx, module, reference_ref, resolved_ref);
        note_symbol_observation(
          ctx,
          resolved_ref,
          module_idx,
          ExternalInteropReadSite::ModuleBody,
          expose_namespace,
        );
        member_expr_resolution.depended_refs.iter().for_each(|sym_ref| {
          retain_forwarding_declaration(ctx, *sym_ref);
        });
        push_symbol_work_item(ctx, resolved_ref, include_kind);
        // When the member expression resolves to a specific CJS export property
        // (e.g., `ns.x`), we skip the bailout check — we know the access is partial
        // and CJS tree-shaking can work. Otherwise, the full namespace may be used
        // opaquely, so we check for bailout.
        if member_expr_resolution.target_commonjs_exported_symbol.is_none() {
          check_cjs_bailout(ctx, resolved_ref);
        }
      } else {
        // If it points to nothing, the expression will be rewritten as `void 0` and there's nothing we need to include
      }
    } else {
      // For enum member accesses (e.g., `B.member`), check if the member will be inlined
      // by the finalizer. If so, skip including the enum's declaration — it's dead code
      // after inlining. This mirrors the `constant_symbol_map` bypass in `include_symbol`.
      if ctx.has_enum_inlining
        && let SymbolOrMemberExprRef::MemberExpr(member_expr_ref) = reference_ref
        && is_inlined_enum_member_access(ctx.modules, ctx.symbols, member_expr_ref)
      {
        return;
      }
      let original_ref = *reference_ref.symbol_ref();
      let expose_namespace =
        !is_body_stmt || is_body_ref_reachable(ctx, module, reference_ref, original_ref);
      note_symbol_observation(
        ctx,
        original_ref,
        module_idx,
        ExternalInteropReadSite::ModuleBody,
        expose_namespace,
      );
      retain_forwarding_declarations(ctx, original_ref);
      push_symbol_and_check_cjs_bailout(ctx, original_ref, include_kind);
    }
  });
}

fn would_expose_namespace(ctx: &mut IncludeContext, target_ref: SymbolRef) -> bool {
  let alias_holder_ref = ctx.symbols.canonical_ref_for(target_ref);
  if ctx.symbols.get(alias_holder_ref).namespace_alias.is_some() {
    return false;
  }
  if is_import_record_namespace_ref(ctx, alias_holder_ref) {
    return true;
  }
  if !ctx.options.format.keep_esm_import_export_syntax()
    && let Some(external) = ctx.modules[alias_holder_ref.owner].as_external()
    && ctx.symbols.canonical_ref_for(external.namespace_ref) == alias_holder_ref
  {
    return true;
  }
  false
}

fn compute_module_reachable_exposure(
  ast_table: Option<&mut IndexEcmaAst>,
  symbols: &SymbolRefDb,
  constant_symbol_map: &FxHashMap<SymbolRef, ConstExportMeta>,
  module: &NormalModule,
  candidate_read_symbols: &FxHashSet<SymbolId>,
  candidate_eval_symbols: &FxHashSet<SymbolId>,
) -> Option<ModuleReachableExposure> {
  if candidate_read_symbols.is_empty() && candidate_eval_symbols.is_empty() {
    return Some(ModuleReachableExposure::default());
  }
  let module_idx = module.idx;
  let ast = ast_table?.get_mut(module_idx)?.as_mut()?;
  let scope = symbols.local_db(module_idx).scoping();
  let get_constant = |reference_id: ReferenceId| {
    let symbol = scope.get_reference(reference_id).symbol_id()?;
    let symbol_ref: SymbolRef = (module_idx, symbol).into();
    let canonical_ref = symbols.canonical_ref_for(symbol_ref);
    let constant = constant_symbol_map.get(&canonical_ref)?;
    (!constant.commonjs_export && canonical_ref.is_not_reassigned(symbols))
      .then_some(&constant.value)
  };
  let has_constants = !constant_symbol_map.is_empty();
  Some(ast.program_cell().with_dependent(|owner, dep| {
    analyze_module_reachable_exposure(
      &owner.allocator,
      &dep.program,
      scope,
      candidate_read_symbols,
      candidate_eval_symbols,
      if has_constants { Some(&get_constant) } else { None },
    )
  }))
}

fn get_or_compute_module_reachable_exposure<'a>(
  ctx: &'a mut IncludeContext,
  module: &NormalModule,
) -> Option<&'a ModuleReachableExposure> {
  let module_idx = module.idx;
  if !ctx.module_reachable_exposure.contains_key(&module_idx) {
    let has_eval = module.meta.has_eval();
    let mut candidate_read_symbols = FxHashSet::default();
    let mut candidate_eval_symbols = FxHashSet::default();
    for (&sym_ref, named_import) in &module.named_imports {
      let exposes_ns = would_expose_namespace(ctx, sym_ref);
      if exposes_ns || matches!(named_import.imported, rolldown_common::Specifier::Star) {
        candidate_read_symbols.insert(sym_ref.symbol);
      }
      if has_eval && exposes_ns {
        candidate_eval_symbols.insert(sym_ref.symbol);
      }
    }
    let computed = compute_module_reachable_exposure(
      ctx.ast_table.as_deref_mut(),
      ctx.symbols,
      ctx.constant_symbol_map,
      module,
      &candidate_read_symbols,
      &candidate_eval_symbols,
    );
    ctx.module_reachable_exposure.insert(module_idx, computed);
  }
  ctx.module_reachable_exposure.get(&module_idx).and_then(Option::as_ref)
}

fn is_eval_namespace_exposed(
  ctx: &mut IncludeContext,
  module: &NormalModule,
  symbol: SymbolRef,
) -> bool {
  if !would_expose_namespace(ctx, symbol) {
    return false;
  }
  let Some(exposure) = get_or_compute_module_reachable_exposure(ctx, module) else {
    return true;
  };
  exposure.reachable_eval_visible.contains(&symbol.symbol)
}

fn is_body_ref_reachable(
  ctx: &mut IncludeContext,
  module: &NormalModule,
  reference_ref: &SymbolOrMemberExprRef,
  target_ref: SymbolRef,
) -> bool {
  if !ctx.options.generated_code.symbols || !would_expose_namespace(ctx, target_ref) {
    return true;
  }
  let local_ref = *reference_ref.symbol_ref();
  if local_ref.owner != module.idx || !module.named_imports.contains_key(&local_ref) {
    return true;
  }
  let Some(exposure) = get_or_compute_module_reachable_exposure(ctx, module) else {
    return true;
  };
  match reference_ref {
    SymbolOrMemberExprRef::MemberExpr(member) => {
      if let Some(ref_id) = member.reference_id {
        exposure.reachable_references.contains(&ref_id)
      } else {
        exposure.reachable_reads.contains(&local_ref.symbol)
      }
    }
    SymbolOrMemberExprRef::Symbol(_) => exposure.reachable_reads.contains(&local_ref.symbol),
  }
}

/// FIXME: bailout for require() import for now
/// it is fine for now, since webpack did not support it either
/// ```js
/// const cjs = require('./cjs.js')
/// ```
fn scan_import_records_for_cjs_bailout(
  ctx: &mut IncludeContext,
  module: &NormalModule,
  stmt_info: &StmtInfo,
) {
  let importer_is_lazy_proxy = ctx.options.is_dev_mode_enabled() && is_lazy_proxy(&module.id);
  stmt_info
    .import_records
    .iter()
    .filter_map(|import_record_idx| {
      let rec = &module.import_records[*import_record_idx];
      rec.resolved_module.map(|module_idx| (import_record_idx, rec, module_idx))
    })
    .for_each(|(import_record_idx, import_record, module_idx)| {
      let Some(m) = ctx.modules[module_idx].as_normal() else {
        // If the import record is not a normal module, we don't need to include it.
        return;
      };
      if !matches!(m.exports_kind, ExportsKind::CommonJs)
        || import_record.kind == ImportKind::Import
      {
        return;
      }
      // Skip CJS bailout for dynamic imports that will be determined dead:
      // top-level pure (unused exports) importing a side-effect-free module.
      // The dynamic entry mechanism handles CJS bailout for live entries via
      // `process_and_retain_dynamic_entry`. Without this check, a dead dynamic
      // import's CJS bailout would mark the module as included while the entry
      // is later removed, causing an empty-bits assertion in code splitting.
      // With tree shaking, an unused `import.source()` is dead even when its importee has side
      // effects (Principle 6 of internal-docs/source-phase-imports/design.md).
      if import_record.meta.contains(ImportRecordMeta::TopLevelPureDynamicImport)
        && (!m.side_effects.has_side_effects()
          || (ctx.tree_shaking && import_record.is_source_phase()))
      {
        return;
      }
      // A lazy proxy's `import()` never runs: pages load the route through `requestLazy`. The
      // route's entry may be dropped (`drop_fetched_lazy_routes`), and a bailout here would still
      // include the route, with no entry left to give it a chunk.
      if importer_is_lazy_proxy && import_record.kind == ImportKind::DynamicImport {
        return;
      }
      // A `require()` result is read opaquely, so its module keeps all exports. Only the target of
      // a single `module.exports = require(...)` has its used exports linked. Several targets are
      // conditional re-exports, and each one keeps all exports.
      let reexports = &module.ecma_view.cjs_reexport_import_record_ids;
      if !reexports.contains(import_record_idx) || reexports.len() > 1 {
        ctx.bailout_cjs_tree_shaking_modules.insert(module_idx);
      }
    });
}

/// Whether a member access will be inlined as an enum member literal by the finalizer, in which
/// case the enum declaration must not be retained by this reference.
///
/// This applies to both const and regular enums. The member access will be replaced
/// by a literal, so the reference no longer needs the declaration. If the enum is
/// also referenced as a bare symbol (e.g., `typeof E`, `console.log(E)`), that
/// separate reference will independently include the declaration via `include_symbol`.
/// Regular enum IIFEs are `@__PURE__`, so they'll be tree-shaken if truly unused.
/// Enum inlining is unconditional (not gated by inlineConst mode) because it implements
/// TypeScript's const enum semantics, which mandate replacement. Only simple member accesses
/// (e.g. `E.member`) are inlined — not deep chains like `E.member.something`, and not writes.
fn is_inlined_enum_member_access(
  modules: &IndexModules,
  symbols: &SymbolRefDb,
  member_expr_ref: &MemberExprRef,
) -> bool {
  let canonical_ref = symbols.canonical_ref_for(member_expr_ref.object_ref);
  let Some(Module::Normal(owner_module)) = modules.get(canonical_ref.owner) else {
    return false;
  };
  let Some(members) = owner_module.ecma_view.enum_member_value_map.get(&canonical_ref.symbol)
  else {
    return false;
  };
  !member_expr_ref.is_write
    && matches!(member_expr_ref.prop_and_span_list.as_slice(),
      [prop] if members.contains_key(prop.name.as_str()))
}
