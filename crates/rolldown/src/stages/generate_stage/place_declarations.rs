use rolldown_common::{ChunkIdx, ImportKind, Module, ModuleIdx, ModuleType, WrapKind};
use rustc_hash::FxHashSet;

use crate::chunk_graph::ChunkGraph;

use super::{GenerateStage, order_wrap_state::OrderWrapState};

/// The new order of the modules of each chunk that `GenerateStage::plan_declarations` changes.
pub type DeclarationPlacements = Vec<(ChunkIdx, Vec<ModuleIdx>)>;

impl GenerateStage<'_> {
  /// Puts the declarations that a module can use too early before the first module of the chunk
  /// that runs code at its place.
  ///
  /// The code of a wrapped module has only declarations (`var init_x = ...`, `var x_exports = ...`),
  /// so the move does not change when a module evaluates. A module with no wrapper does not move,
  /// except a JSON module, whose code has only data (`unwrap_json_module`).
  ///
  /// Three kinds of modules move:
  /// - A module that such an earlier module can reach through an import cycle
  ///   (`LinkStageOutput::reachable_since`). See
  ///   internal-docs/linking/module-execution-order/implementation.md.
  /// - A module with an order wrapper in a build without `strictExecutionOrder`. An earlier module
  ///   awaits its `import()` in the same chunk (`plan_grouped_dynamic_imports`).
  /// - A target of `import.defer()` with its static closure (`dynamic_defer_targets`).
  ///
  /// A module that its chunk runs at load (`ChunkGraph::deferred_modules_run_at_load`) also has its
  /// init call. It moves, but its init call stays at its place: the last module before it that
  /// keeps its place runs the call at the end of its code (`ChunkGraph::run_at_load_anchors`).
  ///
  /// Call it before `finalize_modules`, which renders the init calls of the anchors. Call
  /// `place_declarations` after `finalize_modules`: the order analyses and the finalizers read the
  /// order of a chunk as the order of execution.
  pub fn plan_declarations(
    &self,
    chunk_graph: &mut ChunkGraph,
    order_state: &OrderWrapState,
  ) -> DeclarationPlacements {
    let mut placements = vec![];
    let module_table = &self.link_output.module_table;
    let metas = &self.link_output.metas;
    let runtime_idx = self.link_output.runtime.id();
    let moves_order_wrappers = !self.options.is_strict_execution_order_enabled();
    let has_only_declarations = |module_idx: ModuleIdx| {
      let Module::Normal(module) = &module_table[module_idx] else { return false };
      let meta = &metas[module_idx];
      matches!(meta.wrap_kind(), WrapKind::Cjs)
        || order_state.esm_init_target(module_idx, meta).is_some()
        || matches!(module.module_type, ModuleType::Json)
    };
    let dynamic_defer_targets = self.dynamic_defer_targets(chunk_graph);
    let ChunkGraph { chunk_table, deferred_modules_run_at_load, run_at_load_anchors, .. } =
      chunk_graph;
    for (chunk_idx, chunk) in chunk_table.iter_enumerated() {
      if self.inline_state.is_record(chunk_idx) {
        continue;
      }
      let mut kept = Vec::with_capacity(chunk.modules.len());
      let mut moved = vec![];
      // The index in `kept` of the first module that runs code at its place, and the highest
      // `exec_order` of these modules.
      let mut running = None;
      for &idx in &chunk.modules {
        let only_declares = has_only_declarations(idx);
        let runs_at_load = deferred_modules_run_at_load.contains(&idx);
        if let Some((_, last_order)) = running
          && only_declares
          && (self.link_output.reachable_since[idx] <= last_order
            || (moves_order_wrappers && order_state.has_order_wrapper(idx))
            || dynamic_defer_targets.contains(&idx))
        {
          moved.push(idx);
          if runs_at_load && let Some(&anchor) = kept.last() {
            run_at_load_anchors.insert(idx, anchor);
          }
        } else {
          kept.push(idx);
        }
        if idx != runtime_idx && (!only_declares || runs_at_load) {
          let (first, last_order) = running.unwrap_or((kept.len() - 1, 0));
          running = Some((first, last_order.max(module_table[idx].exec_order())));
        }
      }
      if let Some((first, _)) = running
        && !moved.is_empty()
      {
        kept.splice(first..first, moved);
        placements.push((chunk_idx, kept));
      }
    }
    placements
  }

  /// The targets of `import.defer()` in the chunk of the call, with their static closures in that
  /// chunk.
  ///
  /// The call reads `x_deferred` when it runs (`rewrite_dynamic_import_of_defer_target`), and an
  /// earlier module can call a hoisted function that contains it. A callback can also read the
  /// namespace before the code of the chunk ends, for example during a top-level await pause.
  /// See internal-docs/import-defer/implementation.md ("Declarations before the first call").
  fn dynamic_defer_targets(&self, chunk_graph: &ChunkGraph) -> FxHashSet<ModuleIdx> {
    let mut targets = FxHashSet::default();
    if !self.options.experimental.is_import_defer_enabled() {
      return targets;
    }
    let module_table = &self.link_output.module_table;
    let module_to_chunk = &chunk_graph.module_to_chunk;
    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      let mut stack = chunk
        .modules
        .iter()
        .filter_map(|&importer_idx| module_table[importer_idx].as_normal())
        .flat_map(|importer| &importer.import_records)
        .filter(|rec| rec.is_defer_phase() && rec.kind == ImportKind::DynamicImport)
        .filter_map(|rec| rec.resolved_module)
        .filter(|&target| self.link_output.metas[target].dynamic_defer_target)
        .collect::<Vec<_>>();
      while let Some(module_idx) = stack.pop() {
        if module_to_chunk[module_idx] != Some(chunk_idx) || !targets.insert(module_idx) {
          continue;
        }
        let Module::Normal(module) = &module_table[module_idx] else { continue };
        stack.extend(
          module
            .import_records
            .iter()
            .filter(|rec| rec.kind.is_static())
            .filter_map(|rec| rec.resolved_module),
        );
      }
    }
    targets
  }

  /// Applies the plan of `plan_declarations`. Call it after `finalize_modules`.
  pub fn place_declarations(chunk_graph: &mut ChunkGraph, placements: DeclarationPlacements) {
    for (chunk_idx, modules) in placements {
      chunk_graph.chunk_table[chunk_idx].modules = modules;
    }
  }
}
