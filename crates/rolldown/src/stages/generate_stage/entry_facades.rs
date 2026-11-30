use std::collections::VecDeque;

use oxc_index::IndexVec;

use super::{
  GenerateStage,
  chunk_ext::{ChunkCreationReason, ChunkDebugExt},
  compute_cross_chunk_links::CrossChunkLinkState,
  order_wrap_state::OrderWrapState,
};
use crate::chunk_graph::ChunkGraph;
use rolldown_common::{
  Chunk, ChunkIdx, ChunkKind, ChunkMeta, ChunkReasonType, ExportsKind, ModuleIdx, OutputFormat,
  PostChunkOptimizationOperation, PreserveEntrySignatures, UsedSymbolRefsView,
};
use rustc_hash::FxHashSet;

impl GenerateStage<'_> {
  /// Folds each empty emitted-entry facade with the automatic common chunk that holds its entry
  /// module when the derived cross-chunk links prove the fold is safe:
  /// - No other entry module, eliminated facade namespace, deferred module, or order-wrapped module
  ///   shares the common chunk, and the common chunk is not a manual `codeSplitting` group.
  /// - No other chunk dynamically imports the common chunk directly.
  /// - Every symbol that another chunk statically imports from the common chunk is a canonical
  ///   public export of the entry module, so the merged entry chunk exposes no extra internal
  ///   exports (preserving strict signatures and `import()` namespaces).
  /// - If the entry module is wrapped or CommonJS, no other chunk statically imports the common
  ///   chunk at all, so merging cannot cause early top-level evaluation or collide with CJS
  ///   `module.exports`.
  /// - Contracting the facade edge does not close a static chunk cycle.
  ///
  /// Running this after `compute_final_chunk_links` (instead of predicting imports during
  /// `ChunkOptimizer`) reflects actual tree shaking, constant inlining, `preserveEntrySignatures`,
  /// and runtime placement. See `internal-docs/code-splitting/implementation.md`.
  pub(super) fn fold_emitted_entry_facades(
    &self,
    chunk_graph: &mut ChunkGraph,
    state: &CrossChunkLinkState,
    order_state: &OrderWrapState,
  ) -> bool {
    if self.options.preserve_modules
      || self.options.code_splitting.is_disabled()
      || self.options.is_strict_execution_order_enabled()
      || !self.options.experimental.is_merge_common_chunks_enabled()
      || self.link_output.metas.iter().any(|meta| meta.is_tla_or_contains_tla_dependency)
    {
      return false;
    }

    let import_defer = self.options.experimental.is_import_defer_enabled();
    let mut static_importees = None;
    let mut absorbed_targets = FxHashSet::default();
    let mut merges: Vec<(ChunkIdx, ChunkIdx)> = vec![];

    for (facade_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      let ChunkKind::EntryPoint { meta, module } = chunk.kind else {
        continue;
      };
      if !meta.contains(ChunkMeta::EmittedChunk)
        || meta.contains(ChunkMeta::UserDefinedEntry)
        || !chunk.modules.is_empty()
        || !chunk_graph.chunk_is_live(facade_idx)
      {
        continue;
      }
      let Some(target_chunk_idx) = chunk_graph.module_to_chunk[module] else {
        continue;
      };
      if target_chunk_idx == facade_idx
        || absorbed_targets.contains(&target_chunk_idx)
        || !chunk_graph.chunk_is_live(target_chunk_idx)
      {
        continue;
      }
      let target_chunk = &chunk_graph.chunk_table[target_chunk_idx];
      if !matches!(target_chunk.kind, ChunkKind::Common)
        || matches!(
          target_chunk.chunk_reason_type.as_ref(),
          ChunkReasonType::ManualCodeSplitting { .. }
        )
      {
        continue;
      }
      if target_chunk.modules.iter().any(|&m| {
        (m != module && self.link_output.entries.contains_key(&m))
          || order_state.has_order_wrapper(m)
          || (import_defer && self.link_output.metas[m].wrapped_by_import_defer)
      }) || chunk_graph
        .common_chunk_exported_facade_chunk_namespace
        .contains_key(&target_chunk_idx)
      {
        continue;
      }
      // Keep the facade when another live entry chunk targets the same module (e.g. duplicate emitFile).
      if chunk_graph.chunk_table.iter_enumerated().any(|(idx, c)| {
        idx != facade_idx && chunk_graph.chunk_is_live(idx) && c.entry_module_idx() == Some(module)
      }) {
        continue;
      }
      if state
        .index_cross_chunk_dynamic_imports
        .iter()
        .any(|targets| targets.contains(&target_chunk_idx))
      {
        continue;
      }

      let entry_meta = &self.link_output.metas[module];
      let Some(entry_module) = self.link_output.module_table[module].as_normal() else {
        continue;
      };
      let entry_runs_on_load_only_via_facade =
        !entry_meta.wrap_kind().is_none() || entry_module.exports_kind.is_commonjs();

      let public_symbols: FxHashSet<_> = entry_meta
        .canonical_exports(false)
        .map(|(_, export)| self.link_output.symbol_db.canonical_ref_for(export.symbol_ref))
        .collect();

      let mut safe = true;
      for (other_chunk_idx, other_chunk) in chunk_graph.chunk_table.iter_enumerated() {
        if other_chunk_idx == facade_idx
          || other_chunk_idx == target_chunk_idx
          || !chunk_graph.chunk_is_live(other_chunk_idx)
        {
          continue;
        }
        let link_items = state.imports_from_chunk(other_chunk_idx, target_chunk_idx);
        let pre_items = other_chunk.imports_from_other_chunks.get(&target_chunk_idx);
        if link_items.is_none() && pre_items.is_none() {
          continue;
        }
        if entry_runs_on_load_only_via_facade {
          safe = false;
          break;
        }
        let all_public =
          link_items.into_iter().flatten().chain(pre_items.into_iter().flatten()).all(|item| {
            let canonical = self.link_output.symbol_db.canonical_ref_for(item.import_ref);
            public_symbols.contains(&canonical)
          });
        if !all_public {
          safe = false;
          break;
        }
      }
      if !safe {
        continue;
      }

      let static_importees =
        static_importees.get_or_insert_with(|| state.static_importee_table(chunk_graph));
      if can_reach_chunk(
        static_importees,
        static_importees[facade_idx].iter().copied().filter(|&c| c != target_chunk_idx),
        target_chunk_idx,
      ) {
        continue;
      }

      // Contract `target_chunk_idx` into `facade_idx` in `static_importees` so subsequent
      // candidates in this pass check acyclicity against the updated graph.
      let target_out = std::mem::take(&mut static_importees[target_chunk_idx]);
      static_importees[facade_idx].remove(&target_chunk_idx);
      for dep in target_out {
        if dep != facade_idx && dep != target_chunk_idx {
          static_importees[facade_idx].insert(dep);
        }
      }
      for (chunk_idx, deps) in static_importees.iter_mut_enumerated() {
        if deps.remove(&target_chunk_idx) && chunk_idx != facade_idx {
          deps.insert(facade_idx);
        }
      }

      absorbed_targets.insert(target_chunk_idx);
      merges.push((target_chunk_idx, facade_idx));
    }

    if merges.is_empty() {
      return false;
    }

    for (from_chunk_idx, to_chunk_idx) in merges {
      let from_chunk = &mut chunk_graph.chunk_table[from_chunk_idx];
      let from_modules = std::mem::take(&mut from_chunk.modules);
      let from_debug_info = std::mem::take(&mut from_chunk.debug_info);
      let from_runtime_helper = std::mem::take(&mut from_chunk.depended_runtime_helper);
      let from_imports = std::mem::take(&mut from_chunk.imports_from_other_chunks);
      for &module_idx in &from_modules {
        chunk_graph.module_to_chunk[module_idx] = Some(to_chunk_idx);
      }
      let to_chunk = &mut chunk_graph.chunk_table[to_chunk_idx];
      to_chunk.modules.extend(from_modules);
      to_chunk.debug_info.extend(from_debug_info);
      to_chunk.depended_runtime_helper.insert(from_runtime_helper);
      for (importee_idx, items) in from_imports {
        if importee_idx != to_chunk_idx && importee_idx != from_chunk_idx {
          to_chunk.imports_from_other_chunks.entry(importee_idx).or_default().extend(items);
        }
      }
      to_chunk.imports_from_other_chunks.shift_remove(&from_chunk_idx);
      chunk_graph
        .post_chunk_optimization_operations
        .insert(from_chunk_idx, PostChunkOptimizationOperation::Removed);

      for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_mut_enumerated() {
        if let Some(items) = chunk.imports_from_other_chunks.shift_remove(&from_chunk_idx)
          && chunk_idx != to_chunk_idx
        {
          chunk.imports_from_other_chunks.entry(to_chunk_idx).or_default().extend(items);
        }
      }
      for entry_chunk_idx in chunk_graph.entry_module_to_entry_chunk.values_mut() {
        if *entry_chunk_idx == from_chunk_idx {
          *entry_chunk_idx = to_chunk_idx;
        }
      }
      if let Some(modules) =
        chunk_graph.common_chunk_preserve_export_names_modules.remove(&from_chunk_idx)
      {
        chunk_graph
          .common_chunk_preserve_export_names_modules
          .entry(to_chunk_idx)
          .or_default()
          .extend(modules);
      }
    }

    true
  }

  /// Gives a facade to each user-defined or emitted entry chunk that exports more than the public
  /// exports of its entry module, when one of these is true:
  /// - The entry keeps a strict signature.
  /// - The entry module is in a deferred closure (`import defer`). The chunk runs the entry module
  ///   when it loads. Another chunk that imports the chunk for a deferred access (`init_x`,
  ///   `x_deferred`) must not evaluate the module. After the split, only the facade runs the
  ///   module, and the old chunk keeps the code with no evaluation at load.
  pub(super) fn preserve_strict_entry_signatures(
    &self,
    chunk_graph: &mut ChunkGraph,
    used: UsedSymbolRefsView<'_>,
    state: &CrossChunkLinkState,
  ) -> bool {
    if self.options.preserve_modules || self.options.code_splitting.is_disabled() {
      return false;
    }
    let import_defer = self.options.experimental.is_import_defer_enabled();
    let candidates: Vec<_> = chunk_graph
      .chunk_table
      .iter_enumerated()
      .filter_map(|(chunk_idx, chunk)| {
        let ChunkKind::EntryPoint { module, meta, .. } = chunk.kind else { return None };
        if chunk.modules.is_empty()
          || !meta.intersects(ChunkMeta::UserDefinedEntry | ChunkMeta::EmittedChunk)
          || !(matches!(chunk.preserve_entry_signature, Some(PreserveEntrySignatures::Strict))
            || (import_defer && self.link_output.metas[module].wrapped_by_import_defer))
        {
          return None;
        }
        self.chunk_exports_internal_symbols(chunk_idx, module, used, state).then_some(chunk_idx)
      })
      .collect();
    let changed = !candidates.is_empty();
    for chunk_idx in candidates {
      self.create_entry_facade(chunk_graph, chunk_idx);
    }
    changed
  }

  /// Whether the entry chunk `chunk_idx` exports a live symbol that is not a canonical public
  /// export of its entry module `module`. Such a symbol gives the namespace of the chunk file a key
  /// that the namespace of the entry module does not have. The derived exports include generated
  /// bindings, namespace objects and import bindings that other chunks read.
  pub(super) fn chunk_exports_internal_symbols(
    &self,
    chunk_idx: ChunkIdx,
    module: ModuleIdx,
    used: UsedSymbolRefsView<'_>,
    state: &CrossChunkLinkState,
  ) -> bool {
    let exported_symbols = &state.index_chunk_exported_symbols[chunk_idx];
    // Predefined names come only from this entry's public exports.
    if exported_symbols.values().all(|names| !names.is_empty()) {
      return false;
    }
    let entry_meta = &self.link_output.metas[module];
    let public_symbols: FxHashSet<_> = entry_meta
      .canonical_exports(false)
      .map(|(_, export)| self.link_output.symbol_db.canonical_ref_for(export.symbol_ref))
      .collect();
    let entry = self.link_output.module_table[module].as_normal().unwrap();
    exported_symbols.keys().any(|symbol_ref| {
      let canonical = self.link_output.symbol_db.canonical_ref_for(*symbol_ref);
      if public_symbols.contains(&canonical) {
        return false;
      }
      // A CJS entry's own symbols are served by its public module.exports value.
      if !matches!(self.options.format, OutputFormat::Esm)
        && !matches!(entry.exports_kind, ExportsKind::Esm)
        && canonical.owner == module
      {
        return false;
      }
      self.cross_chunk_symbol_is_live(used, &state.order_live_symbols, canonical)
    })
  }

  pub(super) fn create_entry_facade(
    &self,
    chunk_graph: &mut ChunkGraph,
    chunk_idx: ChunkIdx,
  ) -> bool {
    let chunk = &mut chunk_graph.chunk_table[chunk_idx];
    let ChunkKind::EntryPoint { module, meta, .. } = chunk.kind else { return false };
    if chunk.modules.is_empty() {
      return false;
    }
    let mut facade = Chunk::new(
      chunk.name.take(),
      chunk.file_name.take(),
      chunk.bits.clone(),
      vec![],
      std::mem::replace(&mut chunk.kind, ChunkKind::Common),
      chunk.input_base.clone(),
      chunk.preserve_entry_signature.take(),
    );
    chunk.add_creation_reason(
      ChunkCreationReason::CommonChunk { bits: &facade.bits, link_output: self.link_output },
      self.options,
    );
    facade.add_creation_reason(
      ChunkCreationReason::Entry {
        is_user_defined_entry: meta.contains(ChunkMeta::UserDefinedEntry),
        entry_module_id: self.link_output.module_table[module].stable_id(),
        name: self
          .link_output
          .entries
          .get(&module)
          .and_then(|entries| entries.first())
          .and_then(|entry| entry.name.as_ref()),
      },
      self.options,
    );
    let facade_idx = chunk_graph.add_chunk(facade);
    if chunk_graph.module_to_chunk[module] == Some(chunk_idx)
      && self.link_output.module_table[module].as_normal().unwrap().exports_kind.is_commonjs()
      && self.link_output.metas[module].wrap_kind().is_none()
    {
      // An unwrapped CJS entry writes directly to this file's module.exports.
      chunk_graph.chunk_table[chunk_idx].modules.retain(|module_idx| *module_idx != module);
      chunk_graph.add_module_to_chunk(
        module,
        facade_idx,
        self.link_output.metas[module].depended_runtime_helper,
      );
    }
    if chunk_graph.entry_module_to_entry_chunk.get(&module) == Some(&chunk_idx) {
      chunk_graph.entry_module_to_entry_chunk.insert(module, facade_idx);
    }
    if let Some(reference_ids) = chunk_graph.chunk_idx_to_reference_ids.remove(&chunk_idx) {
      chunk_graph.chunk_idx_to_reference_ids.insert(facade_idx, reference_ids);
    }
    true
  }
}

fn can_reach_chunk(
  edges: &IndexVec<ChunkIdx, FxHashSet<ChunkIdx>>,
  starts: impl IntoIterator<Item = ChunkIdx>,
  target: ChunkIdx,
) -> bool {
  let mut visited = FxHashSet::default();
  let mut queue = VecDeque::new();
  for start in starts {
    if start == target {
      return true;
    }
    if visited.insert(start) {
      queue.push_back(start);
    }
  }
  while let Some(current) = queue.pop_front() {
    for &next in &edges[current] {
      if next == target {
        return true;
      }
      if visited.insert(next) {
        queue.push_back(next);
      }
    }
  }
  false
}
