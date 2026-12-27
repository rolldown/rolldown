//! The neutral home of every wrapped-ESM `init_*` **obligation** primitive — the one place that
//! answers "which wrapped modules must this importer's record initialize, and does this record
//! carry that obligation at all?".
//!
//! Final emission, cross-chunk registration, cycle projection, and pre-chunk reachability share
//! these record gates and target collectors. Their record contracts use [`ObligationPurpose`]:
//!
//! - **Emit** — the finalizer replaces each *included* static-import statement with the `init_*()`
//!   calls of the targets that record must initialize
//!   (`module_finalizers::transform_or_remove_import_export_stmt` and the `export *` path). It is
//!   AST-visitor-driven, so it consults [`record_is_init_obligation`] per record at the statement
//!   position (the statement is included by construction there) and resolves targets with
//!   [`collect_wrapped_esm_init_targets_for_import_record`], demanding the wrapper be *reachable in
//!   the emitting chunk*.
//! - **Register** — `compute_cross_chunk_links` registers the `init_*` wrapper symbols a chunk must
//!   import ahead of finalization. It drives [`for_each_init_obligation_record`] over the importer's
//!   included statements and resolves targets with the same collector, treating every wrapper as
//!   reachable (registration is what *makes* it reachable).
//! - **Project** — the on-demand emergent-cycle fixpoint (`order_analysis`) predicts the chunk
//!   edges a wrap plan's lowering will add, before anything is minted. It drives the same
//!   enumerator/collector against a probe [`OrderWrapState`], extended to the excluded records
//!   whose registration flows through the metadata pass rather than the included-record path.
//!
//! Pre-chunk reachability uses Register for initialization loading edges and Project for
//! consumer-local routes. Target liveness uses included declarations before chunks exist, and
//! same-chunk delegation is unavailable. See internal-docs/code-splitting/implementation.md.
//!
//! Excluded statements are the one structural asymmetry: for Emit and Register their targets are
//! precomputed once by `compute_wrapped_esm_init_metadata` (post-convergence, returned as
//! `Sealed<FinalEsmInitMetadata>`), while Project must recompute them per fixpoint round from the
//! current plan — both through the same routers (the excluded-hop router
//! [`collect_order_wrap_esm_init_targets`] for re-export hops, the shared per-record collector
//! [`collect_wrapped_esm_init_targets_for_import_record`] for namespace-retained star records and
//! binding-demand plain imports), so
//! the routing itself cannot drift.
//!
//! Purpose contracts are deliberately *not* identical, and each divergence is encoded (and
//! justified) on [`ObligationPurpose`] rather than re-derived at call sites.

use oxc_str::CompactStr;
use rolldown_common::{
  ConcatenateWrappedModuleKind, ConstExportMeta, ExportsKind, ImportKind, ImportRecordIdx,
  ImportRecordMeta, IndexModules, InlineConstMode, MemberExprProp, Module, ModuleIdx, NormalModule,
  ResolvedImportRecord, Specifier, SymbolOrMemberExprRef, SymbolRef, SymbolRefDb, WrapKind,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  stages::generate_stage::order_wrap_state::{EsmInitOrigin, OrderCjsCarrierKey, OrderWrapState},
  type_alias::IndexStmtInfos,
  types::linking_metadata::{LinkingMetadata, LinkingMetadataVec},
};

/// Why obligations are being enumerated. The variants select the *record-scope contract* — which
/// statements and records count as obligations — so a consumer states its contract once instead of
/// hand-rolling the gates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObligationPurpose {
  /// Finalizer emission at AST statement positions. Only *included* statements are visited (the
  /// finalizer's excluded statements consume the precomputed transitive metadata instead), and a
  /// nested re-export record emits nothing — a wrapped ancestor barrel walks through it and owns
  /// that init itself. A re-export-transparent wrapper emits nothing at all: its consumers route
  /// through it to the leaves they read
  /// (internal-docs/code-splitting/design.md#tree-shaking-parity-across-strict-modes).
  Emit,
  /// Cross-chunk `init_*` symbol registration. Same contract as [`ObligationPurpose::Emit`]:
  /// included statements only, nested records skipped — registration and emission must stay in
  /// lockstep or a registered-but-never-emitted wrapper import (or vice versa) appears.
  Register,
  /// Emergent-cycle edge projection. Included statements *plus* excluded re-export hops and
  /// excluded plain imports that declare bindings (their real registration flows through the
  /// excluded-statement metadata, which does not exist yet at projection time — re-export hops
  /// through the hop router, binding-demand plain imports through the shared collector), and
  /// nested records are *kept*: projection may over-approximate — an extra edge only ever wraps
  /// more, and wrapping more is always legal — but must never drop an edge source, so it declines
  /// the nested-ownership refinement Emit/Register apply. A binding-less excluded plain import
  /// stays out on every purpose: tree shaking stripped that side-effect edge deliberately. The
  /// records of a re-export-transparent wrapper are kept too: chunk placement resolves a
  /// consumer-local route from the record that imports it, and for a route behind the wrapper
  /// that record is the wrapper's own.
  Project,
}

/// THE record gate: whether `rec` carries an init-forwarding obligation of the importer for this
/// purpose. Each consumer consults this predicate (Emit per record at its included
/// statement position; Register/Project through [`for_each_init_obligation_record`]).
pub fn record_is_init_obligation(
  purpose: ObligationPurpose,
  order_state: &OrderWrapState,
  importer: &NormalModule,
  rec: &ResolvedImportRecord,
  rec_idx: ImportRecordIdx,
  stmt_is_included: bool,
) -> bool {
  // A deferred import evaluates nothing at its statement. A deferred access calls the init.
  if rec.kind != ImportKind::Import || rec.is_defer_phase() {
    return false;
  }
  if order_state.is_consumer_local_reexport_record(importer.idx, rec_idx) {
    return false;
  }
  if order_state.is_consumer_local_reexport_route(importer.idx) {
    return false;
  }
  match purpose {
    ObligationPurpose::Emit | ObligationPurpose::Register => {
      stmt_is_included
        && !order_state.reexport_init_is_transparent(importer.idx)
        && !order_state.is_nested_reexport_record(importer.idx, rec_idx)
    }
    ObligationPurpose::Project => {
      stmt_is_included
        || rec.meta.intersects(ImportRecordMeta::IsExportStar | ImportRecordMeta::IsReExportOnly)
        // An excluded plain import that declares bindings can still carry binding demand (folded
        // member reads, re-exported facades) that the excluded-statement metadata routes for
        // Emit/Register, so projection must keep the same edge sources (issue #10690). The
        // collector refines actual demand per binding.
        || importer.named_imports.values().any(|import| import.record_idx == rec_idx)
    }
  }
}

/// Drive [`record_is_init_obligation`] over every statement of one importer, calling `f` for each
/// obligation record. The statement-loop shape (including the namespace statement, whose record
/// list is empty) is shared by Register and Projection so their iteration order — and therefore
/// registration's insertion-ordered symbol set — cannot diverge.
pub fn for_each_init_obligation_record(
  purpose: ObligationPurpose,
  importer: &NormalModule,
  importer_meta: &LinkingMetadata,
  stmt_infos: &IndexStmtInfos,
  order_state: &OrderWrapState,
  mut f: impl FnMut(ImportRecordIdx),
) {
  for (stmt_info_idx, stmt_info) in stmt_infos[importer.idx].iter_enumerated() {
    let stmt_is_included = importer_meta.stmt_info_included.has_bit(stmt_info_idx);
    for &rec_idx in &stmt_info.import_records {
      if record_is_init_obligation(
        purpose,
        order_state,
        importer,
        &importer.import_records[rec_idx],
        rec_idx,
        stmt_is_included,
      ) {
        f(rec_idx);
      }
    }
  }
}

/// Whether a re-export record **owns its forwarding hop**: an init-owning barrel forwards through
/// each of its re-export records unless the record is a nested walk-through interior a wrapped
/// ancestor's traversal already owns. This is the ownership half of the excluded-statement
/// forwarding predicate (`compute_wrapped_esm_init_metadata::order_wrap_record_forwards`) and the
/// same nested-record fact [`record_is_init_obligation`] consults for Emit/Register.
pub fn reexport_record_owns_hop(
  order_state: &OrderWrapState,
  importer_idx: ModuleIdx,
  rec_idx: ImportRecordIdx,
  is_reexport: bool,
) -> bool {
  is_reexport
    && !order_state.is_nested_reexport_record(importer_idx, rec_idx)
    && !order_state.is_consumer_local_reexport_record(importer_idx, rec_idx)
}

/// Whether `symbol_ref` is declared in its owner module by a static import targeting an external
/// module (`import ... from 'ext'`, `import * as ns from 'ext'`, `import source x from 'ext'`).
fn is_direct_external_import(symbol_ref: SymbolRef, modules: &IndexModules) -> bool {
  let Module::Normal(owner) = &modules[symbol_ref.owner] else {
    return false;
  };
  owner
    .named_imports
    .get(&symbol_ref)
    .and_then(|named_import| owner.import_records[named_import.record_idx].resolved_module)
    .is_some_and(|module_idx| modules[module_idx].is_external())
}

/// Follow `SymbolRefDb::link` up to the original declaring or external-importing symbol before
/// `merge_external_import_symbols` merges distinct modules' external imports within a chunk.
///
/// Initialization obligations follow the static module graph, not post-chunking external-binding
/// merges: stopping at a direct external import preserves wrapped initializers behind a static
/// re-export chain (even when that external import was merged onto an unwrapped module) while
/// avoiding spurious `init_*()` calls when an unrelated module's external import was merged onto a
/// wrapped module.
pub fn canonical_ref_before_external_merge(
  symbol_db: &SymbolRefDb,
  modules: &IndexModules,
  symbol_ref: SymbolRef,
) -> SymbolRef {
  let mut current = symbol_ref;
  loop {
    let Some(next) = symbol_db.get(current).link else {
      return current;
    };
    if is_direct_external_import(current, modules) && is_direct_external_import(next, modules) {
      return current;
    }
    debug_assert_ne!(next, symbol_ref);
    current = next;
  }
}

/// Like [`SymbolRefDb::canonical_ref_resolving_namespace`], but stops before cross-module
/// external-import merges added by `merge_external_import_symbols`.
pub fn canonical_ref_resolving_namespace_before_external_merge(
  symbol_db: &SymbolRefDb,
  modules: &IndexModules,
  symbol_ref: SymbolRef,
) -> SymbolRef {
  let canonical_ref = canonical_ref_before_external_merge(symbol_db, modules, symbol_ref);
  if let Some(namespace_alias) = &symbol_db.get(canonical_ref).namespace_alias {
    namespace_alias.namespace_ref
  } else {
    canonical_ref
  }
}

/// An ESM-wrapped module whose `init_*` an entry must run because the entry re-exports one of its
/// bindings (issue #10543).
pub struct EntryReexportedWrapperInit {
  pub owner: ModuleIdx,
  pub wrapper_ref: SymbolRef,
  /// A TLA-tainted wrapper renders as `await init_*()`. This can only surface in `esm` output:
  /// the scanner rejects top-level await under every other format
  /// (`AstScanner::handle_top_level_await`), so a TLA-tainted module never reaches emission
  /// there.
  pub tla_tainted: bool,
}

/// The record-less, off-strict obligation surface: the ESM-wrapped modules backing an entry's
/// re-exported bindings. Named re-exports resolve symbol-to-symbol, so when every forwarding
/// statement between the entry and such a module is tree-shaken, none of the record-scoped
/// consumers above ever sees the obligation — yet ESM semantics require the module to be
/// evaluated before the entry's bindings are read (issue #10543).
///
/// This is the single copy of the walk. Cross-chunk registration
/// (`collect_depended_symbols`'s entry branch) consumes it with `canonical_names: None` to import
/// every wrapper the entry may need; emission (the finalizer's entry body prelude and
/// `render_wrapped_entry_chunk`'s tail path) consumes it with the chunk's assigned names to call
/// exactly the reachable ones — so "everything emission calls, registration imported" is a fact
/// about the code rather than two enumerations kept in sync by hand.
///
/// Same-chunk owners are deliberately kept: an unwrapped barrel gets no excluded-statement init
/// metadata at all, so a fully tree-shaken same-chunk chain has no other call site. Wrapped entries
/// initialize their static graph through their own wrapper in source order, across chunks too.
///
/// Results follow the link-time module execution order. Both emission callers
/// gate on `!is_strict_execution_order_enabled()`: strict execution order routes entry
/// initialization through order-wrap lowering instead.
pub fn collect_entry_reexported_wrapper_inits(
  entry_id: ModuleIdx,
  entry_meta: &LinkingMetadata,
  metas: &LinkingMetadataVec,
  modules: &IndexModules,
  symbol_db: &SymbolRefDb,
  canonical_names: Option<&FxHashMap<SymbolRef, CompactStr>>,
) -> Vec<EntryReexportedWrapperInit> {
  // Running export owners before the entry's own wrapper can enter a dependency cycle through
  // the wrong module and observe an uninitialized binding (issue #11231). Wrap propagation and
  // the wrapper's import calls already initialize those owners in the entry's source order.
  // See internal-docs/linking/module-execution-order/implementation.md.
  if !entry_meta.wrap_kind().is_none() {
    return vec![];
  }
  // Filter before sorting: entries whose exports resolve to no wrapped module at all — the
  // overwhelmingly common case — should not pay for sorting their whole export map (a dep
  // optimizer barrel entry can have thousands of exports).
  let mut qualifying = entry_meta
    .resolved_exports
    .iter()
    .filter_map(|(name, resolved_export)| {
      if resolved_export.came_from_commonjs {
        return None;
      }
      let canonical_ref = canonical_ref_resolving_namespace_before_external_merge(
        symbol_db,
        modules,
        resolved_export.symbol_ref,
      );
      if canonical_ref.owner == entry_id {
        return None;
      }
      let owner_meta = &metas[canonical_ref.owner];
      if !matches!(owner_meta.wrap_kind(), WrapKind::Esm)
        // The body of a member of a deferred group runs in the wrapper of its root. Its own
        // `wrapper_ref` is not a callable declaration (the finalizer does not emit it).
        || matches!(
          owner_meta.concatenated_wrapped_module_kind,
          ConcatenateWrappedModuleKind::Inner
        )
      {
        return None;
      }
      let wrapper_ref = owner_meta.wrapper_ref?;
      if wrapper_ref == canonical_ref {
        return None;
      }
      // The deferred namespace object (`x_deferred`) sits outside `init_x`, and a read of it must
      // not evaluate `x`: an access through the object evaluates it.
      if owner_meta.deferred_namespace_ref == Some(canonical_ref) {
        return None;
      }
      let canonical_wrapper_ref = symbol_db.canonical_ref_for(wrapper_ref);
      // Emission may only call a wrapper the chunk declares or imports; anything else would
      // render as a dangling identifier. Registration passes `None`: it runs before chunk names
      // exist and is what makes a wrapper reachable in the first place.
      if let Some(canonical_names) = canonical_names
        && !canonical_names.contains_key(&canonical_wrapper_ref)
      {
        return None;
      }
      Some((name, canonical_ref.owner, wrapper_ref, canonical_wrapper_ref, owner_meta))
    })
    .collect::<Vec<_>>();
  // The export map iterates in hash order; sort the (rare) survivors by export name so the
  // first-export-wins dedup below is deterministic.
  qualifying.sort_unstable_by_key(|(name, ..)| *name);
  let mut seen_wrappers = FxHashSet::default();
  let mut inits = qualifying
    .into_iter()
    .filter_map(|(_, owner, wrapper_ref, canonical_wrapper_ref, owner_meta)| {
      seen_wrappers.insert(canonical_wrapper_ref).then_some(EntryReexportedWrapperInit {
        owner,
        wrapper_ref,
        tla_tainted: owner_meta.is_tla_or_contains_tla_dependency,
      })
    })
    .collect::<Vec<_>>();
  inits.sort_unstable_by_key(|init| modules[init.owner].exec_order());
  inits
}

pub struct WrappedEsmInitTargetContext<'a> {
  pub importer: &'a NormalModule,
  pub importer_meta: &'a LinkingMetadata,
  pub modules: &'a IndexModules,
  pub metas: &'a LinkingMetadataVec,
  pub stmt_infos: &'a IndexStmtInfos,
  pub symbol_db: &'a SymbolRefDb,
  pub constant_value_map: &'a FxHashMap<SymbolRef, ConstExportMeta>,
  pub inline_const_mode: Option<InlineConstMode>,
  pub order_wrap_state: &'a OrderWrapState,
  /// Strict-gates the forwarder discharge check so flag-off output stays byte-identical to main.
  pub strict_execution_order: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WrappedEsmInitTarget {
  Module(ModuleIdx),
  CjsCarrier(OrderCjsCarrierKey),
  SharedDeferredEagerInit(ModuleIdx),
}

impl WrappedEsmInitTarget {
  pub fn owner(self) -> ModuleIdx {
    match self {
      Self::Module(module_idx) | Self::SharedDeferredEagerInit(module_idx) => module_idx,
      Self::CjsCarrier(key) => key.importer,
    }
  }
}

enum OrderInitTraversalItem {
  Module(ModuleIdx),
  Target(WrappedEsmInitTarget),
}

/// Resolve direct and forwarded ESM init targets for one static import record.
///
/// An eager (unwrapped) included same-chunk forwarder discharges the init of everything its own
/// finalized statements reach — its `init_*()` calls run at its earlier position in the shared
/// chunk. So a caller can delegate those targets to it. But a static-import statement tree-shaking
/// excluded (a pure barrel's `export * from` hop whose bindings resolve through it) emits nothing
/// there, so the forwarder does *not* discharge the targets that hop alone reaches, and the caller
/// must own them. The delegation is therefore **per obligation**: the caller resolves the wrapped
/// targets it consumes through the forwarder, then subtracts the ones the forwarder actually
/// discharges ([`forwarder_discharged_targets`]), owning only the difference — instead of the
/// module-wide all-or-nothing an earlier boolean forced (one unrelated excluded hop made the caller
/// re-own every binding). Full delegation is still an early-out when the forwarder discharges *all*
/// its hops or off-strict (flag-off parity with main).
pub fn collect_wrapped_esm_init_targets_for_import_record(
  ctx: &WrappedEsmInitTargetContext<'_>,
  rec_idx: ImportRecordIdx,
  symbol_is_used: impl Fn(SymbolRef) -> bool,
  wrapper_is_reachable: impl Fn(SymbolRef) -> bool,
  forwarding_module_owns_initialization: impl Fn(ModuleIdx) -> bool,
) -> Vec<WrappedEsmInitTarget> {
  let mut visited_forwarders = FxHashSet::default();
  collect_esm_init_targets_for_record(
    ctx,
    rec_idx,
    &symbol_is_used,
    &wrapper_is_reachable,
    &forwarding_module_owns_initialization,
    &mut visited_forwarders,
  )
}

/// Resolve the complete namespace initialization targets. Re-export-only barrels use their leaf
/// and CJS-carrier targets; mixed modules append their local initializer after the forwarded
/// targets. Lowering caches the result for entry activation and namespace consumers.
pub fn collect_wrapped_esm_init_targets_for_module_namespace(
  ctx: &WrappedEsmInitTargetContext<'_>,
  wrapper_is_reachable: impl Fn(SymbolRef) -> bool,
) -> Vec<WrappedEsmInitTarget> {
  let mut targets = collect_eager_order_cjs_carriers_for_consumer_local_route(
    ctx,
    ctx.importer.idx,
    &wrapper_is_reachable,
  );
  let owns_non_routed_init =
    mixed_module_owns_non_routed_init(ctx, ctx.importer.idx, &wrapper_is_reachable);
  let mut visited_symbols = FxHashSet::default();
  for export_name in ctx.importer_meta.sorted_and_non_ambiguous_resolved_exports.keys() {
    if owns_non_routed_init && !export_has_consumer_local_init(ctx, ctx.importer.idx, export_name) {
      continue;
    }
    let resolved_export = &ctx.importer_meta.resolved_exports[export_name];
    add_wrapped_esm_init_targets_for_reexport_export(
      ctx,
      ctx.importer.idx,
      export_name,
      &[],
      Some(resolved_export.symbol_ref),
      false,
      &wrapper_is_reachable,
      &mut targets,
      &mut visited_symbols,
    );
  }
  sort_consumer_local_targets(ctx, ctx.importer.idx, &mut targets);
  let mut seen = FxHashSet::default();
  targets.retain(|target| seen.insert(*target));
  if owns_non_routed_init {
    targets.push(WrappedEsmInitTarget::Module(ctx.importer.idx));
  }
  targets
}

pub fn collect_eager_order_cjs_carriers_for_consumer_local_route(
  ctx: &WrappedEsmInitTargetContext<'_>,
  module_idx: ModuleIdx,
  wrapper_is_reachable: impl Fn(SymbolRef) -> bool,
) -> Vec<WrappedEsmInitTarget> {
  let mut targets = Vec::new();
  let mut visited = FxHashSet::default();
  add_eager_order_cjs_carriers_for_consumer_local_route(
    ctx,
    module_idx,
    &wrapper_is_reachable,
    &mut targets,
    &mut visited,
  );
  targets
}

fn collect_esm_init_targets_for_record(
  ctx: &WrappedEsmInitTargetContext<'_>,
  rec_idx: ImportRecordIdx,
  symbol_is_used: &impl Fn(SymbolRef) -> bool,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
  forwarding_module_owns_initialization: &impl Fn(ModuleIdx) -> bool,
  visited_forwarders: &mut FxHashSet<ModuleIdx>,
) -> Vec<WrappedEsmInitTarget> {
  let mut targets = Vec::new();
  let record = &ctx.importer.import_records[rec_idx];
  let Some(importee_idx) = record.resolved_module else { return targets };
  // Reading a binding of an external needs no bundled module to be initialized, even if that
  // binding was merged onto a wrapped module's external import.
  if ctx.modules[importee_idx].is_external() {
    return targets;
  }
  let importee_meta = &ctx.metas[importee_idx];
  let routes_reexport_records =
    ctx.order_wrap_state.has_consumer_local_reexport_records(importee_idx);
  let route_through_transparent_wrapper =
    ctx.order_wrap_state.reexport_init_is_transparent(importee_idx)
      && (record_consumes_static_bindings(ctx.importer, record, rec_idx)
        || ctx.order_wrap_state.is_consumer_local_reexport_route(importee_idx));

  // An eager, unwrapped, included forwarder hosted in the importer's own chunk: it runs before the
  // importer in the shared chunk, so its own `init_*()` emission can be delegated to.
  let importee_is_eager_forwarder =
    ctx.order_wrap_state.esm_init_target(importee_idx, importee_meta).is_none()
      && matches!(importee_meta.wrap_kind(), WrapKind::None)
      && importee_meta.is_included
      && forwarding_module_owns_initialization(importee_idx);

  // Full delegation: off-strict keeps main's behavior (the forwarder owns everything); on-strict
  // this early-out fires only when the forwarder discharges *every* one of its hops, in which case
  // the per-obligation subtraction below would remove all targets anyway.
  if importee_is_eager_forwarder
    && (!ctx.strict_execution_order
      || eager_forwarder_discharges_own_hops(ctx, importee_idx, importee_meta))
  {
    return targets;
  }

  let own_wrapper_is_reachable = wrapped_esm_target_is_reachable(
    importee_idx,
    importee_meta,
    ctx.order_wrap_state,
    wrapper_is_reachable,
  );
  let owns_non_routed_init = routes_reexport_records && own_wrapper_is_reachable;
  if own_wrapper_is_reachable {
    if !route_through_transparent_wrapper && !routes_reexport_records {
      targets.push(WrappedEsmInitTarget::Module(importee_idx));
      return targets;
    }
  }

  if route_through_transparent_wrapper
    && ctx.order_wrap_state.is_consumer_local_reexport_route(importee_idx)
  {
    targets.extend(collect_eager_order_cjs_carriers_for_consumer_local_route(
      ctx,
      importee_idx,
      wrapper_is_reachable,
    ));
  }

  let mut visited_symbols = FxHashSet::default();
  if record.meta.contains(ImportRecordMeta::IsExportStar) {
    for export_name in importee_meta.sorted_and_non_ambiguous_resolved_exports.keys() {
      // A star record initializes only names visible through that record in the importer's
      // namespace. Other consumers can keep a shadowed or ambiguous export's wrapper live.
      if ctx.strict_execution_order
        && (ctx.importer_meta.star_export_record_by_name.get(export_name) != Some(&rec_idx)
          || !ctx.importer_meta.sorted_and_non_ambiguous_resolved_exports.contains_key(export_name))
      {
        continue;
      }
      if owns_non_routed_init && !export_has_consumer_local_init(ctx, importee_idx, export_name) {
        continue;
      }
      let resolved_export = &importee_meta.resolved_exports[export_name];
      add_wrapped_esm_init_targets_for_reexport_export(
        ctx,
        importee_idx,
        export_name,
        &[],
        Some(resolved_export.symbol_ref),
        false,
        wrapper_is_reachable,
        &mut targets,
        &mut visited_symbols,
      );
    }
  } else {
    for (imported_as_ref, named_import) in
      ctx.importer.named_imports.iter().filter(|(_, item)| item.record_idx == rec_idx)
    {
      match &named_import.imported {
        Specifier::Star => {
          add_wrapped_esm_init_targets_for_namespace_consumer(
            ctx,
            *imported_as_ref,
            importee_idx,
            symbol_is_used,
            wrapper_is_reachable,
            &mut targets,
            &mut visited_symbols,
          );
        }
        Specifier::Literal(name) => {
          if owns_non_routed_init && !export_has_consumer_local_init(ctx, importee_idx, name) {
            continue;
          }
          let symbol_ref = importee_meta
            .resolved_exports
            .get(name)
            .map_or(named_import.imported_as, |resolved_export| resolved_export.symbol_ref);
          // Liveness is importer-local. A named binding can itself hold a namespace object, so a
          // statically resolved `binding.member` read routes only that member even when the local
          // facade is absent from UsedSymbolRefs. Filtering by the canonical export would let a
          // different importer that consumes the same leaf resurrect this dead specifier. A
          // re-exported binding is opaque like a re-exported namespace: it can canonically resolve
          // to a namespace whose downstream member reads were statically folded (issue #10690).
          let binding_is_opaque = symbol_is_used(*imported_as_ref)
            || ctx.order_wrap_state.is_consumed_reexport_facade(*imported_as_ref)
            || importer_reexports_binding(ctx.importer, *imported_as_ref)
            || add_wrapped_esm_init_targets_for_static_member_reads(
              ctx,
              *imported_as_ref,
              wrapper_is_reachable,
              &mut targets,
              &mut visited_symbols,
            );
          if binding_is_opaque {
            add_wrapped_esm_init_targets_for_reexport_export(
              ctx,
              importee_idx,
              name,
              &[],
              Some(symbol_ref),
              false,
              wrapper_is_reachable,
              &mut targets,
              &mut visited_symbols,
            );
          }
        }
      }
    }
  }

  // Strict-mode per-obligation delegation to a *partial* forwarder: reaching here with an eager
  // forwarder means it does not discharge all its hops, so subtract exactly the targets it does
  // discharge and keep the rest.
  if importee_is_eager_forwarder {
    let discharged = forwarder_discharged_targets(
      ctx,
      importee_idx,
      symbol_is_used,
      wrapper_is_reachable,
      forwarding_module_owns_initialization,
      visited_forwarders,
    );
    targets.retain(|target| !discharged.contains(target));
  }

  let sort_excluded_forwarder = ctx.strict_execution_order && !importee_meta.is_included;
  if route_through_transparent_wrapper || routes_reexport_records || sort_excluded_forwarder {
    sort_consumer_local_targets(ctx, importee_idx, &mut targets);
  }
  if owns_non_routed_init {
    targets.push(WrappedEsmInitTarget::Module(importee_idx));
  }

  targets
}

fn mixed_module_owns_non_routed_init(
  ctx: &WrappedEsmInitTargetContext<'_>,
  module_idx: ModuleIdx,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
) -> bool {
  ctx.order_wrap_state.has_consumer_local_reexport_records(module_idx)
    && wrapped_esm_target_is_reachable(
      module_idx,
      &ctx.metas[module_idx],
      ctx.order_wrap_state,
      wrapper_is_reachable,
    )
}

fn export_has_consumer_local_init(
  ctx: &WrappedEsmInitTargetContext<'_>,
  module_idx: ModuleIdx,
  name: &str,
) -> bool {
  let Some(module) = ctx.modules[module_idx].as_normal() else { return false };
  let record = module
    .named_exports
    .get(name)
    .and_then(|export| module.named_imports.get(&export.referenced).map(|import| import.record_idx))
    .or_else(|| ctx.metas[module_idx].star_export_record_by_name.get(name).copied());
  record.is_some_and(|rec_idx| {
    ctx.order_wrap_state.is_consumer_local_reexport_record(module_idx, rec_idx)
  })
}

fn sort_consumer_local_targets(
  ctx: &WrappedEsmInitTargetContext<'_>,
  forwarder_idx: ModuleIdx,
  targets: &mut [WrappedEsmInitTarget],
) {
  if targets.len() < 2 {
    return;
  }
  let mut targets_by_owner = FxHashMap::<ModuleIdx, Vec<WrappedEsmInitTarget>>::default();
  let mut ranks = FxHashMap::default();
  for &target in targets.iter() {
    targets_by_owner.entry(target.owner()).or_default().push(target);
    ranks.insert(target, usize::MAX);
  }
  let mut visited = FxHashSet::default();
  let mut next_rank = 0;
  collect_consumer_local_target_order(
    ctx,
    forwarder_idx,
    &targets_by_owner,
    &mut ranks,
    &mut visited,
    &mut next_rank,
  );
  targets.sort_by_key(|target| ranks[target]);
}

fn collect_consumer_local_target_order(
  ctx: &WrappedEsmInitTargetContext<'_>,
  forwarder_idx: ModuleIdx,
  targets_by_owner: &FxHashMap<ModuleIdx, Vec<WrappedEsmInitTarget>>,
  ranks: &mut FxHashMap<WrappedEsmInitTarget, usize>,
  visited: &mut FxHashSet<ModuleIdx>,
  next_rank: &mut usize,
) {
  if !visited.insert(forwarder_idx) {
    return;
  }
  let Some(forwarder) = ctx.modules[forwarder_idx].as_normal() else {
    return;
  };
  let mut named_owners = FxHashMap::<ImportRecordIdx, FxHashSet<ModuleIdx>>::default();
  for (symbol_ref, import) in &forwarder.named_imports {
    named_owners.entry(import.record_idx).or_default().insert(
      canonical_ref_resolving_namespace_before_external_merge(
        ctx.symbol_db,
        ctx.modules,
        *symbol_ref,
      )
      .owner,
    );
  }

  for (rec_idx, rec) in forwarder.import_records.iter_enumerated() {
    // Assign CJS carriers at the record position, then descend into forwarded/excluded modules
    // before ranking `importee_idx` itself so ESM post-order (dependencies before their importer)
    // is preserved when both an intermediate module and its re-exported leaf appear in `targets`.
    let pre_rank = *next_rank;
    *next_rank += 1;
    assign_consumer_local_target_rank(
      ranks,
      WrappedEsmInitTarget::CjsCarrier(OrderCjsCarrierKey {
        importer: forwarder_idx,
        record: rec_idx,
      }),
      pre_rank,
    );
    if let Some(importee_idx) = rec.resolved_module {
      if ctx.order_wrap_state.is_consumer_local_reexport_route(importee_idx)
        || ctx.order_wrap_state.reexport_init_is_transparent(importee_idx)
        || ctx.order_wrap_state.has_consumer_local_reexport_records(importee_idx)
        || !ctx.metas[importee_idx].is_included
      {
        collect_consumer_local_target_order(
          ctx,
          importee_idx,
          targets_by_owner,
          ranks,
          visited,
          next_rank,
        );
      }
      let post_rank = *next_rank;
      *next_rank += 1;
      assign_consumer_local_target_rank(
        ranks,
        WrappedEsmInitTarget::Module(importee_idx),
        post_rank,
      );
    }
    let fallback_rank = *next_rank;
    *next_rank += 1;
    let mut owners = named_owners.remove(&rec_idx).unwrap_or_default();
    if rec.meta.contains(ImportRecordMeta::IsExportStar)
      && let Some(importee_idx) = rec.resolved_module
    {
      owners.extend(ctx.metas[importee_idx].resolved_exports.values().map(|resolved_export| {
        canonical_ref_resolving_namespace_before_external_merge(
          ctx.symbol_db,
          ctx.modules,
          resolved_export.symbol_ref,
        )
        .owner
      }));
    }
    for owner in owners {
      for &target in targets_by_owner.get(&owner).into_iter().flatten() {
        if !matches!(target, WrappedEsmInitTarget::CjsCarrier(key) if key.importer == forwarder_idx)
        {
          assign_consumer_local_target_rank(ranks, target, fallback_rank);
        }
      }
    }
  }
}

fn assign_consumer_local_target_rank(
  ranks: &mut FxHashMap<WrappedEsmInitTarget, usize>,
  target: WrappedEsmInitTarget,
  rank: usize,
) {
  if let Some(target_rank) = ranks.get_mut(&target)
    && *target_rank == usize::MAX
  {
    *target_rank = rank;
  }
}

fn add_eager_order_cjs_carriers_for_consumer_local_route(
  ctx: &WrappedEsmInitTargetContext<'_>,
  module_idx: ModuleIdx,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
  targets: &mut Vec<WrappedEsmInitTarget>,
  visited: &mut FxHashSet<ModuleIdx>,
) {
  if !visited.insert(module_idx) {
    return;
  }
  let Some(module) = ctx.modules[module_idx].as_normal() else {
    return;
  };
  for (rec_idx, rec) in module.import_records.iter_enumerated() {
    let key = OrderCjsCarrierKey { importer: module_idx, record: rec_idx };
    if ctx.order_wrap_state.order_cjs_carrier(key).is_some_and(|carrier| carrier.eager) {
      add_order_cjs_carrier_target(ctx, key, wrapper_is_reachable, targets);
      continue;
    }
    if let Some(importee_idx) = rec.resolved_module
      && ctx.order_wrap_state.is_consumer_local_reexport_route(importee_idx)
      // Every forwarding hop must retain side effects. Without this per-hop gate, a deeper eager
      // carrier would leak through an outer `moduleSideEffects: false` barrel.
      && module.side_effects.has_side_effects()
      && ctx.modules[importee_idx].side_effects().has_side_effects()
    {
      add_eager_order_cjs_carriers_for_consumer_local_route(
        ctx,
        importee_idx,
        wrapper_is_reachable,
        targets,
        visited,
      );
    }
  }
}

/// Route a namespace import through only the members this importer actually reads. A statically
/// resolved `ns.x` reference retains `x`, not every export of the namespace; only an opaque use
/// such as passing `ns` as a value, computed access, re-export, or `eval` expands the full
/// non-ambiguous namespace. This is deliberately importer-local: module-global namespace or leaf
/// liveness can be caused by a different consumer and would reopen tree-shaking for this record.
/// See `internal-docs/code-splitting/design.md#tree-shaking-parity-across-strict-modes`.
fn add_wrapped_esm_init_targets_for_namespace_consumer(
  ctx: &WrappedEsmInitTargetContext<'_>,
  namespace_ref: SymbolRef,
  importee_idx: ModuleIdx,
  symbol_is_used: &impl Fn(SymbolRef) -> bool,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
  targets: &mut Vec<WrappedEsmInitTarget>,
  visited_symbols: &mut FxHashSet<SymbolRef>,
) {
  // A re-exported namespace binding is opaque to this importer: downstream consumers can read any
  // member through the importer's export surface, and a statically folded `ns.x` read leaves no
  // importer-local reference behind for the member-read scan below (issue #10690). Dead leaves
  // stay pruned by the per-target reachability gates.
  let opaque_namespace_use = symbol_is_used(namespace_ref)
    || importer_reexports_binding(ctx.importer, namespace_ref)
    || add_wrapped_esm_init_targets_for_static_member_reads(
      ctx,
      namespace_ref,
      wrapper_is_reachable,
      targets,
      visited_symbols,
    );

  if opaque_namespace_use {
    let importee_meta = &ctx.metas[importee_idx];
    let owns_non_routed_init =
      mixed_module_owns_non_routed_init(ctx, importee_idx, wrapper_is_reachable);
    for export_name in importee_meta.sorted_and_non_ambiguous_resolved_exports.keys() {
      if owns_non_routed_init && !export_has_consumer_local_init(ctx, importee_idx, export_name) {
        continue;
      }
      let resolved_export = &importee_meta.resolved_exports[export_name];
      add_wrapped_esm_init_targets_for_reexport_export(
        ctx,
        importee_idx,
        export_name,
        &[],
        Some(resolved_export.symbol_ref),
        false,
        wrapper_is_reachable,
        targets,
        visited_symbols,
      );
    }
  }
}

/// Whether the importer re-exports this local import binding. Membership is scan-time export
/// surface data, deliberately not consumption-gated: a statically folded downstream read leaves no
/// liveness trace on the facade chain, and a genuinely dead re-export routes nothing anyway
/// because every target is gated on an included wrapper in a live chunk (issue #10690).
pub fn importer_reexports_binding(importer: &NormalModule, local_ref: SymbolRef) -> bool {
  importer.named_exports.values().any(|export| export.referenced == local_ref)
}

/// Route statically resolved member reads of one local import facade and report whether any use is
/// opaque, in which case the caller must also initialize the imported binding as a whole.
fn add_wrapped_esm_init_targets_for_static_member_reads(
  ctx: &WrappedEsmInitTargetContext<'_>,
  local_ref: SymbolRef,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
  targets: &mut Vec<WrappedEsmInitTarget>,
  visited_symbols: &mut FxHashSet<SymbolRef>,
) -> bool {
  let mut opaque_use = false;
  let local_import = ctx.importer.named_imports.get(&local_ref);
  let consumer_local_namespace = local_import
    .filter(|import| matches!(import.imported, Specifier::Star))
    .and_then(|import| ctx.importer.import_records[import.record_idx].resolved_module)
    .filter(|module_idx| mixed_module_owns_non_routed_init(ctx, *module_idx, wrapper_is_reachable));

  for (stmt_idx, stmt_info) in ctx.stmt_infos[ctx.importer.idx].iter_enumerated() {
    if !ctx.importer_meta.stmt_info_included.has_bit(stmt_idx) {
      continue;
    }
    for reference in &stmt_info.referenced_symbols {
      match reference {
        SymbolOrMemberExprRef::Symbol(symbol_ref) if *symbol_ref == local_ref => {
          opaque_use = true;
        }
        SymbolOrMemberExprRef::MemberExpr(member_expr) if member_expr.object_ref == local_ref => {
          // The finalizer calls this init at the property access. Forwarding the namespace
          // through an eager import of a barrel does not evaluate the deferred target.
          if ctx.importer_meta.deferred_access_targets.contains_key(&member_expr.node_id) {
            continue;
          }
          if let Some(module_idx) = consumer_local_namespace
            && let Some(property) = member_expr.prop_and_span_list.first()
            && !export_has_consumer_local_init(ctx, module_idx, &property.name)
          {
            continue;
          }
          match member_expr.resolution(&ctx.importer_meta.resolved_member_expr_refs) {
            Some(resolution) => {
              if let Some(symbol_ref) = resolution.resolved {
                let skip_leaf_symbol = symbol_is_always_inlined(ctx, symbol_ref)
                  && !declaring_module_has_side_effects(ctx, symbol_ref);
                if ctx.strict_execution_order
                  && let Some(named_import) = local_import
                  && let Some(importee_idx) =
                    ctx.importer.import_records[named_import.record_idx].resolved_module
                {
                  match &named_import.imported {
                    Specifier::Star => {
                      if let Some((first_prop, rest_props)) =
                        member_expr.prop_and_span_list.split_first()
                      {
                        add_wrapped_esm_init_targets_for_reexport_export(
                          ctx,
                          importee_idx,
                          &first_prop.name,
                          rest_props,
                          Some(symbol_ref),
                          skip_leaf_symbol,
                          wrapper_is_reachable,
                          targets,
                          visited_symbols,
                        );
                        continue;
                      }
                    }
                    Specifier::Literal(name) => {
                      add_wrapped_esm_init_targets_for_reexport_export(
                        ctx,
                        importee_idx,
                        name,
                        &member_expr.prop_and_span_list,
                        Some(symbol_ref),
                        skip_leaf_symbol,
                        wrapper_is_reachable,
                        targets,
                        visited_symbols,
                      );
                      continue;
                    }
                  }
                }
                if !skip_leaf_symbol {
                  add_wrapped_esm_init_target_for_symbol(
                    ctx,
                    symbol_ref,
                    wrapper_is_reachable,
                    targets,
                    visited_symbols,
                  );
                }
              }
            }
            None => opaque_use = true,
          }
        }
        _ => {}
      }
    }
  }
  opaque_use
}

enum ReexportHop {
  CjsCarrier(OrderCjsCarrierKey),
  Deferred,
  Named { importee_idx: ModuleIdx, next_export_name: CompactStr },
  Namespace { importee_idx: Option<ModuleIdx>, symbol_ref: SymbolRef },
}

fn next_reexport_hop(
  ctx: &WrappedEsmInitTargetContext<'_>,
  module: &NormalModule,
  meta: &LinkingMetadata,
  export_name: &str,
) -> Option<ReexportHop> {
  if let Some(named_export) = module.named_exports.get(export_name) {
    let named_import = module.named_imports.get(&named_export.referenced)?;
    let rec_idx = named_import.record_idx;
    let carrier_key = OrderCjsCarrierKey { importer: module.idx, record: rec_idx };
    if ctx.order_wrap_state.has_order_cjs_carrier(carrier_key) {
      return Some(ReexportHop::CjsCarrier(carrier_key));
    }
    let rec = &module.import_records[rec_idx];
    if rec.is_defer_phase() {
      return Some(ReexportHop::Deferred);
    }
    let importee_idx = rec.resolved_module?;
    let traversable_esm = !ctx.modules[importee_idx].is_external()
      && !matches!(ctx.metas[importee_idx].wrap_kind(), WrapKind::Cjs);
    return match &named_import.imported {
      Specifier::Literal(next_name) => traversable_esm
        .then(|| ReexportHop::Named { importee_idx, next_export_name: next_name.clone() }),
      Specifier::Star => Some(ReexportHop::Namespace {
        importee_idx: traversable_esm.then_some(importee_idx),
        symbol_ref: meta
          .resolved_exports
          .get(export_name)
          .map_or(named_export.referenced, |export| export.symbol_ref),
      }),
    };
  }
  if let Some(&rec_idx) = meta.star_export_record_by_name.get(export_name) {
    let rec = &module.import_records[rec_idx];
    if rec.is_defer_phase() {
      return Some(ReexportHop::Deferred);
    }
    let importee_idx = rec.resolved_module?;
    if ctx.modules[importee_idx].is_external()
      || matches!(ctx.metas[importee_idx].wrap_kind(), WrapKind::Cjs)
    {
      return None;
    }
    return Some(ReexportHop::Named {
      importee_idx,
      next_export_name: CompactStr::new(export_name),
    });
  }
  None
}

/// Walk the re-export chain of `(start_module_idx, export_name)` in strict mode so included,
/// non-transparent wrapped intermediate modules (such as a `sideEffects`-listed module sitting
/// between two re-exports, issue #12524) are initialized in ESM post-order rather than being
/// skipped by canonical symbol resolution.
#[expect(clippy::too_many_arguments)]
fn add_wrapped_esm_init_targets_for_reexport_export(
  ctx: &WrappedEsmInitTargetContext<'_>,
  start_module_idx: ModuleIdx,
  export_name: &str,
  remaining_props: &[MemberExprProp],
  fallback_symbol: Option<SymbolRef>,
  skip_leaf_symbol: bool,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
  targets: &mut Vec<WrappedEsmInitTarget>,
  visited_symbols: &mut FxHashSet<SymbolRef>,
) {
  if !ctx.strict_execution_order {
    if !skip_leaf_symbol
      && let Some(symbol_ref) = fallback_symbol.or_else(|| {
        ctx.metas[start_module_idx].resolved_exports.get(export_name).map(|e| e.symbol_ref)
      })
    {
      add_wrapped_esm_init_target_for_symbol(
        ctx,
        symbol_ref,
        wrapper_is_reachable,
        targets,
        visited_symbols,
      );
    }
    return;
  }

  let mut visited_hops = FxHashSet::default();
  walk_reexport_chain_init_targets(
    ctx,
    start_module_idx,
    export_name,
    remaining_props,
    true,
    fallback_symbol,
    skip_leaf_symbol,
    wrapper_is_reachable,
    targets,
    visited_symbols,
    &mut visited_hops,
  );
}

#[expect(clippy::too_many_arguments)]
fn walk_reexport_chain_init_targets(
  ctx: &WrappedEsmInitTargetContext<'_>,
  module_idx: ModuleIdx,
  export_name: &str,
  remaining_props: &[MemberExprProp],
  is_root: bool,
  fallback_symbol: Option<SymbolRef>,
  skip_leaf_symbol: bool,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
  targets: &mut Vec<WrappedEsmInitTarget>,
  visited_symbols: &mut FxHashSet<SymbolRef>,
  visited_hops: &mut FxHashSet<(ModuleIdx, CompactStr, usize)>,
) {
  if !visited_hops.insert((module_idx, CompactStr::new(export_name), remaining_props.len())) {
    return;
  }
  let Some(module) = ctx.modules[module_idx].as_normal() else {
    return;
  };
  let meta = &ctx.metas[module_idx];
  let hop = next_reexport_hop(ctx, module, meta, export_name);

  let mut own_target_after_children = false;
  if !is_root {
    let own_wrapper_reachable =
      wrapped_esm_target_is_reachable(module_idx, meta, ctx.order_wrap_state, wrapper_is_reachable);
    let is_transparent = ctx.order_wrap_state.reexport_init_is_transparent(module_idx)
      || ctx.order_wrap_state.is_consumer_local_reexport_route(module_idx);
    let routes_this_export = ctx.order_wrap_state.has_consumer_local_reexport_records(module_idx)
      && export_has_consumer_local_init(ctx, module_idx, export_name);
    if own_wrapper_reachable && !is_transparent {
      if !routes_this_export {
        if hop.is_some() || !skip_leaf_symbol {
          let target = WrappedEsmInitTarget::Module(module_idx);
          if !targets.contains(&target) {
            targets.push(target);
          }
        }
        return;
      }
      own_target_after_children = true;
    }
  }

  match hop {
    Some(ReexportHop::CjsCarrier(key)) => {
      add_order_cjs_carrier_target(ctx, key, wrapper_is_reachable, targets);
    }
    Some(ReexportHop::Deferred) => {}
    Some(ReexportHop::Named { importee_idx, next_export_name }) => {
      walk_reexport_chain_init_targets(
        ctx,
        importee_idx,
        &next_export_name,
        remaining_props,
        false,
        fallback_symbol,
        skip_leaf_symbol,
        wrapper_is_reachable,
        targets,
        visited_symbols,
        visited_hops,
      );
    }
    Some(ReexportHop::Namespace { importee_idx, symbol_ref }) => {
      if let Some(importee_idx) = importee_idx
        && let Some((next_prop, rest_props)) = remaining_props.split_first()
      {
        walk_reexport_chain_init_targets(
          ctx,
          importee_idx,
          &next_prop.name,
          rest_props,
          false,
          fallback_symbol,
          skip_leaf_symbol,
          wrapper_is_reachable,
          targets,
          visited_symbols,
          visited_hops,
        );
      } else if !skip_leaf_symbol {
        add_wrapped_esm_init_target_for_symbol(
          ctx,
          symbol_ref,
          wrapper_is_reachable,
          targets,
          visited_symbols,
        );
      }
    }
    None => {
      if !skip_leaf_symbol
        && let Some(symbol_ref) =
          meta.resolved_exports.get(export_name).map(|export| export.symbol_ref).or(fallback_symbol)
      {
        add_wrapped_esm_init_target_for_symbol(
          ctx,
          symbol_ref,
          wrapper_is_reachable,
          targets,
          visited_symbols,
        );
      }
    }
  }

  if own_target_after_children {
    let target = WrappedEsmInitTarget::Module(module_idx);
    if !targets.contains(&target) {
      targets.push(target);
    }
  }
}

/// Match the inclusion pass's constant bypass for a resolved namespace member. The decision must
/// be per reference: consulting global symbol liveness alone lets another importer that needs the
/// same constant make this consumer initialize a module whose value was inlined here.
fn symbol_is_always_inlined(ctx: &WrappedEsmInitTargetContext<'_>, symbol_ref: SymbolRef) -> bool {
  let Some(mode) = ctx.inline_const_mode else {
    return false;
  };
  let canonical_ref = ctx.symbol_db.canonical_ref_for(symbol_ref);
  ctx.constant_value_map.get(&canonical_ref).is_some_and(|meta| {
    !meta.commonjs_export && (mode != InlineConstMode::Smart || meta.safe_to_inline)
  })
}

/// Whether the module that declares the symbol, or one of its dependencies, has side effects. The
/// inclusion pass keeps such a module when its constant is inlined, so the read still initializes it.
fn declaring_module_has_side_effects(
  ctx: &WrappedEsmInitTargetContext<'_>,
  symbol_ref: SymbolRef,
) -> bool {
  let owner = ctx.symbol_db.canonical_ref_for(symbol_ref).owner;
  ctx.modules[owner].side_effects().has_side_effects()
    || ctx.metas[owner].has_side_effectful_dependency(ctx.modules)
}

/// Whether this record has a statically resolvable binding consumer. A side-effect-only import has
/// no binding path to route and must keep calling a transparent wrapper directly.
fn record_consumes_static_bindings(
  importer: &NormalModule,
  record: &ResolvedImportRecord,
  rec_idx: ImportRecordIdx,
) -> bool {
  record.meta.contains(ImportRecordMeta::IsExportStar)
    || importer.named_imports.values().any(|import| import.record_idx == rec_idx)
}

fn add_wrapped_esm_init_target_for_symbol(
  ctx: &WrappedEsmInitTargetContext<'_>,
  symbol_ref: SymbolRef,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
  targets: &mut Vec<WrappedEsmInitTarget>,
  visited_symbols: &mut FxHashSet<SymbolRef>,
) {
  let canonical_ref =
    canonical_ref_resolving_namespace_before_external_merge(ctx.symbol_db, ctx.modules, symbol_ref);
  let mut carrier_keys = ctx.order_wrap_state.order_cjs_carriers_for_symbol(symbol_ref);
  if carrier_keys.is_empty() && canonical_ref != symbol_ref {
    carrier_keys = ctx.order_wrap_state.order_cjs_carriers_for_symbol(canonical_ref);
  }
  if !carrier_keys.is_empty() {
    for &key in carrier_keys {
      add_order_cjs_carrier_target(ctx, key, wrapper_is_reachable, targets);
    }
    return;
  }
  if !visited_symbols.insert(canonical_ref) {
    return;
  }
  let meta = &ctx.metas[canonical_ref.owner];
  // The deferred namespace object (`x_deferred`) sits outside `init_x`, and a read of it must not
  // evaluate `x`: an access through the object evaluates it. An import of a re-exported deferred
  // namespace (`export { ns }`) reaches this symbol.
  if meta.deferred_namespace_ref == Some(canonical_ref) {
    return;
  }
  let transparent_order_wrapper =
    ctx.order_wrap_state.reexport_init_is_transparent(canonical_ref.owner);
  if wrapped_esm_target_is_reachable(
    canonical_ref.owner,
    meta,
    ctx.order_wrap_state,
    wrapper_is_reachable,
  ) && !transparent_order_wrapper
  {
    targets.push(WrappedEsmInitTarget::Module(canonical_ref.owner));
    return;
  }

  let Some(module) = ctx.modules[canonical_ref.owner].as_normal() else {
    return;
  };
  let importer_is_order_wrapped = ctx
    .order_wrap_state
    .esm_init_target(ctx.importer.idx, ctx.importer_meta)
    .is_some_and(|target| matches!(target.origin, EsmInitOrigin::ExecutionOrder));
  if module.namespace_object_ref != canonical_ref
    || (meta.is_included && !transparent_order_wrapper)
    || (!transparent_order_wrapper && !importer_is_order_wrapped)
  {
    return;
  }

  for export_name in meta.sorted_and_non_ambiguous_resolved_exports.keys() {
    let resolved_export = &meta.resolved_exports[export_name];
    add_wrapped_esm_init_target_for_symbol(
      ctx,
      resolved_export.symbol_ref,
      wrapper_is_reachable,
      targets,
      visited_symbols,
    );
  }
}

/// Whether a static import record has importer-local binding demand even when tree shaking removes
/// the import declaration itself. Re-export flattening commonly excludes the declaration after its
/// binding resolves to a leaf; code-splitting placement must still route that consumer to the same
/// leaf/carrier that Emit/Register will use after wrapping.
pub fn import_record_has_live_binding_consumer(
  ctx: &WrappedEsmInitTargetContext<'_>,
  rec_idx: ImportRecordIdx,
  symbol_is_used: impl Fn(SymbolRef) -> bool,
) -> bool {
  ctx.importer.named_imports.iter().filter(|(_, import)| import.record_idx == rec_idx).any(
    |(local_ref, _)| {
      symbol_is_used(*local_ref)
        || ctx.order_wrap_state.is_consumed_reexport_facade(*local_ref)
        || ctx.stmt_infos[ctx.importer.idx].iter_enumerated().any(|(stmt_idx, stmt_info)| {
          ctx.importer_meta.stmt_info_included.has_bit(stmt_idx)
            && stmt_info.referenced_symbols.iter().any(|reference| match reference {
              SymbolOrMemberExprRef::Symbol(symbol_ref) => symbol_ref == local_ref,
              SymbolOrMemberExprRef::MemberExpr(member_expr) => {
                member_expr.object_ref == *local_ref
              }
            })
        })
    },
  )
}

fn add_order_cjs_carrier_target(
  ctx: &WrappedEsmInitTargetContext<'_>,
  key: OrderCjsCarrierKey,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
  targets: &mut Vec<WrappedEsmInitTarget>,
) {
  let Some(carrier) = ctx.order_wrap_state.order_cjs_carrier(key) else {
    return;
  };
  let target = WrappedEsmInitTarget::CjsCarrier(key);
  if wrapper_is_reachable(carrier.wrapper_ref) && !targets.contains(&target) {
    targets.push(target);
  }
}

fn wrapped_esm_target_is_reachable(
  module_idx: ModuleIdx,
  meta: &LinkingMetadata,
  order_wrap_state: &OrderWrapState,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
) -> bool {
  order_wrap_state
    .esm_init_target(module_idx, meta)
    .is_some_and(|target| wrapper_is_reachable(target.wrapper_ref))
    && meta.is_included
    && !matches!(meta.concatenated_wrapped_module_kind, ConcatenateWrappedModuleKind::Inner)
}

/// Whether an included, unwrapped forwarder discharges every static-import obligation.
/// An import discharges its targets only when [`record_is_init_obligation`] lets the forwarder
/// emit them, so a consumer-local route discharges nothing. When some import does not discharge,
/// the caller delegates only the targets collected by [`forwarder_discharged_targets`].
fn eager_forwarder_discharges_own_hops(
  ctx: &WrappedEsmInitTargetContext<'_>,
  module_idx: ModuleIdx,
  meta: &LinkingMetadata,
) -> bool {
  let Some(module) = ctx.modules[module_idx].as_normal() else {
    return true;
  };
  ctx.stmt_infos[module_idx].iter_enumerated_without_namespace_stmt().all(
    |(stmt_idx, stmt_info)| {
      stmt_info.import_records.iter().all(|rec_idx| {
        let rec = &module.import_records[*rec_idx];
        rec.kind != ImportKind::Import
          || rec.is_defer_phase()
          || record_is_init_obligation(
            ObligationPurpose::Emit,
            ctx.order_wrap_state,
            module,
            rec,
            *rec_idx,
            meta.stmt_info_included.has_bit(stmt_idx),
          )
      })
    },
  )
}

/// The exact set of wrapped-ESM modules a *partial* eager forwarder discharges through its own
/// finalized statements: for each of the forwarder's **included**, non-nested static-import
/// records, the init targets that record's own emission reaches, resolved by the same collector the
/// forwarder itself runs when finalized (so this equals what the forwarder emits, never a superset —
/// subtracting it can only remove a redundant caller-side init, never a needed one).
///
/// A record tree-shaking excluded, or suppressed as a nested walk-through interior, emits nothing at
/// the forwarder and so discharges nothing (the caller must still own those). The forwarder is
/// hosted in the caller's own chunk (the delegation gate requires it), so the caller's
/// `wrapper_is_reachable` / same-chunk predicates apply unchanged to the forwarder's records.
/// `visited_forwarders` breaks same-chunk forwarder cycles by discharging nothing on re-entry
/// (under-approximating — a kept redundant init, never a dropped one).
fn forwarder_discharged_targets(
  ctx: &WrappedEsmInitTargetContext<'_>,
  forwarder_idx: ModuleIdx,
  symbol_is_used: &impl Fn(SymbolRef) -> bool,
  wrapper_is_reachable: &impl Fn(SymbolRef) -> bool,
  forwarding_module_owns_initialization: &impl Fn(ModuleIdx) -> bool,
  visited_forwarders: &mut FxHashSet<ModuleIdx>,
) -> FxHashSet<WrappedEsmInitTarget> {
  let mut discharged = FxHashSet::default();
  if !visited_forwarders.insert(forwarder_idx) {
    return discharged;
  }
  let Some(forwarder) = ctx.modules[forwarder_idx].as_normal() else {
    return discharged;
  };
  let forwarder_meta = &ctx.metas[forwarder_idx];
  let forwarder_ctx = WrappedEsmInitTargetContext {
    importer: forwarder,
    importer_meta: forwarder_meta,
    modules: ctx.modules,
    metas: ctx.metas,
    stmt_infos: ctx.stmt_infos,
    symbol_db: ctx.symbol_db,
    constant_value_map: ctx.constant_value_map,
    inline_const_mode: ctx.inline_const_mode,
    order_wrap_state: ctx.order_wrap_state,
    strict_execution_order: ctx.strict_execution_order,
  };
  // The forwarder's own emission contract is exactly Emit's: included statements, nested records
  // silent — enumerate its discharging records through the same purpose-gated enumerator.
  for_each_init_obligation_record(
    ObligationPurpose::Emit,
    forwarder,
    forwarder_meta,
    ctx.stmt_infos,
    ctx.order_wrap_state,
    |rec_idx| {
      discharged.extend(collect_esm_init_targets_for_record(
        &forwarder_ctx,
        rec_idx,
        symbol_is_used,
        wrapper_is_reachable,
        forwarding_module_owns_initialization,
        visited_forwarders,
      ));
    },
  );
  discharged
}

/// Follow excluded re-exports through barrels to included wrapped importees — the excluded-hop
/// router shared by final metadata, cycle projection, and pre-chunk reachability.
///
/// Called with `retained_reexport_path: None` on a *non-included* forwarder, it walks the
/// forwarder's static imports to the wrapped modules they reach. `Some(path)` follows retained
/// re-export records and their required eager carriers. Callers supply target liveness and ownership:
/// pre-chunk reachability uses included declarations, while final metadata and cycle projection
/// use live chunks and same-chunk delegation.
#[expect(clippy::too_many_arguments)]
pub fn collect_order_wrap_esm_init_targets(
  modules: &IndexModules,
  metas: &LinkingMetadataVec,
  order_state: &OrderWrapState,
  root: ModuleIdx,
  retained_reexport_path: Option<&[(ModuleIdx, ImportRecordIdx)]>,
  visited: &mut FxHashSet<ModuleIdx>,
  targets: &mut Vec<WrappedEsmInitTarget>,
  target_is_reachable: &impl Fn(WrappedEsmInitTarget) -> bool,
  forwarding_module_owns_initialization: &impl Fn(ModuleIdx) -> bool,
) {
  if retained_reexport_path.is_none() && order_state.is_consumer_local_reexport_route(root) {
    collect_live_eager_carriers_for_consumer_local_route(
      modules,
      order_state,
      root,
      visited,
      targets,
      target_is_reachable,
    );
    return;
  }

  let retained_reexport_records = retained_reexport_path
    .map(|path| path.iter().copied().collect::<FxHashSet<(ModuleIdx, ImportRecordIdx)>>());
  let eager_retained_path_modules = retained_reexport_records
    .as_ref()
    .map(|path| collect_eager_retained_path_modules(modules, root, path));
  let mut stack = vec![OrderInitTraversalItem::Module(root)];
  while let Some(item) = stack.pop() {
    let module_idx = match item {
      OrderInitTraversalItem::Module(module_idx) => module_idx,
      OrderInitTraversalItem::Target(target) => {
        targets.push(target);
        continue;
      }
    };
    let Module::Normal(importee) = &modules[module_idx] else { continue };
    let importee_linking_info = &metas[importee.idx];

    if !visited.insert(importee.idx) {
      continue;
    }

    // The caller supplies declaration liveness before placement and live-chunk liveness after it.
    let transparent_retained_waypoint = (retained_reexport_path.is_some()
      && order_state.reexport_init_is_transparent(importee.idx))
      || order_state.is_consumer_local_reexport_route(importee.idx);
    let routes_retained_records = retained_reexport_records.as_ref().is_some_and(|path| {
      importee.import_records.iter_enumerated().any(|(rec_idx, _)| {
        path.contains(&(importee.idx, rec_idx))
          && order_state.is_consumer_local_reexport_record(importee.idx, rec_idx)
      })
    });
    let owns_non_routed_init = importee_linking_info.is_included
      && target_is_reachable(WrappedEsmInitTarget::Module(importee.idx))
      && !transparent_retained_waypoint;
    if owns_non_routed_init {
      if !routes_retained_records {
        targets.push(WrappedEsmInitTarget::Module(importee.idx));
        continue;
      }
      stack.push(OrderInitTraversalItem::Target(WrappedEsmInitTarget::Module(importee.idx)));
    }

    if (!routes_retained_records
      && retained_reexport_path.is_none()
      && importee_linking_info.is_included
      && forwarding_module_owns_initialization(importee.idx))
      || !matches!(importee.exports_kind, ExportsKind::Esm | ExportsKind::None)
    {
      continue;
    }

    // Traverse static imports to included wrapped importees. Push children in reverse to preserve
    // source-order visitation.
    for (rec_idx, rec) in importee.import_records.iter_enumerated().rev() {
      if owns_non_routed_init
        && routes_retained_records
        && !order_state.is_consumer_local_reexport_record(importee.idx, rec_idx)
      {
        continue;
      }
      if retained_reexport_records
        .as_ref()
        .is_some_and(|path| !path.contains(&(importee.idx, rec_idx)))
      {
        if eager_retained_path_modules
          .as_ref()
          .is_some_and(|modules| modules.contains(&importee.idx))
          && let Some(carrier) = order_state
            .order_cjs_carrier(OrderCjsCarrierKey { importer: importee.idx, record: rec_idx })
          && carrier.eager
          && target_is_reachable(WrappedEsmInitTarget::CjsCarrier(OrderCjsCarrierKey {
            importer: importee.idx,
            record: rec_idx,
          }))
        {
          stack.push(OrderInitTraversalItem::Target(WrappedEsmInitTarget::CjsCarrier(
            OrderCjsCarrierKey { importer: importee.idx, record: rec_idx },
          )));
        }
        continue;
      }
      if rec.kind == ImportKind::Import
        && !rec.is_defer_phase()
        && let Some(sub_importee_idx) = rec.resolved_module
      {
        let carrier_key = OrderCjsCarrierKey { importer: importee.idx, record: rec_idx };
        if order_state.has_order_cjs_carrier(carrier_key) {
          if target_is_reachable(WrappedEsmInitTarget::CjsCarrier(carrier_key)) {
            stack
              .push(OrderInitTraversalItem::Target(WrappedEsmInitTarget::CjsCarrier(carrier_key)));
          }
          continue;
        }
        stack.push(OrderInitTraversalItem::Module(sub_importee_idx));
      }
    }
  }
}

/// Modules reached by a retained re-export path without crossing a `moduleSideEffects: false`
/// boundary. An eager carrier outside the selected binding path is an execution dependency only
/// while every forwarding hop retains side effects. Compute the path-wide permission up front so
/// a module reached by converging retained paths is allowed when any fully effectful path reaches
/// it, independent of DFS visitation order. Carriers explicitly selected by the retained path do
/// not consult this set: binding demand still has to initialize them across a pure boundary.
fn collect_eager_retained_path_modules(
  modules: &IndexModules,
  root: ModuleIdx,
  retained_records: &FxHashSet<(ModuleIdx, ImportRecordIdx)>,
) -> FxHashSet<ModuleIdx> {
  let mut eager_modules = FxHashSet::default();
  eager_modules.insert(root);
  let mut stack = vec![root];

  while let Some(module_idx) = stack.pop() {
    let Some(module) = modules[module_idx].as_normal() else {
      continue;
    };
    if !module.side_effects.has_side_effects() {
      continue;
    }
    for (rec_idx, rec) in module.import_records.iter_enumerated() {
      if rec.kind != ImportKind::Import
        || rec.is_defer_phase()
        || !retained_records.contains(&(module_idx, rec_idx))
      {
        continue;
      }
      let Some(importee_idx) = rec.resolved_module else {
        continue;
      };
      if modules[importee_idx].side_effects().has_side_effects()
        && eager_modules.insert(importee_idx)
      {
        stack.push(importee_idx);
      }
    }
  }

  eager_modules
}

fn collect_live_eager_carriers_for_consumer_local_route(
  modules: &IndexModules,
  order_state: &OrderWrapState,
  module_idx: ModuleIdx,
  visited: &mut FxHashSet<ModuleIdx>,
  targets: &mut Vec<WrappedEsmInitTarget>,
  target_is_reachable: &impl Fn(WrappedEsmInitTarget) -> bool,
) {
  if !visited.insert(module_idx) {
    return;
  }
  let Some(module) = modules[module_idx].as_normal() else {
    return;
  };
  for (rec_idx, rec) in module.import_records.iter_enumerated() {
    let key = OrderCjsCarrierKey { importer: module_idx, record: rec_idx };
    if let Some(carrier) = order_state.order_cjs_carrier(key) {
      if carrier.eager && target_is_reachable(WrappedEsmInitTarget::CjsCarrier(key)) {
        targets.push(WrappedEsmInitTarget::CjsCarrier(key));
      }
      continue;
    }
    if let Some(importee_idx) = rec.resolved_module
      && order_state.is_consumer_local_reexport_route(importee_idx)
      // Keep the precomputed excluded-hop path under the same per-hop
      // `moduleSideEffects` boundary as importer-local record routing.
      && module.side_effects.has_side_effects()
      && modules[importee_idx].side_effects().has_side_effects()
    {
      collect_live_eager_carriers_for_consumer_local_route(
        modules,
        order_state,
        importee_idx,
        visited,
        targets,
        target_is_reachable,
      );
    }
  }
}
