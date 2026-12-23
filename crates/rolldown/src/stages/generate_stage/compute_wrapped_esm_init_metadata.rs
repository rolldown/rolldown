#![forbid(unsafe_code)]

use std::ops::Deref;

use rolldown_common::{
  ChunkIdx, ConstExportMeta, ImportKind, ImportRecordIdx, ImportRecordMeta, IndexModules,
  InlineConstMode, Module, ModuleIdx, ModuleNamespaceIncludedReason, NormalModule, StmtInfoIdx,
  StmtInfos, SymbolOrMemberExprRef, SymbolRef, SymbolRefDb, UsedSymbolRefsView, WrapKind,
};
use rolldown_ecmascript::EcmaAst;
use rolldown_utils::{index_vec_ext::IndexVecRefExt, rayon::ParallelIterator as _};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  chunk_graph::ChunkGraph,
  esm_init_obligations::{
    WrappedEsmInitTarget, WrappedEsmInitTargetContext, collect_order_wrap_esm_init_targets,
    collect_wrapped_esm_init_targets_for_import_record,
    collect_wrapped_esm_init_targets_for_module_namespace, import_record_has_live_binding_consumer,
    importer_reexports_binding, reexport_record_owns_hop,
  },
  type_alias::{IndexEcmaAst, IndexStmtInfos},
  types::linking_metadata::{LinkingMetadata, LinkingMetadataVec},
};

use super::{
  GenerateStage,
  order_wrap_state::{ConsumedReexportPath, EsmInitOrigin, OrderImportKey, OrderWrapState},
};

/// An artifact whose owner can only read the sealed value.
///
/// Construction is private to this leaf module, and the wrapper exposes neither `DerefMut` nor an
/// unwrap operation. Once a value crosses this boundary, re-owning it cannot make it mutable again.
#[derive(Debug)]
pub struct Sealed<T>(T);

impl<T> Sealed<T> {
  fn new(value: T) -> Self {
    Self(value)
  }
}

impl<T> Deref for Sealed<T> {
  type Target = T;

  fn deref(&self) -> &Self::Target {
    &self.0
  }
}

/// Final post-chunking facts needed to emit wrapped ESM initialization.
///
/// This artifact is deliberately separate from both link-owned [`LinkingMetadata`] and
/// order-lowering-owned [`OrderWrapState`]. It is sealed for one chunk layout and shared by
/// cross-chunk linking and module finalization. `finalize_chunk_plan` derives this result after
/// the runtime sweep and replaces it if facade creation changes the layout.
#[derive(Debug)]
pub struct FinalEsmInitMetadata {
  modules: FxHashMap<ModuleIdx, ModuleEsmInitMetadata>,
}

impl FinalEsmInitMetadata {
  pub(crate) fn init_is_noop(&self, module_idx: ModuleIdx) -> bool {
    self.modules.get(&module_idx).is_some_and(|metadata| metadata.init_is_noop)
  }

  pub(crate) fn initializes_namespace(&self, module_idx: ModuleIdx) -> bool {
    self.modules.get(&module_idx).is_some_and(|metadata| metadata.initializes_namespace)
  }

  pub(crate) fn transitive_init_targets(
    &self,
    module_idx: ModuleIdx,
  ) -> Option<&FxHashMap<StmtInfoIdx, Vec<WrappedEsmInitTarget>>> {
    self.modules.get(&module_idx).map(|metadata| &metadata.transitive_init_targets)
  }
}

#[derive(Debug)]
struct ModuleEsmInitMetadata {
  init_is_noop: bool,
  initializes_namespace: bool,
  transitive_init_targets: FxHashMap<StmtInfoIdx, Vec<WrappedEsmInitTarget>>,
}

impl GenerateStage<'_> {
  /// Compute the immutable no-op and excluded-statement init facts for a chunk layout.
  /// Cross-chunk linking and module finalization must use the same layout's result.
  pub(super) fn compute_wrapped_esm_init_metadata(
    &self,
    ast_table: &IndexEcmaAst,
    chunk_graph: &ChunkGraph,
    order_state: &OrderWrapState,
    used_symbol_refs: UsedSymbolRefsView<'_>,
  ) -> Sealed<FinalEsmInitMetadata> {
    let keep_names = self.options.keep_names;
    let strict = self.options.is_strict_execution_order_enabled();
    let metas = &self.link_output.metas;
    let modules = &self.link_output.module_table.modules;
    let stmt_infos_vec = &self.link_output.stmt_infos;
    let module_to_chunk = &chunk_graph.module_to_chunk;
    let results = metas
      .par_iter_enumerated()
      .filter_map(|(module_idx, meta)| {
        if !meta.is_included || meta.is_synthetic_deferred_only() {
          return None;
        }
        let init_target = order_state.esm_init_target(module_idx, meta)?;
        let initializes_namespace = !strict
          && meta.namespace_included
          && matches!(init_target.origin, EsmInitOrigin::ExecutionOrder);
        // In dev mode every wrapper's closure holds the module's HMR header.
        let is_noop = !initializes_namespace
          && !self.options.is_dev_mode_enabled()
          && init_is_noop(meta, ast_table[module_idx].as_deref(), keep_names);
        let targets_by_stmt = modules[module_idx]
          .as_normal()
          .zip(module_to_chunk[module_idx])
          .filter(|_| !strict || chunk_graph.module_is_in_live_chunk(module_idx))
          .map(|(module, chunk_idx)| {
            transitive_esm_init_targets(
              module,
              meta,
              &stmt_infos_vec[module_idx],
              &EsmInitTargetContext {
                modules,
                metas,
                placement: Some((chunk_graph, chunk_idx)),
                order_wrap: matches!(init_target.origin, EsmInitOrigin::ExecutionOrder),
                execution_dependencies: &meta.execution_dependencies,
                order_state,
                stmt_infos_vec,
                symbol_db: &self.link_output.symbol_db,
                constant_value_map: &self.link_output.global_constant_symbol_map,
                inline_const_mode: self.options.optimization.inline_const.map(|config| config.mode),
                used_symbol_refs,
              },
            )
          })
          .unwrap_or_default();
        (is_noop || initializes_namespace || !targets_by_stmt.is_empty()).then_some((
          module_idx,
          ModuleEsmInitMetadata {
            init_is_noop: is_noop,
            initializes_namespace,
            transitive_init_targets: targets_by_stmt,
          },
        ))
      })
      .collect::<Vec<_>>();

    Sealed::new(FinalEsmInitMetadata { modules: results.into_iter().collect() })
  }

  pub(super) fn pre_chunk_transitive_esm_init_targets(
    &self,
    module: &NormalModule,
    order_state: &OrderWrapState,
    used_symbol_refs: UsedSymbolRefsView<'_>,
  ) -> Vec<WrappedEsmInitTarget> {
    // Interop's excluded-statement targets are confined to the importer's own chunk.
    // Only order wrapping can introduce a cross-chunk loading obligation here.
    if !order_state.has_order_wrapper(module.idx) {
      return Vec::new();
    }
    let meta = &self.link_output.metas[module.idx];
    transitive_esm_init_targets(
      module,
      meta,
      &self.link_output.stmt_infos[module.idx],
      &EsmInitTargetContext {
        modules: &self.link_output.module_table.modules,
        metas: &self.link_output.metas,
        placement: None,
        order_wrap: true,
        execution_dependencies: &meta.execution_dependencies,
        order_state,
        stmt_infos_vec: &self.link_output.stmt_infos,
        symbol_db: &self.link_output.symbol_db,
        constant_value_map: &self.link_output.global_constant_symbol_map,
        inline_const_mode: self.options.optimization.inline_const.map(|config| config.mode),
        used_symbol_refs,
      },
    )
    .into_values()
    .flatten()
    .collect()
  }
}

struct EsmInitTargetContext<'a> {
  modules: &'a IndexModules,
  metas: &'a LinkingMetadataVec,
  placement: Option<(&'a ChunkGraph, ChunkIdx)>,
  order_wrap: bool,
  execution_dependencies: &'a rolldown_utils::indexmap::FxIndexSet<ModuleIdx>,
  order_state: &'a OrderWrapState,
  stmt_infos_vec: &'a IndexStmtInfos,
  symbol_db: &'a SymbolRefDb,
  constant_value_map: &'a FxHashMap<SymbolRef, ConstExportMeta>,
  inline_const_mode: Option<InlineConstMode>,
  used_symbol_refs: UsedSymbolRefsView<'a>,
}

impl EsmInitTargetContext<'_> {
  fn module_is_live(&self, module_idx: ModuleIdx) -> bool {
    self.placement.map_or(self.metas[module_idx].is_included, |(graph, _)| {
      graph.module_is_in_live_chunk(module_idx)
    })
  }

  fn forwarding_module_owns_initialization(&self, module_idx: ModuleIdx) -> bool {
    self
      .placement
      .is_some_and(|(graph, chunk_idx)| graph.module_to_chunk[module_idx] == Some(chunk_idx))
  }

  fn target_is_live(&self, target: WrappedEsmInitTarget) -> bool {
    match target {
      WrappedEsmInitTarget::Module(module_idx) => {
        let meta = &self.metas[module_idx];
        if let Some((graph, _)) = self.placement {
          self.order_state.esm_init_included_in_live_chunk(meta, module_idx, graph)
        } else {
          meta.is_included
            && self.order_state.esm_init_target(module_idx, meta).is_some_and(|target| {
              matches!(target.origin, EsmInitOrigin::ExecutionOrder)
                || meta
                  .wrapper_stmt_info
                  .is_some_and(|stmt_idx| meta.stmt_info_included.has_bit(stmt_idx))
            })
        }
      }
      WrappedEsmInitTarget::CjsCarrier(key) => {
        if let Some((graph, _)) = self.placement {
          self.order_state.order_cjs_carrier_included_in_live_chunk(key, graph)
        } else {
          self
            .order_state
            .order_cjs_carrier(key)
            .is_some_and(|carrier| self.metas[carrier.importee].is_included)
        }
      }
      WrappedEsmInitTarget::SharedDeferredEagerInit(module_idx) => {
        let meta = &self.metas[module_idx];
        meta.shared_deferred_eager_init.is_some()
          && self
            .placement
            .map_or(meta.is_included, |(graph, _)| graph.module_is_in_live_chunk(module_idx))
      }
    }
  }
}

/// Whether calling the module's `init_*()` is a no-op because nothing lands inside its `__esm`
/// closure.
fn init_is_noop(meta: &LinkingMetadata, ast: Option<&EcmaAst>, keep_names: bool) -> bool {
  // Shimmed missing exports emit `<name> = void 0;` assignments *into* the closure
  // (generated after this pass, so they aren't visible in the AST below). Their presence
  // makes the init non-empty.
  if !meta.shimmed_missing_exports.is_empty() {
    return false;
  }
  // Require *every* top-level statement to be a hoisted function declaration. Such a
  // module has nothing to put inside its `__esm` closure: function declarations are lifted
  // out, and the absence of imports / re-exports / side-effecting statements means there is
  // no init-call glue or eager code to run — under plain tree-shaking *or*
  // `strictExecutionOrder` (which can force init calls from re-export statements even when
  // their binding is unused). We deliberately check non-included statements too: a
  // statement that is *not* a function declaration is treated as making the init non-empty,
  // which only ever keeps a redundant (harmless) init call — never drops a needed one.
  // Source-less export clauses add no code. With keep_names, even a hoisted function
  // can add a name-restoration call to the wrapper.
  ast.is_some_and(|ast| ast.contains_only_named_exports_and_functions(!keep_names))
}

/// For each non-included static import/re-export statement of `module`, the wrapped-ESM modules
/// whose `init_*()` calls the finalizer must emit in the statement's place.
fn transitive_esm_init_targets(
  module: &NormalModule,
  meta: &LinkingMetadata,
  stmt_infos: &StmtInfos,
  ctx: &EsmInitTargetContext<'_>,
) -> FxHashMap<StmtInfoIdx, Vec<WrappedEsmInitTarget>> {
  let mut targets_by_stmt = FxHashMap::<StmtInfoIdx, Vec<WrappedEsmInitTarget>>::default();
  // Consumer-local routes own no init calls, including interop-wrapped routes. Other transparent
  // wrappers bypass metadata only when order lowering owns their initialization.
  // See internal-docs/code-splitting/design.md#tree-shaking-parity-across-strict-modes.
  if (ctx.order_wrap && ctx.order_state.reexport_init_is_transparent(module.idx))
    || ctx.order_state.is_consumer_local_reexport_route(module.idx)
  {
    return targets_by_stmt;
  }
  // Shared across all excluded re-export statements of this importer, so a barrel subtree is
  // traversed at most once and each target is attributed to the first statement that reaches
  // it (matching the finalizer's per-module emission dedup).
  let mut visited = FxHashSet::default();
  let mut legacy_walk = LegacyInitWalkVisited::default();
  for (stmt_idx, stmt_info) in stmt_infos.iter_enumerated_without_namespace_stmt() {
    let stmt_is_included = meta.stmt_info_included.has_bit(stmt_idx);
    if stmt_is_included && !ctx.order_wrap {
      continue;
    }
    for &rec_idx in &stmt_info.import_records {
      let rec = &module.import_records[rec_idx];
      if rec.kind != ImportKind::Import || rec.is_defer_phase() {
        continue;
      }
      if ctx.order_state.is_consumer_local_reexport_record(module.idx, rec_idx) {
        continue;
      }
      let is_reexport =
        rec.meta.intersects(ImportRecordMeta::IsExportStar | ImportRecordMeta::IsReExportOnly);
      let Some(root) = rec.resolved_module else { continue };
      let overlay = ctx.order_state.import_overlay(OrderImportKey {
        importer: module.idx,
        statement: stmt_idx,
        record: rec_idx,
      });
      // A simulated dynamic-entry facade materializes a namespace object, but it is not an opaque
      // observation of every export. The namespace statement is narrowed to the exports retained
      // by link-time consumers, so re-export init routing must keep using their recorded paths.
      // Only a real link-stage namespace use or semantic order-lowering glue may expand all
      // non-ambiguous exports here.
      let namespace_is_semantically_observed = meta.module_namespace_included_reason.intersects(
        ModuleNamespaceIncludedReason::Unknown
          | ModuleNamespaceIncludedReason::ReExportDynamicExports,
      ) || ctx
        .order_state
        .requires_semantic_namespace(module.namespace_object_ref, |importer_idx| {
          ctx.module_is_live(importer_idx)
        });
      let namespace_is_included = if ctx.placement.is_some() {
        meta.namespace_included
      } else {
        super::code_splitting::module_namespace_is_referenced(
          module,
          meta,
          ctx.order_state,
          |importer_idx| ctx.module_is_live(importer_idx),
        )
      };
      let namespace_is_observed = namespace_is_included && namespace_is_semantically_observed;
      let namespace_reexport_is_retained = rec.meta.contains(ImportRecordMeta::IsExportStar)
        && namespace_is_observed
        && (ctx.metas[root].has_dynamic_exports
          || meta.star_export_record_by_name.iter().any(|(name, owner)| {
            *owner == rec_idx && meta.sorted_and_non_ambiguous_resolved_exports.contains_key(name)
          }));
      let interop_namespace_demand = if ctx.order_state.is_unused_require_only_namespace(module.idx)
      {
        InteropNamespaceDemand { observed: false, retained_star: false }
      } else {
        InteropNamespaceDemand {
          observed: namespace_is_observed,
          retained_star: namespace_reexport_is_retained,
        }
      };
      if ctx.order_wrap {
        if !order_wrap_record_forwards(
          ctx.order_state,
          ctx.execution_dependencies,
          module.idx,
          rec_idx,
          root,
          is_reexport,
          ReexportRetentionEvidence {
            statement: stmt_is_included,
            overlay: overlay.is_some(),
            namespace: namespace_reexport_is_retained,
          },
        ) {
          // A non-forwarding excluded plain import can still carry importer-local binding demand:
          // a statically folded member read, or a binding this module re-exports that downstream
          // consumers reach through its export surface. Those consumers delegate wholesale to this
          // module's `init_*`, so the wrapper must initialize the leaves that demand selects
          // (issue #10690). Included plain imports emit at their own statement position instead.
          if !stmt_is_included && !is_reexport {
            let record_targets = retained_import_record_init_targets(module, meta, ctx, rec_idx);
            if !record_targets.is_empty() {
              targets_by_stmt.entry(stmt_idx).or_default().extend(record_targets);
            }
          }
          continue;
        }
        if stmt_is_included
          && overlay.is_none_or(|overlay| overlay.retained_reexport_path.is_empty())
        {
          continue;
        }
      } else if ctx.order_state.is_consumer_local_reexport_route(root) {
        let record_targets = interop_consumer_local_init_targets(
          module,
          meta,
          ctx,
          rec_idx,
          root,
          interop_namespace_demand,
        );
        if !record_targets.is_empty() {
          targets_by_stmt.entry(stmt_idx).or_default().extend(record_targets);
        }
        continue;
      } else if !is_reexport {
        continue;
      }
      let mut targets = vec![];
      if namespace_reexport_is_retained && ctx.order_wrap {
        targets.extend(retained_import_record_init_targets(module, meta, ctx, rec_idx));
      } else if ctx.order_wrap {
        let retained_reexport_path = overlay
          .filter(|overlay| !overlay.retained_reexport_path.is_empty())
          .map(|overlay| overlay.retained_reexport_path.as_slice());
        let mut retained_path_visited = FxHashSet::default();
        collect_order_wrap_esm_init_targets(
          ctx.modules,
          ctx.metas,
          ctx.order_state,
          root,
          retained_reexport_path,
          if retained_reexport_path.is_some() { &mut retained_path_visited } else { &mut visited },
          &mut targets,
          &|target| ctx.target_is_live(target),
          &|module_idx| ctx.forwarding_module_owns_initialization(module_idx),
        );
      } else {
        let hit_consumer_local_route =
          collect_legacy_esm_init_targets(ctx, root, &mut legacy_walk, &mut targets);
        if hit_consumer_local_route {
          for target in interop_consumer_local_init_targets(
            module,
            meta,
            ctx,
            rec_idx,
            root,
            interop_namespace_demand,
          ) {
            if !targets.contains(&target) {
              targets.push(target);
            }
          }
        }
      }
      if !targets.is_empty() {
        targets_by_stmt.entry(stmt_idx).or_default().extend(targets);
      }
    }
  }
  targets_by_stmt
}

#[derive(Clone, Copy)]
struct InteropNamespaceDemand {
  observed: bool,
  retained_star: bool,
}

/// Resolve consumer-local init targets for an excluded static import or re-export of a monolithic
/// interop-wrapped (`WrapKind::Esm`) module. Only demand actually consumed through `module`'s
/// local statements, observed namespace, or recorded downstream export paths may initialize a
/// consumer-local route; an unused re-export must not eagerly run a lazy CJS carrier kept live by
/// an unrelated consumer.
fn interop_consumer_local_init_targets(
  module: &NormalModule,
  meta: &LinkingMetadata,
  ctx: &EsmInitTargetContext<'_>,
  rec_idx: ImportRecordIdx,
  root: ModuleIdx,
  namespace: InteropNamespaceDemand,
) -> Vec<WrappedEsmInitTarget> {
  let rec = &module.import_records[rec_idx];
  if rec.meta.contains(ImportRecordMeta::IsExportStar) {
    if namespace.retained_star {
      return retained_import_record_init_targets(module, meta, ctx, rec_idx);
    }
    if let Some(path) = ctx.order_state.consumed_reexport_path(module.idx, rec_idx) {
      return collect_consumer_local_path_init_targets(ctx, root, path);
    }
    return Vec::new();
  }

  if namespace.observed
    && module.named_imports.iter().any(|(imported_as_ref, import)| {
      import.record_idx == rec_idx && importer_reexports_binding(module, *imported_as_ref)
    })
  {
    return retained_import_record_init_targets(module, meta, ctx, rec_idx);
  }

  let is_reexport = rec.meta.contains(ImportRecordMeta::IsReExportOnly);
  if !is_reexport && import_record_has_local_binding_consumer(module, meta, ctx, rec_idx) {
    return retained_import_record_init_targets(module, meta, ctx, rec_idx);
  }

  let Some(path) = ctx.order_state.consumed_reexport_path(module.idx, rec_idx) else {
    return Vec::new();
  };
  collect_consumer_local_path_init_targets(ctx, root, path)
}

fn import_record_has_local_binding_consumer(
  module: &NormalModule,
  meta: &LinkingMetadata,
  ctx: &EsmInitTargetContext<'_>,
  rec_idx: ImportRecordIdx,
) -> bool {
  let skip_namespace_stmt = ctx.order_state.is_unused_require_only_namespace(module.idx);
  module.named_imports.iter().filter(|(_, import)| import.record_idx == rec_idx).any(
    |(local_ref, _)| {
      (!skip_namespace_stmt && ctx.used_symbol_refs.contains(local_ref))
        || ctx.stmt_infos_vec[module.idx].iter_enumerated().any(|(stmt_idx, stmt_info)| {
          !(skip_namespace_stmt && stmt_idx == StmtInfos::NAMESPACE_STMT_IDX)
            && meta.stmt_info_included.has_bit(stmt_idx)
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

fn collect_consumer_local_path_init_targets(
  ctx: &EsmInitTargetContext<'_>,
  root: ModuleIdx,
  path: &ConsumedReexportPath,
) -> Vec<WrappedEsmInitTarget> {
  let mut visited = FxHashSet::default();
  let mut targets = Vec::new();
  collect_order_wrap_esm_init_targets(
    ctx.modules,
    ctx.metas,
    ctx.order_state,
    root,
    Some(&path.records),
    &mut visited,
    &mut targets,
    &|target| ctx.target_is_live(target),
    &|module_idx| ctx.forwarding_module_owns_initialization(module_idx),
  );
  // `collect_star_reexport_path` stops at `export * as ns` / `import * as ns` and records that
  // path's terminal namespace target. Expand only those recorded consumer-local targets, so a
  // sibling namespace binding on the same import record consumed by an unrelated entry cannot
  // leak into this importer's initializer.
  for &ns_target_idx in &path.namespace_targets {
    if !ctx.order_state.is_consumer_local_reexport_route(ns_target_idx)
      && !ctx.order_state.has_consumer_local_reexport_records(ns_target_idx)
    {
      continue;
    }
    let Some(ns_target) = ctx.modules[ns_target_idx].as_normal() else {
      continue;
    };
    let ns_ctx = WrappedEsmInitTargetContext {
      importer: ns_target,
      importer_meta: &ctx.metas[ns_target_idx],
      modules: ctx.modules,
      metas: ctx.metas,
      stmt_infos: ctx.stmt_infos_vec,
      symbol_db: ctx.symbol_db,
      constant_value_map: ctx.constant_value_map,
      inline_const_mode: ctx.inline_const_mode,
      order_wrap_state: ctx.order_state,
      strict_execution_order: true,
    };
    for target in collect_wrapped_esm_init_targets_for_module_namespace(&ns_ctx, |_| true) {
      if ctx.target_is_live(target) && !targets.contains(&target) {
        targets.push(target);
      }
    }
  }
  targets
}

/// Resolve retained namespace and binding consumers through the included-record router. A mixed
/// module's local initializer does not initialize its consumer-local re-exports.
/// See internal-docs/code-splitting/design.md#tree-shaking-parity-across-strict-modes.
fn retained_import_record_init_targets(
  module: &NormalModule,
  meta: &LinkingMetadata,
  ctx: &EsmInitTargetContext<'_>,
  rec_idx: ImportRecordIdx,
) -> Vec<WrappedEsmInitTarget> {
  let router_ctx = WrappedEsmInitTargetContext {
    importer: module,
    importer_meta: meta,
    modules: ctx.modules,
    metas: ctx.metas,
    stmt_infos: ctx.stmt_infos_vec,
    symbol_db: ctx.symbol_db,
    constant_value_map: ctx.constant_value_map,
    inline_const_mode: ctx.inline_const_mode,
    order_wrap_state: ctx.order_state,
    strict_execution_order: true,
  };
  let record_reexports_binding = module.named_imports.iter().any(|(imported_as_ref, import)| {
    import.record_idx == rec_idx && importer_reexports_binding(module, *imported_as_ref)
  });
  if !module.import_records[rec_idx].meta.contains(ImportRecordMeta::IsExportStar)
    && !record_reexports_binding
    && !import_record_has_live_binding_consumer(&router_ctx, rec_idx, |symbol_ref| {
      ctx.used_symbol_refs.contains(&symbol_ref)
    })
  {
    return Vec::new();
  }
  collect_wrapped_esm_init_targets_for_import_record(
    &router_ctx,
    rec_idx,
    |symbol_ref| ctx.used_symbol_refs.contains(&symbol_ref),
    |_| true,
    |forwarding_module_idx| ctx.forwarding_module_owns_initialization(forwarding_module_idx),
  )
  .into_iter()
  .filter(|target| ctx.target_is_live(*target))
  .collect()
}

/// Whether an order-wrapped importer's `init_*` must forward through this static-import record.
///
/// It forwards on either of two conditions:
/// - **execution dependency** — the record's target is a live execution dependency of the importer
///   (a side-effecting module the importer evaluates); or
/// - **owns a retained re-export hop** — [`reexport_record_owns_hop`], the shared ownership
///   predicate, plus proof that tree-shaking retained the statement, lowering recorded an import
///   overlay for a consumed path, or the record contributes a non-ambiguous export to the included
///   namespace (or forwards dynamic exports whose names are not statically enumerable). Merely
///   wrapping a barrel must not resurrect an excluded pure re-export: wrap-all and on-demand may
///   select different wrapper sets, but they must preserve the same tree-shaking result.
///
/// The namespace exception is deliberately per-record: `export *` does not forward `default`, a
/// local export can shadow a star export, and conflicting star exports are absent from the
/// non-ambiguous namespace. Treating every star from a namespace-included module as retained would
/// resurrect those dead re-exports.
#[derive(Clone, Copy)]
struct ReexportRetentionEvidence {
  statement: bool,
  overlay: bool,
  namespace: bool,
}

impl ReexportRetentionEvidence {
  fn any(self) -> bool {
    self.statement || self.overlay || self.namespace
  }
}

fn order_wrap_record_forwards(
  order_state: &OrderWrapState,
  execution_dependencies: &rolldown_utils::indexmap::FxIndexSet<ModuleIdx>,
  importer_idx: ModuleIdx,
  rec_idx: ImportRecordIdx,
  root: ModuleIdx,
  is_reexport: bool,
  retention: ReexportRetentionEvidence,
) -> bool {
  execution_dependencies.contains(&root)
    || (retention.any()
      && reexport_record_owns_hop(order_state, importer_idx, rec_idx, is_reexport))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum LegacyInitWalkState {
  /// Walking through removed modules without yet encountering a removed tracked module or an
  /// included cross-chunk wrapper.
  Direct,
  /// Walked through at least one removed tracked module (before any included wrapper), so
  /// surviving ESM wrappers are emitted even across chunks.
  ViaRemovedTracked,
  /// Crossed an included wrapper in another chunk without `ViaRemovedTracked`; continue the
  /// legacy same-chunk walk only and never upgrade to `ViaRemovedTracked`.
  SameChunkOnly,
}

#[derive(Default)]
struct LegacyInitWalkVisited {
  visited: FxHashSet<(ModuleIdx, LegacyInitWalkState)>,
  emitted: FxHashSet<ModuleIdx>,
}

fn collect_legacy_esm_init_targets(
  ctx: &EsmInitTargetContext<'_>,
  root: ModuleIdx,
  walk: &mut LegacyInitWalkVisited,
  targets: &mut Vec<WrappedEsmInitTarget>,
) -> bool {
  let (chunk_graph, chunk_idx) =
    ctx.placement.expect("interop excluded-statement routing requires chunk placement");
  let module_to_chunk = &chunk_graph.module_to_chunk;
  let mut hit_consumer_local_route = false;
  let mut stack = vec![(root, LegacyInitWalkState::Direct)];
  while let Some((module_idx, state)) = stack.pop() {
    let Module::Normal(importee) = &ctx.modules[module_idx] else { continue };
    let importee_linking_info = &ctx.metas[importee.idx];
    if !matches!(importee_linking_info.wrap_kind(), WrapKind::Esm) {
      continue;
    }
    if ctx.order_state.is_consumer_local_reexport_route(importee.idx) {
      hit_consumer_local_route = true;
      continue;
    }

    let has_included_wrapper = importee_linking_info.has_included_wrapper();
    // Normalize `Direct` to `ViaRemovedTracked` before recording the visit to a removed tracked
    // module so a cyclic back edge (`c -> b -> c`) matches the initial visit instead of
    // re-entering `c` and emitting its later leaves out of order.
    let effective_state = if !has_included_wrapper
      && state == LegacyInitWalkState::Direct
      && importee_linking_info.import_defer_tracked_deps.is_some()
    {
      LegacyInitWalkState::ViaRemovedTracked
    } else {
      state
    };

    if !walk.visited.insert((importee.idx, effective_state)) || walk.emitted.contains(&importee.idx)
    {
      continue;
    }

    // A removed barrel can own a shared readiness lookup (`deps_*`) and/or a shared eager
    // initializer (`eager_*`). Eager imports stop at `eager_*` when present (outside
    // `SameChunkOnly`), and otherwise forward through the removed barrel to its surviving
    // initializers — preserving cross-chunk eager initialization once a removed tracked module is
    // crossed.
    if has_included_wrapper
      && (module_to_chunk[importee.idx] == Some(chunk_idx)
        || effective_state == LegacyInitWalkState::ViaRemovedTracked)
    {
      walk.emitted.insert(importee.idx);
      targets.push(WrappedEsmInitTarget::Module(importee.idx));
    } else if !has_included_wrapper
      && effective_state != LegacyInitWalkState::SameChunkOnly
      && importee_linking_info.shared_deferred_eager_init.is_some()
    {
      walk.emitted.insert(importee.idx);
      targets.push(WrappedEsmInitTarget::SharedDeferredEagerInit(importee.idx));
    } else {
      let next_state =
        if has_included_wrapper { LegacyInitWalkState::SameChunkOnly } else { effective_state };
      for rec in importee.import_records.iter().rev() {
        if rec.is_defer_phase()
          || (next_state == LegacyInitWalkState::ViaRemovedTracked
            && rec.kind != ImportKind::Import)
        {
          continue;
        }
        if let Some(sub_importee_idx) = rec.resolved_module {
          stack.push((sub_importee_idx, next_state));
        }
      }
    }
  }
  hit_consumer_local_route
}
