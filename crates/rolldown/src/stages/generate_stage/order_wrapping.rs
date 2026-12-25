use std::cell::LazyCell;

use crate::{
  chunk_graph::ChunkGraph,
  esm_init_obligations::{
    WrappedEsmInitTarget, WrappedEsmInitTargetContext,
    collect_wrapped_esm_init_targets_for_module_namespace, importer_reexports_binding,
  },
  type_alias::{IndexEcmaAst, IndexStmtInfos},
  types::{
    linking_metadata::{DeferredAccess, LinkingMetadata, LinkingMetadataVec},
    member_read_star_reexport_path::{MemberReadStarReexportPath, StarReexportPath},
  },
  utils::external_import_interop::import_record_needs_interop,
};
use itertools::Itertools;
use oxc::semantic::NodeId;
use oxc_index::{IndexVec, index_vec};
use rolldown_common::{
  Chunk, ChunkIdx, ChunkKind, ChunkMeta, EcmaViewMeta, EntryPointKind, ImportKind, ImportRecordIdx,
  ImportRecordMeta, IndexModules, ModuleIdx, ModuleNamespaceIncludedReason, OutputFormat,
  PostChunkOptimizationOperation, RuntimeHelper, StmtInfoIdx, StmtInfoMeta, StmtInfos,
  SymbolOrMemberExprRef, SymbolRef, SymbolRefDb, UsedSymbolRefsBuilder, WrapKind,
};
use rolldown_ecmascript::EcmaAst;
use rolldown_utils::concat_string;
use rustc_hash::{FxHashMap, FxHashSet};

use super::{
  GenerateStage,
  chunk_ext::{ChunkCreationReason, ChunkDebugExt},
  chunk_optimizer::RuntimeMergeCascade,
  dynamic_entry_namespace::is_pure_dynamic_entry_chunk,
  order_analysis::{OrderAnalysis, OrderWrapPlan},
  order_wrap_state::{
    ConsumedReexportPath, OrderCjsCarrierKey, OrderCjsCarrierSpec, OrderImportKey,
    OrderImportOverlay, OrderWrapState, SimulatedFacadeNamespaceExport,
  },
};

/// The one export name that makes a module namespace a thenable to the promise resolution
/// procedure, and so unsafe to hand to a `import('./host.js').then(...)` rewrite.
const THEN: &str = "then";

#[derive(Clone, Copy)]
struct LiveDynamicImporter {
  module_idx: ModuleIdx,
  /// The chunk hosting the importer, i.e. where the rewritten call site would carry the trigger.
  /// `None` means the importer has no chunk of its own, so it cannot carry one.
  trigger_chunk: Option<ChunkIdx>,
}

type DynamicImportSite = (ModuleIdx, StmtInfoIdx, NodeId, ImportRecordIdx);

pub(super) struct OrderLoweringInput<'a> {
  pub(super) plan: &'a OrderWrapPlan,
  pub(super) modules: &'a IndexModules,
  pub(super) linking: &'a LinkingMetadataVec,
  pub(super) statements: &'a IndexStmtInfos,
  pub(super) asts: &'a IndexEcmaAst,
  pub(super) keep_names: bool,
  pub(super) export_chains: &'a FxHashMap<SymbolRef, Vec<SymbolRef>>,
  pub(super) star_reexport_records_by_imported_symbol:
    &'a FxHashMap<SymbolRef, Vec<StarReexportPath>>,
  pub(super) member_read_star_reexport_paths: &'a [MemberReadStarReexportPath],
  pub(super) kept_inlined_constant_reads: &'a FxHashSet<SymbolRef>,
  pub(super) used_symbol_refs_builder: &'a UsedSymbolRefsBuilder,
  pub(super) cyclic_modules: &'a FxHashSet<ModuleIdx>,
  pub(super) tree_shaking: bool,
  pub(super) code_splitting_disabled: bool,
  pub(super) runtime_idx: ModuleIdx,
}

#[derive(Default)]
pub(super) struct ConsumerLocalReexportPlan {
  modules: Vec<ModuleIdx>,
  carriers: Vec<OrderCjsCarrierPlan>,
  records: Vec<(ModuleIdx, ImportRecordIdx)>,
}

impl ConsumerLocalReexportPlan {
  fn is_empty(&self) -> bool {
    // Carriers are only collected alongside their accepted owner module, so an empty module
    // list implies an empty carrier list.
    self.modules.is_empty() && self.records.is_empty()
  }
}

struct OrderCjsCarrierPlan {
  key: OrderCjsCarrierKey,
  importee: ModuleIdx,
  namespace_ref: SymbolRef,
  importee_wrapper_ref: SymbolRef,
  mapped_symbols: Vec<SymbolRef>,
  needs_to_esm: bool,
  is_node_mode: bool,
  eager: bool,
}

/// Whether an execution-order wrapper is only a routing waypoint for re-export initialization.
///
/// Unlike `init_is_noop`, this deliberately ignores import/re-export lowering glue: that glue is
/// consumer-dependent and retained leaf initialization must be routed from the consuming record,
/// not installed into a shared pure barrel wrapper. Local executable statements, generated missing
/// export assignments, `keepNames` calls, and unconditional execution dependencies make the
/// wrapper non-transparent.
pub(super) fn order_wrapper_is_reexport_transparent(
  meta: &LinkingMetadata,
  ast: Option<&EcmaAst>,
  keep_names: bool,
) -> bool {
  meta.shimmed_missing_exports.is_empty()
    && meta.execution_dependencies.is_empty()
    && ast.is_some_and(|ast| ast.has_only_imports_export_clauses_or_functions(!keep_names))
}

pub(super) fn synchronous_cycle_modules(modules: &IndexModules) -> FxHashSet<ModuleIdx> {
  crate::utils::synchronous_cycle_modules(modules, |_, _| true)
}

/// Eligibility here must stay independent of the order-wrap plan: pre-chunk placement, the
/// on-demand projector probes, and real lowering each compute this plan on their own state and
/// have to reach the same routing decision, or placement splits a barrel's leaves per consumer
/// while emission keeps the monolithic interop body those chunks then `require()` in a cycle.
pub(super) fn consumer_local_reexport_plan(
  input: &OrderLoweringInput<'_>,
  state: &OrderWrapState,
) -> ConsumerLocalReexportPlan {
  if !input.tree_shaking {
    return ConsumerLocalReexportPlan::default();
  }
  let mut modules = Vec::new();
  let mut accepted_modules = FxHashSet::default();
  let mut cjs_routes = FxHashSet::default();
  let mut carriers = Vec::new();
  let independent_modules = independently_initialized_esm_modules(input);
  let deferred_init_required = deferred_initializer_required_modules(input);
  // `require()` consumes an ESM module as an opaque namespace. The importer-local resolver does
  // not yet lower require call sites into a complete namespace-target sequence, so keep those
  // barrels on the existing monolithic wrapper path. This is intentionally module-wide and
  // conservative: a dead or deferred require may reject an otherwise safe candidate, but it can
  // never expose an uninitialized carrier namespace at runtime. With code splitting disabled, an
  // `import()` is inlined as `(init_x(), x_exports)` and consumes the namespace the same way.
  let required_modules = input
    .modules
    .iter()
    .filter_map(|module| module.as_normal())
    .flat_map(|module| &module.import_records)
    .filter(|rec| {
      rec.kind == ImportKind::Require
        || (input.code_splitting_disabled && rec.kind == ImportKind::DynamicImport)
    })
    .filter_map(|rec| rec.resolved_module)
    .collect::<FxHashSet<_>>();
  let ordered_modules = input
    .modules
    .iter_enumerated()
    .filter_map(|(module_idx, module)| module.as_normal().is_some().then_some(module_idx))
    .sorted_unstable_by_key(|idx| input.modules[*idx].exec_order())
    .collect_vec();

  // Acceptance is a small monotone fixpoint. Module execution order is not guaranteed to put an
  // inner barrel before every outer forwarder, while an outer module may only ignore an importee's
  // transitive side-effect bit after that importee has itself become a consumer-local waypoint.
  // Each round accepts at least one new module or stops, so this is bounded by the plan size.
  loop {
    let accepted_before = accepted_modules.len();
    for &module_idx in &ordered_modules {
      if accepted_modules.contains(&module_idx) {
        continue;
      }
      if input.cyclic_modules.contains(&module_idx) || required_modules.contains(&module_idx) {
        continue;
      }
      let meta = &input.linking[module_idx];
      // Modules whose own `init_*` wrapper is directly referenced by deferred evaluation
      // (retained deferred member accesses, retained deferred namespace objects, dynamic
      // `import.defer()` / lazy dynamic defer hosts, or live readiness / evaluation-state
      // dependencies) must stay on the monolithic wrapper path so their `wrapper_ref` stays
      // exported and initializes its dependencies.
      if meta.has_dynamic_exports
        || meta.is_tla_or_contains_tla_dependency
        || deferred_init_required.contains(&module_idx)
        || !meta.shimmed_missing_exports.is_empty()
      {
        continue;
      }
      let Some(ast) = input.asts[module_idx].as_ref() else {
        continue;
      };
      let reexports = ast.direct_reexport_flags();
      if reexports.len() == 0
        || !reexports.zip(input.statements[module_idx].source_ranges()).all(
          |(is_reexport, mut range)| {
            is_reexport || !range.any(|idx| meta.stmt_info_included.has_bit(StmtInfoIdx::new(idx)))
          },
        )
      {
        continue;
      }
      let Some(module) = input.modules[module_idx].as_normal() else {
        continue;
      };

      let mut module_carriers = Vec::new();
      let mut forwards_consumer_local_route = false;
      let mut forwards_cjs_route = false;
      let mut cjs_route_supported = true;
      let mut supported = true;
      for (stmt_idx, stmt_info) in input.statements[module_idx].iter_enumerated() {
        let stmt_is_included = meta.stmt_info_included.has_bit(stmt_idx);
        for &rec_idx in &stmt_info.import_records {
          let rec = &module.import_records[rec_idx];
          if rec.kind != ImportKind::Import {
            supported = false;
            break;
          }
          let Some(importee_idx) = rec.resolved_module else {
            supported = false;
            break;
          };
          let Some(importee) = input.modules[importee_idx].as_normal() else {
            supported = false;
            break;
          };
          match input.linking[importee_idx].wrap_kind() {
            WrapKind::Cjs => {
              // An excluded pure CJS re-export has no output-side binding demand and needs no
              // carrier. If it later becomes retained, tree shaking marks this statement included
              // before generate-stage routing is built.
              if !stmt_is_included {
                continue;
              }
              if rec.meta.contains(ImportRecordMeta::IsExportStar) {
                supported = false;
                break;
              }
              let Some(importee_wrapper_ref) = input.linking[importee_idx].wrapper_ref else {
                supported = false;
                break;
              };
              let mut mapped_symbols = vec![rec.namespace_ref];
              for (imported_as_ref, named_import) in
                module.named_imports.iter().filter(|(_, import)| import.record_idx == rec_idx)
              {
                if !mapped_symbols.contains(imported_as_ref) {
                  mapped_symbols.push(*imported_as_ref);
                }
                if !mapped_symbols.contains(&named_import.imported_as) {
                  mapped_symbols.push(named_import.imported_as);
                }
              }
              for (name, local_export) in &module.named_exports {
                if module
                  .named_imports
                  .get(&local_export.referenced)
                  .is_some_and(|import| import.record_idx == rec_idx)
                {
                  if !mapped_symbols.contains(&local_export.referenced) {
                    mapped_symbols.push(local_export.referenced);
                  }
                  if let Some(resolved_export) = meta.resolved_exports.get(name)
                    && !mapped_symbols.contains(&resolved_export.symbol_ref)
                  {
                    mapped_symbols.push(resolved_export.symbol_ref);
                  }
                }
              }
              module_carriers.push(OrderCjsCarrierPlan {
                key: OrderCjsCarrierKey { importer: module_idx, record: rec_idx },
                importee: importee_idx,
                namespace_ref: rec.namespace_ref,
                importee_wrapper_ref,
                mapped_symbols,
                needs_to_esm: import_record_needs_interop(module, rec_idx),
                is_node_mode: module.should_consider_node_esm_spec_for_static_import(),
                // A side-effectful CJS importee is eager for every barrel consumer only when the
                // barrel itself retains this re-export record unconditionally. In particular, a
                // user-declared `moduleSideEffects: false` barrel may retain the record globally
                // for a lazy binding consumer without making it an execution dependency of an
                // unrelated eager binding route.
                eager: module.side_effects.has_side_effects()
                  && stmt_info.eval_flags.has_side_effect_for_tree_shaking(),
              });
            }
            WrapKind::None | WrapKind::Esm => {
              let importee_is_consumer_local = accepted_modules.contains(&importee_idx)
                || state.is_consumer_local_reexport_route(importee_idx);
              forwards_consumer_local_route |= importee_is_consumer_local;
              let importee_is_cjs_route = cjs_routes.contains(&importee_idx);
              forwards_cjs_route |= importee_is_cjs_route;
              cjs_route_supported &=
                !importee.side_effects.has_side_effects() || importee_is_cjs_route;
            }
          }
        }
        if !supported {
          break;
        }
      }

      // Forwarding an independent ESM route does not prove the outer barrel's other imports
      // independent. CJS carrier extraction retains its record-based eligibility.
      let is_cjs_route = cjs_route_supported && (!module_carriers.is_empty() || forwards_cjs_route);
      let is_independent_esm_route = independent_modules.contains(&module_idx)
        && (matches!(meta.wrap_kind(), WrapKind::Esm) || forwards_consumer_local_route);
      if supported && (is_cjs_route || is_independent_esm_route) {
        accepted_modules.insert(module_idx);
        if is_cjs_route {
          cjs_routes.insert(module_idx);
        }
        if !state.is_consumer_local_reexport_route(module_idx) {
          modules.push(module_idx);
          carriers.extend(module_carriers);
        }
      }
    }
    if accepted_modules.len() == accepted_before {
      break;
    }
  }

  let records = consumer_local_reexport_records(input, &required_modules, &accepted_modules);
  ConsumerLocalReexportPlan { modules, carriers, records }
}

/// Modules whose own `init_*` wrapper is required by deferred evaluation.
///
/// Computed solely from immutable link-stage information so pre-chunk placement, on-demand
/// projector probes, and final lowering reach the same routing decision.
fn deferred_initializer_required_modules(input: &OrderLoweringInput<'_>) -> FxHashSet<ModuleIdx> {
  if !input.linking.iter().any(|meta| meta.wrapped_by_import_defer) {
    return FxHashSet::default();
  }
  let mut required = FxHashSet::default();
  for (module_idx, meta) in input.linking.iter_enumerated() {
    if !meta.is_included {
      continue;
    }
    if meta.dynamic_defer_target
      || meta.shared_deferred_deps.is_some()
      || meta.shared_deferred_eager_init.is_some()
      || meta
        .deferred_namespace_stmt_info
        .is_some_and(|stmt_idx| meta.stmt_info_included.has_bit(stmt_idx))
    {
      required.insert(module_idx);
    }
    if let Some(eager_init) = &meta.shared_deferred_eager_init {
      required.extend(eager_init.targets.iter().copied());
    }
    if let Some(deps) = &meta.import_defer_tracked_deps
      && (meta.has_included_wrapper() || meta.shared_deferred_deps.is_some())
      && !deps.is_empty()
    {
      required.insert(module_idx);
      required.extend(deps.iter().copied());
    }
    let Some(module) = input.modules[module_idx].as_normal() else {
      continue;
    };
    let has_deferred_accesses = !meta.deferred_access_targets.is_empty();
    for (stmt_idx, stmt_info) in input.statements[module_idx].iter_enumerated() {
      if !meta.stmt_info_included.has_bit(stmt_idx) {
        continue;
      }
      if has_deferred_accesses {
        for reference in &stmt_info.referenced_symbols {
          if let SymbolOrMemberExprRef::MemberExpr(member) = reference
            && let Some(DeferredAccess::Esm(target)) =
              meta.deferred_access_targets.get(&member.node_id)
          {
            required.insert(*target);
          }
        }
      }
      for &rec_idx in &stmt_info.import_records {
        let rec = &module.import_records[rec_idx];
        if rec.kind == ImportKind::DynamicImport
          && !rec.meta.contains(ImportRecordMeta::DeadDynamicImport)
          && let Some(target) = rec.resolved_module
          && input.linking[target].wrapped_by_import_defer
          && matches!(input.linking[target].wrap_kind(), WrapKind::Esm)
        {
          required.insert(target);
        }
      }
    }
  }
  required
}

fn consumer_local_reexport_records(
  input: &OrderLoweringInput<'_>,
  required_modules: &FxHashSet<ModuleIdx>,
  route_modules: &FxHashSet<ModuleIdx>,
) -> Vec<(ModuleIdx, ImportRecordIdx)> {
  if !input.tree_shaking {
    return Vec::new();
  }
  let supported_module = |module_idx: ModuleIdx| {
    let meta = &input.linking[module_idx];
    matches!(meta.wrap_kind(), WrapKind::None)
      && !meta.has_dynamic_exports
      && !meta.is_tla_or_contains_tla_dependency
      && meta.shimmed_missing_exports.is_empty()
      && !input.cyclic_modules.contains(&module_idx)
      && !required_modules.contains(&module_idx)
  };
  let candidates = input
    .modules
    .iter()
    .filter_map(|module| {
      let module = module.as_normal()?;
      let meta = &input.linking[module.idx];
      // A route owns no init calls, so it can't be a mixed module.
      (meta.is_included
        && !route_modules.contains(&module.idx)
        && supported_module(module.idx)
        && !matches!(
          module.side_effects,
          rolldown_common::side_effects::DeterminedSideEffects::NoTreeshake
        )
        && !meta.module_namespace_included_reason.intersects(
          ModuleNamespaceIncludedReason::Unknown
            | ModuleNamespaceIncludedReason::ReExportDynamicExports,
        )
        && input.asts[module.idx].as_ref().is_some_and(|ast| {
          ast.direct_reexport_flags().any(|is_reexport| is_reexport)
            && !ast.has_only_imports_export_clauses_or_functions(!input.keep_names)
        }))
      .then_some(module)
    })
    .collect_vec();
  if candidates.is_empty() {
    return Vec::new();
  }

  // A pure initializer may still snapshot mutable imports. Propagate the scanner's order reasons
  // through static and binding dependencies once, including tree-shaken forwarding waypoints.
  // See internal-docs/code-splitting/design.md#tree-shaking-parity-across-strict-modes.
  let mut reverse_dependencies = super::order_analysis::reverse_static_import_index(input.modules);
  let mut eager_modules = FxHashSet::default();
  let mut pending = Vec::new();
  for (module_idx, module) in input.modules.iter_enumerated() {
    let safe = module.as_normal().is_some_and(|module| {
      !module.side_effects.has_side_effects()
        && supported_module(module_idx)
        && !module.named_imports.iter().any(|(local_ref, import)| {
          matches!(import.imported, rolldown_common::Specifier::Star)
            && importer_reexports_binding(module, *local_ref)
        })
        && (module_idx == input.runtime_idx
          || !module.meta.contains(EcmaViewMeta::ExecutionOrderSensitive))
    });
    if !safe {
      pending.push(module_idx);
    }
    for &dependency in &input.linking[module_idx].execution_dependencies {
      reverse_dependencies[dependency].push(module_idx);
    }
  }
  super::order_analysis::grow_static_import_backward_closure(
    &reverse_dependencies,
    pending.into_iter(),
    &mut eager_modules,
  );

  let mut records = Vec::new();
  for module in candidates {
    let namespace_records = module
      .named_imports
      .values()
      .filter(|import| matches!(import.imported, rolldown_common::Specifier::Star))
      .map(|import| import.record_idx)
      .collect::<FxHashSet<_>>();
    for (rec_idx, rec) in module.import_records.iter_enumerated() {
      if rec.kind == ImportKind::Import
        && rec.meta.intersects(ImportRecordMeta::IsExportStar | ImportRecordMeta::IsReExportOnly)
        && !namespace_records.contains(&rec_idx)
        && let Some(importee_idx) = rec.resolved_module
        && !eager_modules.contains(&importee_idx)
        && !input.linking[module.idx].execution_dependencies.contains(&importee_idx)
      {
        records.push((module.idx, rec_idx));
      }
    }
  }
  records
}

fn independently_initialized_esm_modules(input: &OrderLoweringInput<'_>) -> FxHashSet<ModuleIdx> {
  // Inlined dynamic imports activate a single module wrapper, so their forwarding graph
  // must keep that initialization path when there is no loading boundary to split.
  if input.code_splitting_disabled
    || !input.linking.iter().any(|meta| matches!(meta.wrap_kind(), WrapKind::Esm))
  {
    return FxHashSet::default();
  }
  let mut independent = FxHashSet::default();
  let mut rejected = Vec::new();
  let reverse_imports = super::order_analysis::reverse_static_import_index(input.modules);
  for (module_idx, module) in input.modules.iter_enumerated() {
    let meta = &input.linking[module_idx];
    if module.as_normal().is_some_and(|module| {
      module.meta.contains(EcmaViewMeta::IndependentInitialization)
        && module
          .import_records
          .iter()
          .all(|record| record.kind != ImportKind::Import || record.resolved_module.is_some())
        && !matches!(
          module.side_effects,
          rolldown_common::side_effects::DeterminedSideEffects::UserDefined(true)
            | rolldown_common::side_effects::DeterminedSideEffects::NoTreeshake
        )
    }) && !matches!(meta.wrap_kind(), WrapKind::Cjs)
      && !meta.is_tla_or_contains_tla_dependency
      && meta.shimmed_missing_exports.is_empty()
      && !input.cyclic_modules.contains(&module_idx)
    {
      independent.insert(module_idx);
    } else {
      rejected.push(module_idx);
    }
  }
  while let Some(module_idx) = rejected.pop() {
    for &importer in &reverse_imports[module_idx] {
      if independent.remove(&importer) {
        rejected.push(importer);
      }
    }
  }
  independent
}

fn apply_consumer_local_reexport_plan(
  input: &OrderLoweringInput<'_>,
  output: &mut OrderLoweringOutput<'_>,
  runtime_helper: RuntimeHelper,
  plan: &ConsumerLocalReexportPlan,
) {
  for &(module_idx, rec_idx) in &plan.records {
    output.state.insert_consumer_local_reexport_record(module_idx, rec_idx);
  }
  for &module_idx in &plan.modules {
    output.state.set_consumer_local_reexport_route(module_idx);
  }
  for (carrier_index, carrier) in plan.carriers.iter().enumerate() {
    let module = input.modules[carrier.key.importer]
      .as_normal()
      .expect("order CJS carrier owner should be a normal module");
    let wrapper_ref = output.symbols.create_facade_root_symbol_ref(
      carrier.key.importer,
      &format!("init_{}_cjs_{carrier_index}", module.repr_name),
    );
    let mut runtime_helpers = runtime_helper;
    if carrier.needs_to_esm {
      runtime_helpers.insert(RuntimeHelper::ToEsm);
    }
    output.state.insert_order_cjs_carrier(
      carrier.key,
      OrderCjsCarrierSpec {
        importee: carrier.importee,
        wrapper_ref,
        namespace_ref: carrier.namespace_ref,
        eager: carrier.eager,
        needs_to_esm: carrier.needs_to_esm,
        is_node_mode: carrier.is_node_mode,
      },
      vec![carrier.importee_wrapper_ref],
      runtime_helpers,
    );
    for &symbol_ref in &carrier.mapped_symbols {
      output.state.map_order_cjs_carrier_symbol(symbol_ref, carrier.key);
    }
  }
}

pub(super) fn apply_consumer_local_reexport_plan_probe(
  state: &mut OrderWrapState,
  plan: &ConsumerLocalReexportPlan,
) {
  for &(module_idx, rec_idx) in &plan.records {
    state.insert_consumer_local_reexport_record(module_idx, rec_idx);
  }
  for &module_idx in &plan.modules {
    state.set_consumer_local_reexport_route(module_idx);
  }
  for carrier in &plan.carriers {
    state.insert_order_cjs_carrier_probe(
      carrier.key,
      OrderCjsCarrierSpec {
        importee: carrier.importee,
        wrapper_ref: carrier.namespace_ref,
        namespace_ref: carrier.namespace_ref,
        eager: carrier.eager,
        needs_to_esm: carrier.needs_to_esm,
        is_node_mode: carrier.is_node_mode,
      },
    );
    for &symbol_ref in &carrier.mapped_symbols {
      state.map_order_cjs_carrier_symbol(symbol_ref, carrier.key);
    }
  }
}

struct OrderLoweringOutput<'a> {
  symbols: &'a mut SymbolRefDb,
  state: &'a mut OrderWrapState,
}

pub(super) struct FrozenReexportUsage {
  root_paths: FxHashMap<(ModuleIdx, ImportRecordIdx), ConsumedReexportPath>,
  nested_records: FxHashSet<(ModuleIdx, ImportRecordIdx)>,
  consumed_facades: FxHashSet<SymbolRef>,
  unused_require_only_namespaces: FxHashSet<ModuleIdx>,
}

impl FrozenReexportUsage {
  pub(super) fn nested_records(&self) -> &FxHashSet<(ModuleIdx, ImportRecordIdx)> {
    &self.nested_records
  }

  pub(super) fn consumed_facades(&self) -> &FxHashSet<SymbolRef> {
    &self.consumed_facades
  }

  pub(super) fn into_consumed_reexport_state(
    self,
  ) -> (FxHashMap<(ModuleIdx, ImportRecordIdx), ConsumedReexportPath>, FxHashSet<ModuleIdx>) {
    (self.root_paths, self.unused_require_only_namespaces)
  }
}

impl GenerateStage<'_> {
  fn top_level_awaits_import(&self, &(importer, stmt, node, _): &DynamicImportSite) -> Option<()> {
    let ast = self.ast_table[importer].as_ref()?;
    let (body_idx, offset) = self.link_output.stmt_infos[importer].source_position(stmt);
    (ast.top_level_awaited_import(body_idx, offset)? == node).then_some(())
  }

  pub(super) fn plan_grouped_dynamic_imports(
    &self,
    chunk_graph: &mut ChunkGraph,
    order_state: &mut OrderWrapState,
  ) -> Option<OrderAnalysis> {
    if !self.options.has_manual_code_splitting_groups()
      || !self.link_output.metas.iter().any(|meta| meta.is_tla_or_contains_tla_dependency)
    {
      return None;
    }
    let runtime = self.link_output.runtime.id();
    let mut plan = OrderWrapPlan::default();
    for (&target, entries) in &self.link_output.entries {
      let [entry] = entries.as_slice() else { continue };
      let Some(&facade) = chunk_graph.entry_module_to_entry_chunk.get(&target) else { continue };
      let Some(host) = chunk_graph.module_to_chunk[target] else { continue };
      let facade_chunk = &chunk_graph.chunk_table[facade];
      let Some(module) = self.link_output.module_table[target].as_normal() else { continue };
      let meta = &self.link_output.metas[target];
      let sites = entry.related_stmt_infos.iter().filter(|&&(importer, stmt, _, record)| {
        self.is_included_dynamic_import_record(importer, stmt, record, target)
      });
      let mut is_kept = self.kept_importee(target);
      if !is_pure_dynamic_entry_chunk(facade_chunk)
        || facade_chunk.entry_module_idx() != Some(target)
        || !facade_chunk.modules.is_empty()
        || !module.importers_idx.is_empty()
        || meta.is_tla_or_contains_tla_dependency
        || meta
          .load_dependencies
          .iter()
          .any(|&dep| dep != target && dep != runtime && (module.meta.has_eval() || is_kept(dep)))
        || !self.is_order_wrap_eligible(target)
        || !sites.clone().any(|&(importer, ..)| chunk_graph.module_to_chunk[importer] == Some(host))
        || sites.clone().any(|site| self.top_level_awaits_import(site).is_none())
        || self.dynamic_entry_extraction_skip_reason(chunk_graph, facade, target).is_some()
      {
        continue;
      }

      plan.insert(target);
      order_state.insert_simulated_facade_namespace(
        module.namespace_object_ref,
        host,
        RuntimeHelper::ExportAll,
        self.simulated_facade_namespace_exports(target),
        sites.map(|site| site.0),
      );
      let namespaces = &mut chunk_graph.common_chunk_exported_facade_chunk_namespace;
      namespaces.entry(host).or_default().insert(target);
      chunk_graph.entry_module_to_entry_chunk.insert(target, host);
      chunk_graph
        .post_chunk_optimization_operations
        .insert(facade, PostChunkOptimizationOperation::Removed);
    }
    (!plan.is_empty()).then_some(OrderAnalysis { plan })
  }

  /// Returns whether the chunk topology changed.
  pub(super) fn apply_order_wraps(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    analysis: &OrderAnalysis,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
    order_state: &mut OrderWrapState,
  ) -> bool {
    let plan = &analysis.plan;
    let strict = self.options.is_strict_execution_order_enabled();
    let code_splitting_disabled = self.options.code_splitting.is_disabled();
    // In strict builds, chunk placement routes each carrier barrel's leaves per
    // consumer. Lowering must therefore materialize the same routes even when no module needs
    // an order wrapper — an unrouted emission would keep the barrel's monolithic interop body
    // while its leaves sit in per-consumer entry chunks, leaving those chunks `require()`ing
    // each other in a startup cycle (#10515).
    //
    // A single-entry build with code splitting disabled is the one case with no such consumer:
    // placement has a single reachability bit, so the probe's routes moved nothing, and an empty
    // plan there means strict lowering was a no-op, which the on-demand mode promises to keep
    // byte-equivalent to the flag-off output (see `cjs_reexport_barrel_code_splitting_disabled`).
    // Keep that contract by not routing, and return before the cycle scan and routing fixpoint
    // below so this untouched case stays as cheap as it was. The disabled option alone is not
    // enough: only dynamic entries are dropped in disabled mode, so a plugin-emitted chunk still
    // adds a second entry whose per-entry placement consumes the probe's routes like any
    // splitting build (`disabled_splitting_emitted_entry`). `entries` counts distinct entry
    // modules where placement counts flattened entry points, but duplicate entry points on one
    // module produce identical bit sets, so one entry module still means the routes moved
    // nothing.
    if plan.is_empty() && code_splitting_disabled && self.link_output.entries.len() <= 1 {
      return self.apply_inert_order_wrap_plan(
        chunk_graph,
        used_symbol_refs_builder,
        order_state,
        plan,
      );
    }
    let runtime_helper = self.esm_runtime_helper();
    let mut cyclic_modules = FxHashSet::default();
    if strict {
      cyclic_modules = synchronous_cycle_modules(&self.link_output.module_table.modules);
    }
    let input = OrderLoweringInput {
      plan,
      modules: &self.link_output.module_table.modules,
      linking: &self.link_output.metas,
      statements: &self.link_output.stmt_infos,
      asts: &self.ast_table,
      keep_names: self.options.keep_names,
      export_chains: &self.link_output.normal_symbol_exports_chain_map,
      star_reexport_records_by_imported_symbol: &self
        .link_output
        .star_reexport_records_by_imported_symbol,
      member_read_star_reexport_paths: &self.link_output.member_read_star_reexport_paths,
      kept_inlined_constant_reads: &self.link_output.kept_inlined_constant_reads,
      used_symbol_refs_builder,
      cyclic_modules: &cyclic_modules,
      tree_shaking: self.options.treeshake.is_some(),
      code_splitting_disabled,
      runtime_idx: self.link_output.runtime.id(),
    };
    let reexport_plan = strict.then(|| consumer_local_reexport_plan(&input, order_state));
    if plan.is_empty() && reexport_plan.as_ref().is_none_or(ConsumerLocalReexportPlan::is_empty) {
      return self.apply_inert_order_wrap_plan(
        chunk_graph,
        used_symbol_refs_builder,
        order_state,
        plan,
      );
    }

    let mut output =
      OrderLoweringOutput { symbols: &mut self.link_output.symbol_db, state: order_state };
    lower_order_state(&input, &mut output, runtime_helper, reexport_plan.as_ref());
    if order_state.has_consumer_local_reexport_routes() {
      self.populate_consumer_local_namespace_targets(order_state);
    }
    let runtime_idx = self.link_output.runtime.id();
    order_state.compute_runtime_symbol_closure(
      &self.link_output.runtime,
      &self.link_output.stmt_infos[runtime_idx],
      &self.link_output.symbol_db,
    );
    self.place_order_wrap_modules(chunk_graph, plan, order_state);
    // Restoring runs before everything below it. A restored facade is an optimizer-removed chunk
    // brought back to life, so it changes both the live-chunk count the runtime placement reads
    // and the edge set the facade decision reads — and `compute_chunk_imports` skips removed
    // chunks, so asking first would hide the edge from a revived facade to the chunk hosting its
    // implementation, leaving an entry that shares that chunk with an inline trigger the restored
    // facade's load then fires. Restoring is not itself a candidate for the necessity gate: it
    // exists because a chunk can host only one entry's top-level trigger, so an entry merged into
    // another entry's chunk has no trigger at all without its own file.
    if strict && self.restore_order_wrap_entry_facades(chunk_graph, plan, order_state) {
      // An optimizer-eliminated facade that stays collapsed gains the same exact simulated
      // namespace requirement as a facade collapsed by the creation pass below. Close any late
      // runtime-helper dependencies before runtime placement and final cross-chunk linking.
      order_state.compute_runtime_symbol_closure(
        &self.link_output.runtime,
        &self.link_output.stmt_infos[runtime_idx],
        &self.link_output.symbol_db,
      );
    }
    // Placement runs before the facade decision so that decision can ask the real link computation
    // which chunks import which: the order wrappers demand runtime helpers, and resolving a
    // depended symbol to its chunk requires the runtime module to already sit in one. The merge
    // re-proof this normalizes for is deferred to `fold_runtime_chunk_after_order_lowering` below,
    // because it counts the runtime chunk's consumers and must see the final facade topology.
    let fold_runtime_chunk = (self.link_output.metas[runtime_idx].is_included
      || !order_state.required_runtime_helpers().is_empty())
      && self.ensure_runtime_module_for_order_wraps(chunk_graph);
    // Refresh the namespace facts against the lowered order state before querying the edges.
    // `finalize_chunk_plan` re-runs this once more after lowering anyway; doing it here too means
    // the query sees the namespaces the final link pass will see, instead of the provisional
    // pre-lowering set, so a namespace an import overlay demands cannot become an edge the query
    // missed. Facades do not move modules between chunks, so the result is the same before and
    // after they are created.
    self.finalized_module_namespace_ref_usage(chunk_graph, order_state);
    // Collecting the candidates reads only the module graph, so it can run before the edges and
    // spare the query entirely when no entry could need a facade in the first place.
    let candidates = if strict { self.entry_facade_candidates(plan) } else { Vec::new() };
    if !candidates.is_empty() {
      let import_edges =
        self.entry_facade_import_edges(chunk_graph, used_symbol_refs_builder, order_state);
      self.create_order_wrap_entry_facades(chunk_graph, candidates, &import_edges, order_state);
      // `create_order_wrap_entry_facades` may replace a newly-created dynamic facade with a
      // call-site trigger. Its simulated namespace adds late runtime-helper demand after the
      // initial closure above (`__exportAll`, plus `__reExport` when the finalizer will merge an
      // external star), so close the dependency set once more before placement and final
      // cross-chunk linking consume it.
      order_state.compute_runtime_symbol_closure(
        &self.link_output.runtime,
        &self.link_output.stmt_infos[runtime_idx],
        &self.link_output.symbol_db,
      );
    }
    if fold_runtime_chunk {
      self.fold_runtime_chunk_after_order_lowering(
        chunk_graph,
        order_state,
        used_symbol_refs_builder,
      );
    }
    chunk_graph.sort_chunk_modules(self.link_output, self.options);
    self.renumber_live_chunks(chunk_graph);
    true
  }

  pub(super) fn populate_consumer_local_namespace_targets(&self, order_state: &mut OrderWrapState) {
    let consumer_local_namespace_targets = self
      .link_output
      .module_table
      .modules
      .iter_enumerated()
      .filter(|(module_idx, _)| {
        order_state.is_consumer_local_reexport_route(*module_idx)
          || (order_state.has_consumer_local_reexport_records(*module_idx)
            && self.link_output.entries.contains_key(module_idx))
      })
      .filter_map(|(module_idx, module)| {
        let module = module.as_normal()?;
        let targets = collect_wrapped_esm_init_targets_for_module_namespace(
          &WrappedEsmInitTargetContext {
            importer: module,
            importer_meta: &self.link_output.metas[module_idx],
            modules: &self.link_output.module_table.modules,
            metas: &self.link_output.metas,
            stmt_infos: &self.link_output.stmt_infos,
            symbol_db: &self.link_output.symbol_db,
            constant_value_map: &self.link_output.global_constant_symbol_map,
            inline_const_mode: self.options.optimization.inline_const.map(|config| config.mode),
            order_wrap_state: order_state,
            strict_execution_order: true,
          },
          |_| true,
        );
        Some((module_idx, targets))
      })
      .collect_vec();
    for (module_idx, targets) in consumer_local_namespace_targets {
      order_state.set_consumer_local_namespace_targets(module_idx, targets);
    }
  }

  /// The no-lowering tail of [`GenerateStage::apply_order_wraps`]: nothing is order-wrapped and
  /// no consumer-local route exists, so only entry-trigger facades can still be needed — a pure
  /// interop graph can share one entry's chunk with another entry. With nothing lowered, the only
  /// candidates are interop-wrapped entries, so a pure-ESM graph has none and asks nothing.
  ///
  /// The passes hoisted ahead of the facade query on the lowering path are skipped here, which is
  /// safe only because an empty plan with no consumer-local routes makes each one a no-op:
  /// nothing demands an order-wrap runtime helper, restoring is filtered by the plan, and
  /// `finalize_chunk_plan` already ran the namespace pass against this same default `order_state`.
  fn apply_inert_order_wrap_plan(
    &self,
    chunk_graph: &mut ChunkGraph,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
    order_state: &mut OrderWrapState,
    plan: &OrderWrapPlan,
  ) -> bool {
    let candidates = self.entry_facade_candidates(plan);
    if candidates.is_empty() {
      return false;
    }
    let import_edges =
      self.entry_facade_import_edges(chunk_graph, used_symbol_refs_builder, order_state);
    if !self.create_order_wrap_entry_facades(chunk_graph, candidates, &import_edges, order_state) {
      return false;
    }
    order_state.compute_runtime_symbol_closure(
      &self.link_output.runtime,
      &self.link_output.stmt_infos[self.link_output.runtime.id()],
      &self.link_output.symbol_db,
    );
    chunk_graph.sort_chunk_modules(self.link_output, self.options);
    self.renumber_live_chunks(chunk_graph);
    true
  }

  /// The chunk->chunk static import edges the entry-facade decision is taken against.
  ///
  /// Computed from the fully lowered order state through the same cross-chunk link pass that
  /// produces the final edges, so the decision reads facts rather than a re-derived approximation
  /// of them. See [`GenerateStage::lowered_static_import_edges`].
  fn entry_facade_import_edges(
    &self,
    chunk_graph: &ChunkGraph,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
    order_state: &OrderWrapState,
  ) -> IndexVec<ChunkIdx, FxHashSet<ChunkIdx>> {
    if self.options.code_splitting.is_disabled() {
      // A single-chunk build has no other chunk to load the entry's implementation, and
      // `create_order_wrap_entry_facades` bails out on it anyway.
      return index_vec![FxHashSet::default(); chunk_graph.chunk_table.len()];
    }
    let final_esm_init_metadata = self.compute_wrapped_esm_init_metadata(
      &self.ast_table,
      chunk_graph,
      order_state,
      used_symbol_refs_builder.view(),
    );
    self.lowered_static_import_edges(
      chunk_graph,
      used_symbol_refs_builder,
      order_state,
      &final_esm_init_metadata,
    )
  }

  fn place_order_wrap_modules(
    &self,
    chunk_graph: &ChunkGraph,
    plan: &OrderWrapPlan,
    order_state: &mut OrderWrapState,
  ) {
    // Plan members are included user modules, so chunk assignment already placed every one.
    // Sorted so synthetic-statement registration order (which feeds deconfliction naming)
    // stays deterministic.
    let order_wrapped_modules = plan
      .modules()
      .filter(|module_idx| order_state.has_order_wrapper(*module_idx))
      .sorted_unstable_by_key(|idx| self.link_output.module_table[*idx].exec_order())
      .collect_vec();
    for module_idx in order_wrapped_modules {
      let chunk_idx =
        chunk_graph.module_to_chunk[module_idx].expect("order-wrapped module should have a chunk");
      order_state.assign_order_wrapper_chunk(module_idx, chunk_idx);
    }
    // carrier registration feeds symbol deconfliction too. module indices reflect load
    // completion, so hash-map iteration would assign suffixes in a different order per build.
    let carriers = order_state
      .order_cjs_carrier_keys()
      .sorted_unstable_by_key(|key| {
        (self.link_output.module_table[key.importer].exec_order(), key.record)
      })
      .collect_vec();
    for key in carriers {
      let importee =
        order_state.order_cjs_carrier(key).expect("order CJS carrier should exist").importee;
      let chunk_idx = chunk_graph.module_to_chunk[importee]
        .expect("order CJS carrier importee should have a chunk");
      order_state.assign_order_cjs_carrier_chunk(key, chunk_idx);
    }
  }

  /// Entries whose inline `init_E()` trigger might have to move into a facade — an order-wrapped
  /// entry, or an interop-wrapped one, whether or not anything imports it.
  ///
  /// Reads only the module graph, never the chunk topology, so the caller can collect these before
  /// computing the import edges and skip that query entirely when there is nothing to decide.
  fn entry_facade_candidates(&self, plan: &OrderWrapPlan) -> Vec<ModuleIdx> {
    if self.options.code_splitting.is_disabled() {
      return vec![];
    }
    let mut candidates = plan
      .modules()
      .filter(|module_idx| self.link_output.entries.contains_key(module_idx))
      .collect_vec();
    candidates.extend(self.link_output.entries.keys().copied().filter(|entry_module_idx| {
      !matches!(self.link_output.metas[*entry_module_idx].wrap_kind(), WrapKind::None)
    }));
    candidates
  }

  /// Whether a chunk that imports the chunk of entry `E` can be loaded before `E` has run, which
  /// would run `E`'s inline `init_E()` trigger during an unrelated load. A chunk that is loaded
  /// only through `E`'s chunk (its static imports, or `import()` calls made by `E`'s program and
  /// the chunks those load) evaluates after `E` started, and `init_E()` runs once, so it does not
  /// need a facade. Such a chunk is common: a lazy route chunk that imports the client entry's
  /// shared code. See https://github.com/rolldown/rolldown/issues/12575.
  ///
  /// An importer that `E`'s chunk reaches through its own static imports runs before `E`'s body,
  /// so it keeps the facade too, and so does every importer once a chunk reached before `E` holds
  /// an `import()` with a non-static specifier or an external target.
  ///
  /// Kept conservative: only a user-defined entry without top-level `await` (a chunk loaded while
  /// `E` awaits would wait on `E`), never one that is also dynamically imported. Every other entry
  /// and emitted chunk is a root, and the walk from the roots never passes through `E`'s chunk.
  /// The caller also limits it to ES output without `preserveModules`.
  fn entry_chunk_imported_before_entry(
    &self,
    chunk_graph: &ChunkGraph,
    entry_module_idx: ModuleIdx,
    entry_chunk_idx: ChunkIdx,
    import_edges: &IndexVec<ChunkIdx, FxHashSet<ChunkIdx>>,
    dynamic_import_edges: &FxHashMap<ChunkIdx, FxHashSet<ChunkIdx>>,
    runtime_dynamic_import_chunks: &FxHashSet<ChunkIdx>,
  ) -> bool {
    let is_root = |chunk_idx: ChunkIdx| {
      !matches!(
        chunk_graph.post_chunk_optimization_operations.get(&chunk_idx),
        Some(PostChunkOptimizationOperation::Removed)
      ) && matches!(
        chunk_graph.chunk_table[chunk_idx].kind,
        ChunkKind::EntryPoint { meta, .. }
          if meta.intersects(ChunkMeta::UserDefinedEntry | ChunkMeta::EmittedChunk)
      )
    };
    let entry_is_plain_user_entry = matches!(
      chunk_graph.chunk_table[entry_chunk_idx].kind,
      ChunkKind::EntryPoint { meta, module }
        if module == entry_module_idx
          && meta.contains(ChunkMeta::UserDefinedEntry)
          && !meta.contains(ChunkMeta::DynamicImported)
    );
    if !entry_is_plain_user_entry
      || self.link_output.metas[entry_module_idx].is_tla_or_contains_tla_dependency
    {
      return true;
    }
    // `E`'s chunk evaluates its static imports before its own body. An importer reached that way
    // closes a cycle through `E`'s chunk and runs before `E` has started, so it still needs the
    // facade (CommonJS output would otherwise call `init_E` before it is exported).
    let mut seen = FxHashSet::default();
    let mut queue = import_edges[entry_chunk_idx].iter().copied().collect_vec();
    while let Some(chunk_idx) = queue.pop() {
      if chunk_idx == entry_chunk_idx || !seen.insert(chunk_idx) {
        continue;
      }
      if import_edges[chunk_idx].contains(&entry_chunk_idx) {
        return true;
      }
      queue.extend(import_edges[chunk_idx].iter().copied().filter(|next| !seen.contains(next)));
    }
    let mut seen = FxHashSet::default();
    let mut queue = chunk_graph
      .chunk_table
      .indices()
      .filter(|&chunk_idx| chunk_idx != entry_chunk_idx && is_root(chunk_idx))
      .collect_vec();
    while let Some(chunk_idx) = queue.pop() {
      if !seen.insert(chunk_idx) {
        continue;
      }
      // A non-static or external `import()` can load any chunk file by path, including an
      // importer of `E`'s chunk, so a chunk reached before `E` that holds one keeps the facade.
      if import_edges[chunk_idx].contains(&entry_chunk_idx)
        || runtime_dynamic_import_chunks.contains(&chunk_idx)
      {
        return true;
      }
      let statics = import_edges[chunk_idx].iter();
      let dynamics = dynamic_import_edges.get(&chunk_idx).into_iter().flatten();
      queue.extend(
        statics
          .chain(dynamics)
          .copied()
          .filter(|&next| next != entry_chunk_idx && !seen.contains(&next)),
      );
    }
    false
  }

  /// The chunks that hold an `import()` that can load any chunk file by path: a non-static
  /// specifier, or an external module (a runtime plugin loader may import the bundle's files).
  fn chunks_with_runtime_dynamic_import(&self, chunk_graph: &ChunkGraph) -> FxHashSet<ChunkIdx> {
    let mut chunks = FxHashSet::default();
    for module in
      self.link_output.module_table.modules.iter().filter_map(|module| module.as_normal())
    {
      let Some(chunk_idx) = chunk_graph.module_to_chunk[module.idx] else { continue };
      if chunks.contains(&chunk_idx) {
        continue;
      }
      let meta = &self.link_output.metas[module.idx];
      let has_runtime_dynamic_import = self.link_output.stmt_infos[module.idx]
        .iter_enumerated()
        .any(|(stmt_info_idx, stmt_info)| {
          meta.stmt_info_included.has_bit(stmt_info_idx)
            && (stmt_info.meta.contains(StmtInfoMeta::NonStaticDynamicImport)
              || stmt_info.import_records.iter().any(|rec_idx| {
                let rec = &module.import_records[*rec_idx];
                rec.kind == ImportKind::DynamicImport
                  && !rec.meta.contains(ImportRecordMeta::DeadDynamicImport)
                  && rec
                    .resolved_module
                    .is_some_and(|idx| self.link_output.module_table[idx].is_external())
              }))
        });
      if has_runtime_dynamic_import {
        chunks.insert(chunk_idx);
      }
    }
    chunks
  }

  fn create_order_wrap_entry_facades(
    &self,
    chunk_graph: &mut ChunkGraph,
    facade_candidates: Vec<ModuleIdx>,
    import_edges: &IndexVec<ChunkIdx, FxHashSet<ChunkIdx>>,
    order_state: &mut OrderWrapState,
  ) -> bool {
    if self.options.code_splitting.is_disabled() {
      return false;
    }

    let mut imported_chunks = FxHashSet::default();
    for (chunk_idx, importee_chunks) in import_edges.iter_enumerated() {
      imported_chunks
        .extend(importee_chunks.iter().copied().filter(|importee| *importee != chunk_idx));
    }
    // A dynamic import evaluates its target's chunk, so an inline entry trigger hosted there
    // would run the entry's whole program during that load (e.g. a manual group placing a
    // dynamic target next to an entry). The static edge set cannot see these loads; collect
    // the cross-chunk dynamic-import targets directly.
    let mut dynamic_target_modules_by_chunk: FxHashMap<ChunkIdx, FxHashSet<ModuleIdx>> =
      FxHashMap::default();
    // Chunk-level `import()` edges, for `entry_chunk_imported_before_entry`.
    let mut dynamic_import_edges: FxHashMap<ChunkIdx, FxHashSet<ChunkIdx>> = FxHashMap::default();
    for module in
      self.link_output.module_table.modules.iter().filter_map(|module| module.as_normal())
    {
      if !self.link_output.metas[module.idx].is_included {
        continue;
      }
      let importer_chunk = chunk_graph.module_to_chunk[module.idx];
      for rec in &module.import_records {
        // Only records the emitted code still executes count as loads. Tree shaking flags a
        // dynamic record whose entry it dropped as `DeadDynamicImport`, and the finalizer rewrites
        // exactly those to an inert `Promise.resolve().then(...)` stub that loads nothing — so a
        // dead record must not force the split. The importee can still be included through a
        // static route, which is precisely when it may share an entry's chunk. Same exclusion as
        // `dynamic_already_loaded`.
        if rec.kind != ImportKind::DynamicImport
          || rec.meta.contains(ImportRecordMeta::DeadDynamicImport)
        {
          continue;
        }
        let Some(importee_idx) = rec.resolved_module else { continue };
        if !self.link_output.module_table[importee_idx].is_normal()
          || !self.link_output.metas[importee_idx].is_included
        {
          continue;
        }
        let Some(importee_chunk) = chunk_graph.module_to_chunk[importee_idx] else { continue };
        if importer_chunk == Some(importee_chunk) {
          continue;
        }
        dynamic_target_modules_by_chunk.entry(importee_chunk).or_default().insert(importee_idx);
        if let Some(importer_chunk) = importer_chunk {
          dynamic_import_edges.entry(importer_chunk).or_default().insert(importee_chunk);
        }
      }
    }
    // An entry's `init_E()` trigger may stay inline at the top of the chunk hosting `E` exactly
    // while that chunk is loaded only to enter `E`. Once anything else can load it — another chunk
    // imports it, or it also hosts some other chunk's dynamic-import target — the trigger has to
    // move into a facade or `E`'s program runs during that unrelated load.
    //
    // This is the same question for an order-wrapped entry and for an interop-wrapped one, so all
    // candidate sources are gated by it. It used to be asked only of interop entries, and only in
    // on-demand mode; an order-wrapped entry always split, which cost one extra chunk per entry
    // (including every dynamic entry) even when nothing but the entry itself could load the chunk.
    //
    // An entry whose chunk is imported can still keep its trigger when none of the importers can
    // load before it (`entry_chunk_imported_before_entry`). That adds exports to the entry's own
    // file: `init_E` and what the importers read. CommonJS output copies those values right after
    // `init_E()`, before an importer's own `init_*()` call sets them, and with `preserveModules`
    // the file is the module's public interface, so both always split.
    let importers_may_wait_for_entry =
      self.options.format.is_esm() && !self.options.preserve_modules;
    let runtime_dynamic_import_chunks =
      LazyCell::new(|| self.chunks_with_runtime_dynamic_import(chunk_graph));
    let mut entries_to_split = facade_candidates
      .into_iter()
      .filter(|entry_module_idx| {
        chunk_graph.entry_module_to_entry_chunk.get(entry_module_idx).is_some_and(
          |entry_chunk_idx| {
            (imported_chunks.contains(entry_chunk_idx)
              && (!importers_may_wait_for_entry
                || self.entry_chunk_imported_before_entry(
                  chunk_graph,
                  *entry_module_idx,
                  *entry_chunk_idx,
                  import_edges,
                  &dynamic_import_edges,
                  &runtime_dynamic_import_chunks,
                )))
              // A dynamic import of the entry module itself must run its program, so only
              // other hosted targets force the split.
              || dynamic_target_modules_by_chunk.get(entry_chunk_idx).is_some_and(|targets| {
                targets.iter().any(|target| target != entry_module_idx)
              })
          },
        )
      })
      .collect_vec();
    entries_to_split.sort_unstable_by_key(|idx| self.link_output.module_table[*idx].exec_order());
    entries_to_split.dedup();

    let dynamic_importers =
      self.live_dynamic_importers(chunk_graph, entries_to_split.iter().copied());

    let mut created = false;
    for entry_module_idx in entries_to_split {
      let Some(entry_chunk_idx) =
        chunk_graph.entry_module_to_entry_chunk.get(&entry_module_idx).copied()
      else {
        continue;
      };
      if matches!(
        chunk_graph.post_chunk_optimization_operations.get(&entry_chunk_idx),
        Some(PostChunkOptimizationOperation::Removed)
      ) {
        continue;
      }

      let importer_sites = &dynamic_importers[&entry_module_idx];
      let importer_chunks =
        importer_sites.iter().map(|importer| importer.trigger_chunk).collect_vec();
      let entry_meta = &self.link_output.metas[entry_module_idx];
      let collapse_has_sync_init_targets =
        if let Some(targets) = order_state.consumer_local_namespace_targets(entry_module_idx) {
          targets.iter().all(|target| match target {
            WrappedEsmInitTarget::Module(module_idx) => order_state
              .esm_init_target(*module_idx, &self.link_output.metas[*module_idx])
              .is_some_and(|target| !target.tla_tainted),
            WrappedEsmInitTarget::CjsCarrier(_) => true,
            WrappedEsmInitTarget::SharedDeferredEagerInit(module_idx) => {
              !self.link_output.metas[*module_idx].is_tla_or_contains_tla_dependency
            }
          })
        } else {
          order_state
            .esm_init_target(entry_module_idx, entry_meta)
            .is_some_and(|target| !target.tla_tainted)
        };
      let collapse_carries_trigger = collapse_has_sync_init_targets
          && !entry_meta.is_tla_or_contains_tla_dependency
          && !importer_sites.is_empty()
          && importer_sites.iter().all(|importer| importer.trigger_chunk.is_some())
          // A facade restored after chunk optimization is also an entry chunk, but its module
          // lives in a different implementation chunk. Only collapse an entry chunk that still
          // owns the dynamic entry implementation; otherwise this would merely turn the empty
          // facade into an empty common chunk and leave the entry mapping pointing at it.
          && chunk_graph.chunk_table[entry_chunk_idx].modules.contains(&entry_module_idx)
          && matches!(
            chunk_graph.chunk_table[entry_chunk_idx].kind,
            ChunkKind::EntryPoint { meta, module, .. }
              if module == entry_module_idx && meta == ChunkMeta::DynamicImported
          )
          // Entry-level external stars render on the facade chunk, with format-specific behavior
          // that a module-local simulated namespace does not reproduce. ESM would lose its
          // chunk-level `export *`; CJS-like formats would replace a deduplicated `Object.keys`
          // merge with per-record `__reExport` calls (which also differ for primitive exports).
          // The chunk fact includes direct and transitive star chains, so keep either shape.
          && chunk_graph.chunk_table[entry_chunk_idx].entry_level_external_module_idx.is_empty()
          && !self.order_wrap_host_can_expose_then_export(
            chunk_graph,
            entry_chunk_idx,
            &importer_chunks,
          );

      if collapse_carries_trigger {
        let entry_module = self.link_output.module_table[entry_module_idx]
          .as_normal()
          .expect("dynamic entry should be a normal module");
        let namespace_exports = self.simulated_facade_namespace_exports(entry_module_idx);
        let bits = chunk_graph.chunk_table[entry_chunk_idx].bits.clone();
        let entry_chunk = &mut chunk_graph.chunk_table[entry_chunk_idx];
        entry_chunk.kind = ChunkKind::Common;
        entry_chunk.add_creation_reason(
          ChunkCreationReason::CommonChunk { bits: &bits, link_output: self.link_output },
          self.options,
        );
        chunk_graph
          .common_chunk_exported_facade_chunk_namespace
          .entry(entry_chunk_idx)
          .or_default()
          .insert(entry_module_idx);
        order_state.insert_simulated_facade_namespace(
          entry_module.namespace_object_ref,
          entry_chunk_idx,
          RuntimeHelper::ExportAll,
          namespace_exports,
          importer_sites.iter().map(|importer| importer.module_idx),
        );
        created = true;
        continue;
      }

      if chunk_graph.chunk_table[entry_chunk_idx].entry_module_idx() == Some(entry_module_idx) {
        created |= self.create_entry_facade(chunk_graph, entry_chunk_idx);
      }
    }
    created
  }

  fn simulated_facade_namespace_exports(
    &self,
    entry_module_idx: ModuleIdx,
  ) -> Vec<SimulatedFacadeNamespaceExport> {
    self.link_output.metas[entry_module_idx]
      .referenced_canonical_exports_symbols(
        entry_module_idx,
        EntryPointKind::DynamicImport,
        &self.link_output.dynamic_import_exports_usage_map,
        false,
      )
      .map(|(name, export)| {
        let canonical_ref = self.link_output.symbol_db.canonical_ref_for(export.symbol_ref);
        let is_inlinable_constant =
          self.link_output.global_constant_symbol_map.get(&canonical_ref).is_some_and(|meta| {
            !meta.commonjs_export
              && (!self.options.optimization.is_inline_const_smart_mode() || meta.safe_to_inline)
          });
        SimulatedFacadeNamespaceExport {
          name: name.clone(),
          referenced_symbol: (!is_inlinable_constant).then_some(export.symbol_ref),
        }
      })
      .collect()
  }

  /// Collect every live `import()` call site for the requested dynamic entries. Statement
  /// inclusion is authoritative: a surviving import record in an excluded statement is not an
  /// emitted call site and therefore cannot carry an entry trigger.
  fn live_dynamic_importers(
    &self,
    chunk_graph: &ChunkGraph,
    targets: impl IntoIterator<Item = ModuleIdx>,
  ) -> FxHashMap<ModuleIdx, Vec<LiveDynamicImporter>> {
    let mut importers: FxHashMap<ModuleIdx, Vec<LiveDynamicImporter>> =
      targets.into_iter().map(|module_idx| (module_idx, Vec::new())).collect();
    for module in
      self.link_output.module_table.modules.iter().filter_map(|module| module.as_normal())
    {
      let meta = &self.link_output.metas[module.idx];
      if !meta.is_included {
        continue;
      }
      for (stmt_info_idx, stmt_info) in
        self.link_output.stmt_infos[module.idx].iter_enumerated_without_namespace_stmt()
      {
        if !meta.stmt_info_included.has_bit(stmt_info_idx) {
          continue;
        }
        for rec_idx in &stmt_info.import_records {
          let rec = &module.import_records[*rec_idx];
          if rec.kind == ImportKind::DynamicImport
            && !rec.meta.contains(ImportRecordMeta::DeadDynamicImport)
            && let Some(importee_idx) = rec.resolved_module
            && let Some(target_importers) = importers.get_mut(&importee_idx)
          {
            target_importers.push(LiveDynamicImporter {
              module_idx: module.idx,
              trigger_chunk: chunk_graph.module_to_chunk[module.idx],
            });
          }
        }
      }
    }
    importers
  }

  fn restore_order_wrap_entry_facades(
    &self,
    chunk_graph: &mut ChunkGraph,
    plan: &OrderWrapPlan,
    order_state: &mut OrderWrapState,
  ) -> bool {
    if self.options.code_splitting.is_disabled() {
      return false;
    }

    let entries_to_restore = plan
      .modules()
      .filter(|module_idx| self.link_output.entries.contains_key(module_idx))
      .sorted_unstable_by_key(|idx| self.link_output.module_table[*idx].exec_order())
      .collect_vec();
    if entries_to_restore.is_empty() {
      return false;
    }

    // One statement-aware scan serves every restore candidate. See `live_dynamic_importers`.
    let dynamic_importers =
      self.live_dynamic_importers(chunk_graph, entries_to_restore.iter().copied());
    let mut recorded_simulated_namespace = false;

    for entry_module_idx in entries_to_restore {
      // Every live importer is a dynamic one, so every entry path into this module is an `import()`
      // that the finalizer can rewrite to carry the trigger: `Promise.resolve().then(() => (init_x(),
      // ns))` when the importer shares the host chunk, `import('./host.js').then(n => (n.init_x(),
      // n.namespace))` when it does not. Neither needs a file of its own, so the eliminated facade
      // stays eliminated. The trade this accepts: the trigger then runs in the rewrite's `.then`, one
      // microtask after the host chunk settles, instead of inside a facade's own evaluation — see
      // `m4_dynamic_facade_race`, which pins that ordering. A module with no live dynamic importer
      // has no call site to carry anything, so it keeps the facade, and an emitted chunk keeps its
      // facade because an `emitFile` reference id must resolve to a real file. See
      // internal-docs/code-splitting/design.md ("Trigger placement") for the policy this
      // implements.
      //
      // One shape breaks that rewrite and keeps the facade: the cross-chunk rewrite reads the
      // target's exports back out of the *host chunk's* namespace, which it obtains by resolving
      // `import('./host.js')`. A namespace carrying a callable `then` is assimilated as a thenable,
      // so the extraction callback never receives it — a chunk-mate's export would change what
      // `import()` of the target observes, which it cannot do in the source.
      // `order_wrap_host_can_expose_then_export` detects that.
      let entry_host_chunk = chunk_graph.module_to_chunk[entry_module_idx];
      let importer_sites = &dynamic_importers[&entry_module_idx];
      let importer_chunks =
        importer_sites.iter().map(|importer| importer.trigger_chunk).collect_vec();
      let collapse_carries_trigger = entry_host_chunk.is_some()
        && !importer_sites.is_empty()
        && importer_sites.iter().all(|importer| importer.trigger_chunk.is_some())
        && !entry_host_chunk.is_some_and(|host_chunk_idx| {
          self.order_wrap_host_can_expose_then_export(chunk_graph, host_chunk_idx, &importer_chunks)
        });

      let eliminated_facade_chunk_indices = chunk_graph
        .chunk_table
        .iter_enumerated()
        .filter_map(|(chunk_idx, chunk)| match chunk.kind {
          ChunkKind::EntryPoint { meta, module, .. }
            if module == entry_module_idx
              && chunk.modules.is_empty()
              && meta.intersects(ChunkMeta::DynamicImported | ChunkMeta::EmittedChunk)
              && matches!(
                chunk_graph.post_chunk_optimization_operations.get(&chunk_idx),
                Some(
                  PostChunkOptimizationOperation::Removed
                    | PostChunkOptimizationOperation::RemovedWithPreservedExports
                )
              ) =>
          {
            Some(chunk_idx)
          }
          ChunkKind::EntryPoint { .. } | ChunkKind::Common => None,
        })
        .collect_vec();
      if eliminated_facade_chunk_indices.is_empty() {
        continue;
      }
      let facade_chunk_indices = eliminated_facade_chunk_indices
        .into_iter()
        .filter(|chunk_idx| {
          matches!(
            chunk_graph.chunk_table[*chunk_idx].kind,
            ChunkKind::EntryPoint { meta, .. }
              if meta.contains(ChunkMeta::EmittedChunk) || !collapse_carries_trigger
          )
        })
        .collect_vec();
      if facade_chunk_indices.is_empty() {
        debug_assert!(collapse_carries_trigger);
        let entry_host_chunk = entry_host_chunk.expect("collapsed entry should have a host chunk");
        debug_assert!(
          chunk_graph
            .common_chunk_exported_facade_chunk_namespace
            .get(&entry_host_chunk)
            .is_some_and(|entries| entries.contains(&entry_module_idx)),
          "optimizer-eliminated dynamic facade should publish its namespace from the host chunk",
        );
        let entry_module = self.link_output.module_table[entry_module_idx]
          .as_normal()
          .expect("dynamic entry should be a normal module");
        order_state.insert_simulated_facade_namespace(
          entry_module.namespace_object_ref,
          entry_host_chunk,
          RuntimeHelper::ExportAll,
          self.simulated_facade_namespace_exports(entry_module_idx),
          importer_sites.iter().map(|importer| importer.module_idx),
        );
        recorded_simulated_namespace = true;
        continue;
      }
      let Some(&facade_chunk_idx) = facade_chunk_indices.first() else {
        unreachable!("empty facade list handled above");
      };

      if let Some(current_chunk_idx) =
        chunk_graph.entry_module_to_entry_chunk.insert(entry_module_idx, facade_chunk_idx)
      {
        let should_remove_key = if let Some(set) =
          chunk_graph.common_chunk_exported_facade_chunk_namespace.get_mut(&current_chunk_idx)
        {
          set.remove(&entry_module_idx);
          set.is_empty()
        } else {
          false
        };
        if should_remove_key {
          chunk_graph.common_chunk_exported_facade_chunk_namespace.remove(&current_chunk_idx);
        }
      }

      for facade_chunk_idx in facade_chunk_indices {
        chunk_graph.post_chunk_optimization_operations.remove(&facade_chunk_idx);
      }
    }
    recorded_simulated_namespace
  }

  /// Whether collapsing a dynamic entry into `host_chunk_idx` could let a cross-chunk `import()`
  /// of that chunk resolve to something other than the chunk's namespace. See
  /// internal-docs/code-splitting/design.md ("Trigger placement") for the trigger-siting policy
  /// this guards.
  ///
  /// The cross-chunk rewrite is `import('./host.js').then(n => (n.init_x(), n.namespace))`, so the
  /// host chunk's namespace passes through the promise resolution procedure. If that namespace
  /// exposes a callable `then`, it is assimilated as a thenable and `n` becomes whatever that
  /// `then` resolves with — the extraction callback never sees the namespace. In the source the
  /// target's `import()` cannot observe a sibling module's exports at all, so this is a behaviour
  /// change and the facade (whose namespace holds only the entry's own exports) has to stay.
  ///
  /// Same-chunk importers are immune: their rewrite is `Promise.resolve().then(() => ...)` and
  /// never dynamically imports the host, so the guard only applies once some importer sits
  /// elsewhere. The check is deliberately over-approximate — every module placed in the chunk
  /// counts, not just the ones whose `then` actually reaches the chunk's export list — because a
  /// false positive only restores a facade while a false negative breaks user code.
  ///
  /// Both name spaces have to be inspected, because `deconflict_exported_names` picks the emitted
  /// name from a different one per chunk kind: an entry chunk exports its entry module's canonical
  /// exports under their source-level alias, while everything reaching a chunk through the
  /// cross-chunk symbol path is emitted under the *declaring symbol's* name. So `export { then as
  /// hostThen }` is a hazard even though no export is named `then`, and `export { local as then }`
  /// is a hazard even though no symbol is named `then`.
  fn order_wrap_host_can_expose_then_export(
    &self,
    chunk_graph: &ChunkGraph,
    host_chunk_idx: ChunkIdx,
    importer_chunks: &[Option<ChunkIdx>],
  ) -> bool {
    if importer_chunks.iter().all(|importer_chunk| *importer_chunk == Some(host_chunk_idx)) {
      return false;
    }

    let symbol_db = &self.link_output.symbol_db;
    let module_can_expose_then = |module_idx: ModuleIdx| {
      self.link_output.metas[module_idx].resolved_exports.iter().any(|(name, export)| {
        name.as_str() == THEN
          || symbol_db.canonical_ref_for(export.symbol_ref).name(symbol_db) == THEN
      })
    };

    let host_chunk = &chunk_graph.chunk_table[host_chunk_idx];
    // An entry chunk keeps its entry module's own export names even when internal exports are
    // minified (see `deconflict_exported_names`), so those always reach the emitted namespace.
    if let ChunkKind::EntryPoint { module, .. } = host_chunk.kind
      && module_can_expose_then(module)
    {
      return true;
    }

    // Mirrors `deconflict_exported_names`: when internal export names are minified they become
    // short generated identifiers that can never be `then`, so only the modules explicitly held
    // back from minification can still contribute one.
    if !self.options.preserve_modules && self.options.minify_internal_exports {
      return chunk_graph
        .merged_emitted_entries()
        .any(|(module, host)| host == host_chunk_idx && module_can_expose_then(module));
    }

    host_chunk.modules.iter().copied().any(module_can_expose_then)
  }

  /// Normalize the runtime module onto a standalone chunk. Returns whether the caller still owes
  /// the runtime-chunk merge re-proof (`fold_runtime_chunk_after_order_lowering`).
  ///
  /// Eviction changes chunk order and helper-import edges, so on-demand analysis must observe
  /// the standalone runtime before selecting wrappers. The entry-facade edge query also needs
  /// the runtime placed so it can resolve helper symbols to their chunk.
  ///
  /// The caller folds the runtime after lowering and facade creation, when [`OrderWrapState`]
  /// contains the complete helper demand and the runtime's consumer set is final.
  pub(super) fn ensure_runtime_module_for_order_wraps(
    &mut self,
    chunk_graph: &mut ChunkGraph,
  ) -> bool {
    let runtime_idx = self.link_output.runtime.id();
    if let Some(runtime_chunk_idx) = chunk_graph.module_to_chunk[runtime_idx] {
      if self.options.code_splitting.is_disabled() {
        return false;
      }
      let runtime_chunk = &chunk_graph.chunk_table[runtime_chunk_idx];
      if runtime_chunk.modules.len() == 1 {
        self.clear_module_symbol_chunk_indices(runtime_idx);
        // Facade restoration can tombstone chunks the pre-lowering merge counted as consumers, so
        // a standalone runtime may only now have a sole consumer left.
        return true;
      }
      let mut bits = runtime_chunk.bits.clone();
      for chunk_idx in self.live_chunks(chunk_graph) {
        bits.union(&chunk_graph.chunk_table[chunk_idx].bits);
      }
      let input_base = runtime_chunk.input_base.clone();
      chunk_graph.chunk_table[runtime_chunk_idx]
        .modules
        .retain(|module_idx| *module_idx != runtime_idx);
      self.update_chunk_runtime_helpers_after_module_removal(
        chunk_graph,
        runtime_chunk_idx,
        runtime_idx,
      );
      let mut new_runtime_chunk = Chunk::new(
        Some("rolldown-runtime".into()),
        None,
        bits,
        vec![],
        ChunkKind::Common,
        input_base,
        None,
      );
      let runtime_chunk_bits = new_runtime_chunk.bits.clone();
      new_runtime_chunk.add_creation_reason(
        ChunkCreationReason::CommonChunk {
          bits: &runtime_chunk_bits,
          link_output: self.link_output,
        },
        self.options,
      );
      let new_runtime_chunk_idx = chunk_graph.add_chunk(new_runtime_chunk);
      chunk_graph.add_module_to_chunk(
        runtime_idx,
        new_runtime_chunk_idx,
        self.link_output.metas[runtime_idx].depended_runtime_helper,
      );
      // The former host derived its `exec_order` from the runtime module (`exec_order` 0) that
      // the move above took out of it, so it would sort ahead of chunks it follows and its
      // importers would evaluate it, and the externals it imports, too early. Re-derive every
      // live chunk's order from its current lead module, as `finalize_chunk_plan` does after the
      // runtime sweep.
      chunk_graph.sort_chunk_modules(self.link_output, self.options);
      self.assign_chunk_exec_orders(chunk_graph);
      self.clear_module_symbol_chunk_indices(runtime_idx);
      return true;
    }

    let live_chunk_indices = self.live_chunks(chunk_graph);
    let Some(first_chunk_idx) = live_chunk_indices.first().copied() else {
      return false;
    };

    if self.options.code_splitting.is_disabled() || live_chunk_indices.len() == 1 {
      let chunk = &mut chunk_graph.chunk_table[first_chunk_idx];
      chunk.modules.insert(0, runtime_idx);
      chunk_graph.module_to_chunk[runtime_idx] = Some(first_chunk_idx);
      self.clear_module_symbol_chunk_indices(runtime_idx);
      return false;
    }

    let mut bits = chunk_graph.chunk_table[first_chunk_idx].bits.clone();
    for chunk_idx in live_chunk_indices.iter().copied().skip(1) {
      bits.union(&chunk_graph.chunk_table[chunk_idx].bits);
    }

    let input_base = chunk_graph.chunk_table[first_chunk_idx].input_base.clone();
    let mut runtime_chunk = Chunk::new(
      Some("rolldown-runtime".into()),
      None,
      bits,
      vec![],
      ChunkKind::Common,
      input_base,
      None,
    );
    let runtime_chunk_bits = runtime_chunk.bits.clone();
    runtime_chunk.add_creation_reason(
      ChunkCreationReason::CommonChunk { bits: &runtime_chunk_bits, link_output: self.link_output },
      self.options,
    );
    let runtime_chunk_idx = chunk_graph.add_chunk(runtime_chunk);
    chunk_graph.add_module_to_chunk(
      runtime_idx,
      runtime_chunk_idx,
      self.link_output.metas[runtime_idx].depended_runtime_helper,
    );
    self.assign_chunk_exec_orders(chunk_graph);
    self.clear_module_symbol_chunk_indices(runtime_idx);
    true
  }

  /// Re-run the runtime-chunk merge proof against the post-lowering consumer set: the
  /// order-introduced consumers from [`OrderWrapState`] plus the merge's own re-scan of every
  /// pre-lowering consumer. Restricted to a sole-consumer host — see
  /// [`RuntimeMergeCascade::SingleConsumerOnly`].
  ///
  /// Esm output only. Other formats, cjs included, keep the standalone/evicted layout. The limit
  /// was added for a `__toCommonJS` demand that `compute_cross_chunk_links` gave every
  /// ESM-exports entry chunk under cjs output, invisible here. That demand no longer exists, but
  /// a fold under cjs output changes runtime placement and needs its own check.
  pub(super) fn fold_runtime_chunk_after_order_lowering(
    &self,
    chunk_graph: &mut ChunkGraph,
    order_state: &OrderWrapState,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) {
    if !matches!(self.options.format, OutputFormat::Esm) {
      return;
    }
    let order_consumers = order_state.runtime_helper_consumer_chunks(&chunk_graph.module_to_chunk);
    self.try_merge_runtime_chunk(
      chunk_graph,
      Some(&order_consumers),
      RuntimeMergeCascade::SingleConsumerOnly,
      used_symbol_refs_builder,
    );
  }

  fn update_chunk_runtime_helpers_after_module_removal(
    &self,
    chunk_graph: &mut ChunkGraph,
    chunk_idx: ChunkIdx,
    removed_module_idx: ModuleIdx,
  ) {
    let mut helpers = chunk_graph.chunk_table[chunk_idx].depended_runtime_helper;
    helpers.remove(self.link_output.metas[removed_module_idx].depended_runtime_helper);
    helpers.insert(
      chunk_graph.chunk_table[chunk_idx]
        .modules
        .iter()
        .fold(RuntimeHelper::default(), |helpers, module_idx| {
          helpers | self.link_output.metas[*module_idx].depended_runtime_helper
        }),
    );
    chunk_graph.chunk_table[chunk_idx].depended_runtime_helper = helpers;
  }

  fn clear_module_symbol_chunk_indices(&mut self, module_idx: ModuleIdx) {
    let Some(local_db) = self.link_output.symbol_db[module_idx].as_mut() else {
      return;
    };
    for symbol_data in &mut local_db.classic_data {
      symbol_data.chunk_idx = None;
    }
  }

  fn live_chunks(&self, chunk_graph: &ChunkGraph) -> Vec<ChunkIdx> {
    chunk_graph
      .chunk_table
      .iter_enumerated()
      .filter_map(|(chunk_idx, _)| chunk_graph.chunk_is_live(chunk_idx).then_some(chunk_idx))
      .collect_vec()
  }

  pub(super) fn renumber_live_chunks(&self, chunk_graph: &mut ChunkGraph) {
    let live_chunks = chunk_graph
      .chunk_table
      .iter_enumerated()
      .filter(|(chunk_idx, _)| chunk_graph.chunk_is_live(*chunk_idx))
      .sorted_by_key(|(chunk_idx, chunk)| (chunk.exec_order, chunk_idx.raw()))
      .map(|(chunk_idx, _)| chunk_idx)
      .collect_vec();

    for (exec_order, chunk_idx) in live_chunks.iter().copied().enumerate() {
      chunk_graph.chunk_table[chunk_idx].exec_order =
        exec_order.try_into().expect("Too many chunks, u32 overflowed.");
    }

    chunk_graph.rebuild_sorted_chunk_idx_vec(true);
  }

  pub(super) fn esm_runtime_helper(&self) -> RuntimeHelper {
    if self.options.profiler_names { RuntimeHelper::Esm } else { RuntimeHelper::EsmMin }
  }
}

fn lower_order_state(
  input: &OrderLoweringInput<'_>,
  output: &mut OrderLoweringOutput<'_>,
  runtime_helper: RuntimeHelper,
  consumer_local_plan: Option<&ConsumerLocalReexportPlan>,
) {
  for module_idx in
    input.plan.modules().sorted_unstable_by_key(|idx| input.modules[*idx].exec_order())
  {
    if !matches!(input.linking[module_idx].wrap_kind(), WrapKind::None) {
      continue;
    }
    let module =
      input.modules[module_idx].as_normal().expect("order wrap only applies to normal modules");
    let wrapper_ref = output
      .symbols
      .create_facade_root_symbol_ref(module_idx, &concat_string!("init_", module.repr_name));
    let runtime_helper = if input.linking[module_idx].uses_esm_async {
      RuntimeHelper::EsmAsync
    } else {
      runtime_helper
    };
    output.state.insert_order_wrapper(module_idx, wrapper_ref, runtime_helper);
    if order_wrapper_is_reexport_transparent(
      &input.linking[module_idx],
      input.asts[module_idx].as_ref(),
      input.keep_names,
    ) {
      output.state.set_reexport_init_transparent(module_idx);
    }
  }

  let Some(consumer_local_plan) = consumer_local_plan else { return };
  apply_consumer_local_reexport_plan(input, output, runtime_helper, consumer_local_plan);

  let reexport_usage = collect_frozen_reexport_usage(input, output.symbols, output.state);
  output.state.set_nested_reexport_records(reexport_usage.nested_records.clone());
  output.state.set_consumed_reexport_facades(reexport_usage.consumed_facades.clone());

  // Real lowering runs once per bundle, so it builds its own reverse index here; the fixpoint
  // projector passes the analysis-owned one instead of rebuilding per round.
  let reverse_static_imports = super::order_analysis::reverse_static_import_index(input.modules);
  populate_order_import_overlays(input, &reexport_usage, output.state, &reverse_static_imports);
  let (root_paths, unused_require_only_namespaces) = reexport_usage.into_consumed_reexport_state();
  output.state.set_consumed_reexport_paths(root_paths);
  output.state.set_unused_require_only_namespaces(unused_require_only_namespaces);
}

/// Mint the per-record [`OrderImportOverlay`]s for the current plan: a wrapper-referencing overlay
/// for a re-export/execution-dependency import of a planned direct target, and a
/// retained-re-export-path overlay for a re-export that itself reaches the plan through a
/// tree-shaken barrel. Split out of [`lower_order_state`] so the emergent-cycle fixpoint projector
/// can populate an identical set of overlays on its probe state — the overlays and the nested
/// re-export records are what let the final metadata pass's `transitive_esm_init_targets` restrict
/// a barrel's hop walk to its retained path, so projection stays byte-faithful to the real
/// registration instead of over-approximating. Reads and writes only the [`OrderWrapState`]; it
/// never mints symbols, so the projector can drive it with each module's namespace ref as a wrapper
/// placeholder.
pub(super) fn populate_order_import_overlays(
  input: &OrderLoweringInput<'_>,
  reexport_usage: &FrozenReexportUsage,
  state: &mut OrderWrapState,
  reverse_static_imports: &oxc_index::IndexVec<ModuleIdx, Vec<ModuleIdx>>,
) {
  // Backward closure of the plan over the reverse static-import index: one walk answers every
  // record's "does this importee's static-import subtree reach a plan member" instead of a
  // per-record DFS.
  let mut reaches_plan = FxHashSet::default();
  super::order_analysis::grow_static_import_backward_closure(
    reverse_static_imports,
    input.plan.modules(),
    &mut reaches_plan,
  );
  for (importer_idx, module) in input.modules.iter_enumerated() {
    let Some(importer) = module.as_normal() else {
      continue;
    };
    if state.is_consumer_local_reexport_route(importer_idx) {
      continue;
    }
    let execution_dependencies = &input.linking[importer_idx].execution_dependencies;
    for (stmt_info_idx, stmt_info) in input.statements[importer_idx].iter_enumerated() {
      for &rec_idx in &stmt_info.import_records {
        if state.is_consumer_local_reexport_record(importer_idx, rec_idx) {
          continue;
        }
        let rec = &importer.import_records[rec_idx];
        let Some(importee_idx) = rec.resolved_module else {
          continue;
        };
        let direct_target_is_planned = input.plan.contains(&importee_idx);
        let retained_reexport_path =
          retained_order_reexport_path(input, reexport_usage, importer_idx, stmt_info_idx, rec_idx);
        if !execution_dependencies.contains(&importee_idx) && retained_reexport_path.is_none() {
          continue;
        }
        let Some(importee) = input.modules[importee_idx].as_normal() else {
          continue;
        };
        if !direct_target_is_planned {
          if let Some(retained_reexport_path) = retained_reexport_path
            && reaches_plan.contains(&importee_idx)
          {
            state.insert_import_overlay(
              OrderImportKey { importer: importer_idx, statement: stmt_info_idx, record: rec_idx },
              OrderImportOverlay::transitive_reexport(retained_reexport_path),
              importer.namespace_object_ref,
              importee.namespace_object_ref,
            );
          }
          continue;
        }
        let Some(init_target) = state.esm_init_target(importee_idx, &input.linking[importee_idx])
        else {
          continue;
        };
        let mut overlay = OrderImportOverlay::from_import_record(
          rec.kind,
          rec.meta,
          init_target.wrapper_ref,
          importer.namespace_object_ref,
          importee.namespace_object_ref,
          input.linking[importee_idx].has_dynamic_exports,
          execution_dependencies.contains(&importee_idx),
          input.code_splitting_disabled,
        );
        if let Some(overlay) = &mut overlay
          && let Some(retained_reexport_path) = retained_reexport_path
        {
          overlay.retained_reexport_path = retained_reexport_path;
          // A retained-path statement is emitted entirely from the shared target resolver. The
          // overlay still owns any namespace/runtime glue, but registering its direct wrapper as
          // well would create a cross-chunk import that finalization never calls — and can pull a
          // carrier-hosting barrel chunk into an unrelated consumer's static closure.
          if !overlay.retained_reexport_path.is_empty() {
            overlay.referenced_symbols.retain(|symbol_ref| *symbol_ref != init_target.wrapper_ref);
          }
        }
        if let Some(overlay) = overlay {
          state.insert_import_overlay(
            OrderImportKey { importer: importer_idx, statement: stmt_info_idx, record: rec_idx },
            overlay,
            importer.namespace_object_ref,
            importee.namespace_object_ref,
          );
        }
      }
    }
  }
}

/// Modules whose `namespace_object_ref` was included solely by `IsRequireUnused` `require()` calls
/// (and transitively by their dead namespace objects). Link-stage tree-shaking keeps those
/// namespace references so unused `require()` still reaches non-consumer-local barrels with
/// unproven initializers, but consumer-local re-export routing must not treat them as live
/// binding demand.
fn collect_unused_require_only_namespaces(
  input: &OrderLoweringInput<'_>,
  symbols: &SymbolRefDb,
) -> FxHashSet<ModuleIdx> {
  let mut unused_require_targets = FxHashSet::default();
  for (importer_idx, module) in input.modules.iter_enumerated() {
    let importer_meta = &input.linking[importer_idx];
    if !importer_meta.is_included {
      continue;
    }
    let Some(importer) = module.as_normal() else {
      continue;
    };
    for (stmt_idx, stmt_info) in input.statements[importer_idx].iter_enumerated() {
      if !importer_meta.stmt_info_included.has_bit(stmt_idx) {
        continue;
      }
      for &rec_idx in &stmt_info.import_records {
        let rec = &importer.import_records[rec_idx];
        if rec.kind == ImportKind::Require
          && rec.meta.contains(ImportRecordMeta::IsRequireUnused)
          && let Some(target_idx) = rec.resolved_module
        {
          let target_meta = &input.linking[target_idx];
          if target_meta.is_included
            && target_meta.namespace_included
            && matches!(target_meta.wrap_kind(), WrapKind::Esm)
          {
            unused_require_targets.insert(target_idx);
          }
        }
      }
    }
  }
  if unused_require_targets.is_empty() {
    return unused_require_targets;
  }

  let namespace_owner = |sym: SymbolRef| -> Option<ModuleIdx> {
    let canonical = symbols.canonical_ref_for(sym);
    input.modules[canonical.owner]
      .as_normal()
      .is_some_and(|m| m.namespace_object_ref == canonical)
      .then_some(canonical.owner)
  };

  let mut ns_deps: FxHashMap<ModuleIdx, Vec<ModuleIdx>> = FxHashMap::default();
  let mut observed = FxHashSet::default();
  let mut stmt_unused_req_counts: FxHashMap<ModuleIdx, usize> = FxHashMap::default();
  let mut stmt_ns_ref_counts: FxHashMap<ModuleIdx, usize> = FxHashMap::default();

  for (importer_idx, module) in input.modules.iter_enumerated() {
    let importer_meta = &input.linking[importer_idx];
    if !importer_meta.is_included {
      continue;
    }
    let Some(importer) = module.as_normal() else {
      continue;
    };
    if importer_meta.namespace_included
      && (importer_meta.module_namespace_included_reason != ModuleNamespaceIncludedReason::Unknown
        || importer_meta.dynamic_defer_target
        || importer_meta
          .deferred_namespace_stmt_info
          .is_some_and(|s| importer_meta.stmt_info_included.has_bit(s))
        || importer.meta.has_eval())
    {
      observed.insert(importer_idx);
    }
    for &(sym, _) in &importer_meta.referenced_symbols_by_entry_point_chunk {
      if let Some(owner) = namespace_owner(sym) {
        observed.insert(owner);
      }
    }
    for (stmt_idx, stmt_info) in input.statements[importer_idx].iter_enumerated() {
      if !importer_meta.stmt_info_included.has_bit(stmt_idx) {
        continue;
      }
      if stmt_idx == StmtInfos::NAMESPACE_STMT_IDX {
        for reference in &stmt_info.referenced_symbols {
          let sym = match reference {
            SymbolOrMemberExprRef::Symbol(sym) => Some(*sym),
            SymbolOrMemberExprRef::MemberExpr(member) => member
              .resolution(&importer_meta.resolved_member_expr_refs)
              .map_or(Some(member.object_ref), |res| res.resolved),
          };
          if let Some(owner) = sym.and_then(namespace_owner)
            && owner != importer_idx
          {
            ns_deps.entry(importer_idx).or_default().push(owner);
          }
        }
        continue;
      }
      stmt_unused_req_counts.clear();
      stmt_ns_ref_counts.clear();
      for &rec_idx in &stmt_info.import_records {
        let rec = &importer.import_records[rec_idx];
        if rec.kind == ImportKind::Require
          && rec.meta.contains(ImportRecordMeta::IsRequireUnused)
          && let Some(target_idx) = rec.resolved_module
          && matches!(input.linking[target_idx].wrap_kind(), WrapKind::Esm)
        {
          *stmt_unused_req_counts.entry(target_idx).or_default() += 1;
        }
      }
      for reference in &stmt_info.referenced_symbols {
        let sym = match reference {
          SymbolOrMemberExprRef::Symbol(sym) => Some(*sym),
          SymbolOrMemberExprRef::MemberExpr(member) => member
            .resolution(&importer_meta.resolved_member_expr_refs)
            .map_or(Some(member.object_ref), |res| res.resolved),
        };
        if let Some(owner) = sym.and_then(namespace_owner) {
          *stmt_ns_ref_counts.entry(owner).or_default() += 1;
        }
      }
      for (owner, ref_count) in &stmt_ns_ref_counts {
        if *ref_count > stmt_unused_req_counts.get(owner).copied().unwrap_or(0) {
          observed.insert(*owner);
        }
      }
    }
  }

  let mut observe_stack: Vec<ModuleIdx> = observed.iter().copied().collect();
  while let Some(module_idx) = observe_stack.pop() {
    if let Some(deps) = ns_deps.get(&module_idx) {
      for &dep in deps {
        if observed.insert(dep) {
          observe_stack.push(dep);
        }
      }
    }
  }

  let mut unused_only = FxHashSet::default();
  let mut reach_stack: Vec<ModuleIdx> = unused_require_targets.into_iter().collect();
  while let Some(module_idx) = reach_stack.pop() {
    if observed.contains(&module_idx) {
      continue;
    }
    let meta = &input.linking[module_idx];
    if meta.is_included
      && meta.namespace_included
      && matches!(meta.wrap_kind(), WrapKind::Esm)
      && unused_only.insert(module_idx)
      && let Some(deps) = ns_deps.get(&module_idx)
    {
      reach_stack.extend(deps.iter().copied());
    }
  }
  unused_only
}

fn collect_genuinely_used_symbols(
  input: &OrderLoweringInput<'_>,
  symbols: &SymbolRefDb,
  unused_require_only: &FxHashSet<ModuleIdx>,
) -> FxHashSet<SymbolRef> {
  let mut used = FxHashSet::default();
  let mut insert_sym = |sym: SymbolRef| {
    used.insert(sym);
    used.insert(symbols.canonical_ref_for(sym));
  };
  for (module_idx, module) in input.modules.iter_enumerated() {
    let meta = &input.linking[module_idx];
    if !meta.is_included {
      continue;
    }
    for &(sym, _) in &meta.referenced_symbols_by_entry_point_chunk {
      insert_sym(sym);
    }
    for &sym in &meta.included_commonjs_export_symbol {
      insert_sym(sym);
    }
    let Some(normal) = module.as_normal() else {
      continue;
    };
    if normal.meta.has_eval() {
      for &sym in normal.named_imports.keys() {
        insert_sym(sym);
      }
    }
    for (stmt_idx, stmt_info) in input.statements[module_idx].iter_enumerated() {
      if !meta.stmt_info_included.has_bit(stmt_idx) {
        continue;
      }
      if stmt_idx == StmtInfos::NAMESPACE_STMT_IDX && unused_require_only.contains(&module_idx) {
        continue;
      }
      for reference in &stmt_info.referenced_symbols {
        match reference {
          SymbolOrMemberExprRef::Symbol(sym) => insert_sym(*sym),
          SymbolOrMemberExprRef::MemberExpr(member) => {
            if let Some(resolution) = member.resolution(&meta.resolved_member_expr_refs) {
              if let Some(resolved) = resolution.resolved {
                insert_sym(resolved);
              }
              for &dep in &resolution.depended_refs {
                insert_sym(dep);
              }
            } else {
              insert_sym(member.object_ref);
            }
          }
        }
      }
    }
  }
  used
}

pub(super) fn collect_frozen_reexport_usage(
  input: &OrderLoweringInput<'_>,
  symbols: &SymbolRefDb,
  state: &OrderWrapState,
) -> FrozenReexportUsage {
  let unused_require_only_namespaces = collect_unused_require_only_namespaces(input, symbols);
  let genuinely_used_symbols = (!unused_require_only_namespaces.is_empty())
    .then(|| collect_genuinely_used_symbols(input, symbols, &unused_require_only_namespaces));
  let symbol_is_used = |symbol_ref: &SymbolRef| {
    input.used_symbol_refs_builder.contains(symbol_ref)
      && genuinely_used_symbols.as_ref().is_none_or(|used| used.contains(symbol_ref))
  };

  let mut consumed_facades = FxHashSet::default();
  for (used_ref, chain) in input.export_chains {
    if symbol_is_used(used_ref) {
      consumed_facades.extend(chain.iter().copied());
    }
  }

  // A namespace-keyed path (recorded for a whole consumed namespace by
  // `record_namespace_consumed_star_reexport_paths`, or a member read resolving to a
  // namespace-valued binding) is consumed exactly when that namespace object is materialized:
  // an included namespace retains every non-ambiguous export, so its star chains are
  // execution-relevant; symbol-level usedness would conflate routes (a leaf used through a
  // direct import elsewhere must not retain a barrel path nobody consumes).
  let symbol_is_consumed = |imported_as_ref: SymbolRef, root: (ModuleIdx, ImportRecordIdx)| {
    let key_is_namespace = input.modules[imported_as_ref.owner]
      .as_normal()
      .is_some_and(|module| module.namespace_object_ref == imported_as_ref);
    if key_is_namespace {
      // `namespace_included` here is the provisional pre-wrap value: `finalize_chunk_plan` runs
      // `finalized_module_namespace_ref_usage` before order analysis/lowering and re-runs it
      // only after. The skew is safe — the post-wrap refinement can only ADD namespaces
      // demanded by import overlays (`requires_namespace`: `export *` of a dynamic-exports
      // importee, `require` interop, splitting-disabled dynamic import), and those routes
      // discharge their breadth at runtime through `__reExport`/`__toCommonJS` glue rather
      // than statically routed init forwarding. An opaque `import * as` consumer — the demand
      // this gate exists for — is a link-time fact the provisional pass already observes.
      input.linking[imported_as_ref.owner].namespace_included
        && !unused_require_only_namespaces.contains(&imported_as_ref.owner)
    } else {
      symbol_is_used(&imported_as_ref)
        || consumed_facades.contains(&imported_as_ref)
        // An inlined constant read keeps no binding, but it still runs its declaring module.
        || input.kept_inlined_constant_reads.contains(&imported_as_ref)
        || input.linking[root.0]
          .referenced_symbols_by_entry_point_chunk
          .iter()
          .any(|(symbol_ref, _)| *symbol_ref == imported_as_ref)
    }
  };

  let mut root_paths = FxHashMap::<(ModuleIdx, ImportRecordIdx), ConsumedReexportPath>::default();
  let mut retain_path = |path: &[(ModuleIdx, ImportRecordIdx)],
                         namespace_target: Option<ModuleIdx>,
                         root: (ModuleIdx, ImportRecordIdx)| {
    let entry = root_paths.entry(root).or_default();
    entry.records.extend(path.iter().copied());
    if let Some(ns_target) = namespace_target {
      entry.namespace_targets.push(ns_target);
    }
    // An ancestor's excluded-hop traversal stops at the first init-owning barrel it meets and
    // delegates the rest of the chain to that barrel's own `init_*`
    // (`collect_order_wrap_esm_init_targets` pushes the owning wrapper without descending).
    // That delegation is only sound if the owning barrel itself carries the remainder as
    // retained evidence, so record each such suffix as that barrel's own root — otherwise its
    // interior hop forwards nothing and the chain's pure leaf is never initialized.
    for (position, record) in path.iter().copied().enumerate().skip(1) {
      if record_owns_reexport_init(input, state, record.0, record.1) {
        let suffix = root_paths.entry(record).or_default();
        suffix.records.extend(path[position..].iter().copied());
        if let Some(ns_target) = namespace_target {
          suffix.namespace_targets.push(ns_target);
        }
      }
    }
  };
  for (imported_as_ref, paths) in input.star_reexport_records_by_imported_symbol {
    for path in paths {
      let Some(root) = path.records.first().copied() else {
        continue;
      };
      if symbol_is_consumed(*imported_as_ref, root) {
        retain_path(&path.records, path.namespace_target, root);
      }
    }
  }
  // A member-read path is consumed only while the statement that reads through the namespace is
  // included: the resolved leaf being used elsewhere (a direct import in another module) is no
  // evidence that this reader's forwarding hops execute.
  for member_read in input.member_read_star_reexport_paths {
    let Some(root) = member_read.path.first().copied() else {
      continue;
    };
    let (reader_module, reader_stmt) = member_read.reader;
    if input.linking[reader_module].stmt_info_included.has_bit(reader_stmt)
      && symbol_is_consumed(member_read.resolved, root)
    {
      retain_path(&member_read.path, member_read.namespace_target, root);
    }
  }

  let mut nested_records = FxHashSet::default();
  for (root, path) in &mut root_paths {
    path
      .records
      .sort_unstable_by_key(|(module_idx, rec_idx)| (module_idx.index(), rec_idx.index()));
    path.records.dedup();
    path.namespace_targets.sort_unstable_by_key(|module_idx| module_idx.index());
    path.namespace_targets.dedup();
    // A record is "nested" only when a wrapped ancestor barrel's traversal walks *through* its
    // importer to reach a deeper wrapped target, so the ancestor already owns that init and the
    // interior record must stay silent. That traversal stops at the first non-transparent wrapped
    // barrel it meets, delegating the rest of the chain to that barrel's own `init_*`. A
    // transparent order wrapper remains a waypoint instead: making it own the hop would let an
    // unrelated consumer of the shared barrel initialize retained leaves too early.
    nested_records.extend(path.records.iter().copied().filter(|record| record != root).filter(
      |(module_idx, rec_idx)| !record_owns_reexport_init(input, state, *module_idx, *rec_idx),
    ));
  }

  FrozenReexportUsage {
    root_paths,
    nested_records,
    consumed_facades,
    unused_require_only_namespaces,
  }
}

/// A mixed module owns its local body but delegates eligible re-export records to consumers.
/// Transparent wrappers delegate every retained forwarding hop.
fn record_owns_reexport_init(
  input: &OrderLoweringInput<'_>,
  state: &OrderWrapState,
  module_idx: ModuleIdx,
  rec_idx: ImportRecordIdx,
) -> bool {
  (matches!(input.linking[module_idx].wrap_kind(), WrapKind::Esm)
    || input.plan.contains(&module_idx))
    && !state.reexport_init_is_transparent(module_idx)
    && !state.is_consumer_local_reexport_record(module_idx, rec_idx)
}

fn retained_order_reexport_path(
  input: &OrderLoweringInput<'_>,
  reexport_usage: &FrozenReexportUsage,
  importer_idx: ModuleIdx,
  stmt_info_idx: StmtInfoIdx,
  rec_idx: ImportRecordIdx,
) -> Option<Vec<(ModuleIdx, ImportRecordIdx)>> {
  let importer = input.modules[importer_idx].as_normal()?;
  let rec = &importer.import_records[rec_idx];
  if !rec.meta.intersects(ImportRecordMeta::IsExportStar | ImportRecordMeta::IsReExportOnly) {
    return None;
  }
  let meta = &input.linking[importer_idx];
  if let Some(path) = reexport_usage.root_paths.get(&(importer_idx, rec_idx)) {
    return Some(path.records.clone());
  }
  if reexport_usage.nested_records.contains(&(importer_idx, rec_idx)) {
    return None;
  }
  if meta.stmt_info_included.has_bit(stmt_info_idx) {
    return Some(vec![]);
  }
  if rec.meta.contains(ImportRecordMeta::IsExportStar)
    && meta.namespace_included
    && rec
      .resolved_module
      .is_some_and(|importee_idx| input.linking[importee_idx].has_dynamic_exports)
  {
    return Some(vec![]);
  }

  let facade_is_retained = |facade_ref: SymbolRef| {
    input.used_symbol_refs_builder.contains(&facade_ref)
      || reexport_usage.consumed_facades.contains(&facade_ref)
  };
  (importer
    .named_imports
    .iter()
    .any(|(facade_ref, import)| import.record_idx == rec_idx && facade_is_retained(*facade_ref))
    || input.statements[importer_idx][stmt_info_idx]
      .declared_symbols
      .iter()
      .any(|declared| facade_is_retained(declared.inner())))
  .then_some(vec![])
}
