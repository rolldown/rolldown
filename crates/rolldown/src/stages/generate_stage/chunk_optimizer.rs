use std::collections::{VecDeque, hash_map::Entry};

use arcstr::ArcStr;
use itertools::Itertools;
use oxc::ast::{Comment, ast::Statement};
use oxc_index::{IndexVec, index_vec};
use rolldown_common::StmtInfoMeta;
use rolldown_common::{
  Chunk, ChunkDebugInfo, ChunkIdx, ChunkKind, ChunkMeta, ChunkReasonType, ExportsKind,
  FacadeChunkEliminationReason, ImportKind, Module, ModuleIdx, ModuleTable,
  PostChunkOptimizationOperation, PreserveEntrySignatures, RuntimeHelper, Specifier, SymbolRef,
  UsedSymbolRefsBuilder, UsedSymbolRefsView, is_lazy_proxy, side_effects::DeterminedSideEffects,
};
use rolldown_utils::{BitSet, IndexBitSet, indexmap::FxIndexMap};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  chunk_graph::ChunkGraph,
  types::linking_metadata::{LinkingMetadata, LinkingMetadataVec},
};

use super::{
  GenerateStage, chunk_ext::ChunkCreationReason, chunk_ext::ChunkDebugExt,
  code_splitting::IndexSplittingInfo, dynamic_entry_namespace::is_pure_dynamic_entry_chunk,
  simulated_facade_inclusion::include_simulated_facade_namespace,
};

struct FacadeChunkElimination {
  reason: FacadeChunkEliminationReason,
  entry_module_idx: ModuleIdx,
  from_chunk_idx: ChunkIdx,
  to_chunk_idx: ChunkIdx,
}

struct CommonChunkMerge {
  from_chunk_idx: ChunkIdx,
  to_chunk_idx: ChunkIdx,
  /// Whether the entry chunk takes over the name and the `chunk_reason_type` of the merged group
  /// chunk. With the reason of the group, the runtime placement does not choose the entry chunk as
  /// a host for other consumers, as it does not choose the group chunk.
  inherit_group: bool,
}

#[derive(Debug, Default)]
/// A lightweight representation of a chunk used during optimization passes.
struct ChunkCandidate {
  modules: Vec<ModuleIdx>,
  /// Whether this chunk needs to be created in the final chunk graph.
  needs_creation: bool,
  dependencies: FxHashSet<ChunkIdx>,
  /// Whether any module in this chunk has side effects.
  has_side_effects: bool,
}

type TempIndexChunks = IndexVec<ChunkIdx, ChunkCandidate>;

/// The dynamic entry chunks that each user-defined entry can reach.
struct ReachedDynamicEntries {
  /// Keyed by the chunk that already holds the entry module. A common module is merged only into
  /// such a chunk. An entry whose module is still pending or sits in another chunk has no key.
  /// The leak check can't see the side effects of that module, and a facade can form an import
  /// cycle.
  by_host_chunk: FxHashMap<ChunkIdx, FxHashSet<ChunkIdx>>,
  /// Keyed by the entry chunk, for every user-defined entry. The leak check reads it, because an
  /// entry whose module is still pending can load these dynamic entries too.
  by_entry_chunk: FxHashMap<ChunkIdx, FxHashSet<ChunkIdx>>,
}

/// A temporary structure for managing chunk graph optimizations.
/// Only store simplified information needed during optimization passes.
#[derive(Debug, Default)]
pub struct ChunkOptimizationGraph {
  chunks: TempIndexChunks,
  bits_to_chunk_idx: FxIndexMap<BitSet, ChunkIdx>,
  /// Mapping from module index to the chunk it belongs to.
  module_to_chunk: IndexVec<ModuleIdx, Option<ChunkIdx>>,
  /// Mapping from chunk_graph indices to temp_chunk_graph indices.
  /// Initial chunks share identical indices; newly-created common chunks
  /// in chunk_graph are registered here so callers can translate.
  chunk_idx_to_temp_chunk_idx: FxHashMap<ChunkIdx, ChunkIdx>,
}

impl ChunkOptimizationGraph {
  pub fn new(
    chunk_optimization: bool,
    chunk_graph: &ChunkGraph,
    bits_to_chunk_idx: &FxHashMap<BitSet, ChunkIdx>,
    module_table: &ModuleTable,
  ) -> Self {
    if !chunk_optimization {
      return Self::default();
    }
    // These initial chunks already exist in the chunk graph, including:
    // - entry chunks
    // - manual code splitting chunks
    let mut module_to_chunk = index_vec![None; chunk_graph.module_to_chunk.len()];
    let mut chunk_idx_to_temp_chunk_idx = FxHashMap::default();
    let chunks = chunk_graph
      .chunk_table
      .iter_enumerated()
      .map(|(chunk_idx, item)| {
        for &module_idx in &item.modules {
          module_to_chunk[module_idx] = Some(chunk_idx);
        }
        // Initial chunks have identical indices in both graphs
        chunk_idx_to_temp_chunk_idx.insert(chunk_idx, chunk_idx);
        let has_side_effects = item
          .modules
          .iter()
          .any(|&module_idx| module_table[module_idx].side_effects().has_side_effects());
        ChunkCandidate {
          modules: item.modules.clone(),
          needs_creation: false,
          dependencies: FxHashSet::default(),
          has_side_effects,
        }
      })
      .collect();

    let mut bits_to_chunk_idx: FxIndexMap<_, _> =
      bits_to_chunk_idx.iter().map(|(k, v)| (k.clone(), *v)).collect();
    bits_to_chunk_idx.sort_unstable_keys();

    Self { chunks, bits_to_chunk_idx, module_to_chunk, chunk_idx_to_temp_chunk_idx }
  }

  /// Assigns a module to a temporary chunk based on its reachability bits.
  ///
  /// If a chunk already exists for the given bit pattern, the module is added to it.
  /// Otherwise, a new temporary chunk is created and marked as `needs_created: true`,
  /// indicating it will need to be materialized in the final chunk graph.
  pub fn init_module_assignment(
    &mut self,
    module_idx: ModuleIdx,
    bits: &BitSet,
    module_table: &ModuleTable,
  ) {
    let module_has_side_effects = module_table[module_idx].side_effects().has_side_effects();
    if let Some(&chunk_idx) = self.bits_to_chunk_idx.get(bits) {
      self.chunks[chunk_idx].modules.push(module_idx);
      self.chunks[chunk_idx].has_side_effects |= module_has_side_effects;
      self.module_to_chunk[module_idx] = Some(chunk_idx);
    } else {
      let temp_chunk = ChunkCandidate {
        modules: vec![module_idx],
        needs_creation: true,
        dependencies: FxHashSet::default(),
        has_side_effects: module_has_side_effects,
      };
      let chunk_idx = self.chunks.push(temp_chunk);
      self.bits_to_chunk_idx.insert(bits.clone(), chunk_idx);
      self.module_to_chunk[module_idx] = Some(chunk_idx);
    }
  }

  pub fn add_module_to_chunk(
    &mut self,
    module_idx: ModuleIdx,
    chunk_idx: ChunkIdx,
    module_table: &ModuleTable,
  ) {
    self.chunks[chunk_idx].modules.push(module_idx);
    self.chunks[chunk_idx].has_side_effects |=
      module_table[module_idx].side_effects().has_side_effects();
    self.module_to_chunk[module_idx] = Some(chunk_idx);
  }

  /// Records the mapping from a newly-created chunk_graph index to its
  /// corresponding temp_chunk_graph index.
  pub fn register_chunk_graph_index(
    &mut self,
    chunk_graph_idx: ChunkIdx,
    temp_chunk_idx: ChunkIdx,
  ) {
    self.chunk_idx_to_temp_chunk_idx.insert(chunk_graph_idx, temp_chunk_idx);
  }

  /// Translates a chunk_graph index into the corresponding temp_chunk_graph index.
  /// Returns `None` if the chunk_graph index has no known temp counterpart.
  pub fn to_temp_idx(&self, chunk_graph_idx: ChunkIdx) -> Option<ChunkIdx> {
    self.chunk_idx_to_temp_chunk_idx.get(&chunk_graph_idx).copied()
  }

  /// Calculates chunk dependencies based on module dependencies.
  ///
  /// For each chunk, iterates through its modules and their dependencies.
  /// If a module dependency belongs to a different chunk, that chunk is added
  /// as a dependency of the current chunk.
  ///
  /// This is similar to Rollup's `addChunkDependenciesAndGetExternalSideEffectAtoms`.
  pub fn calc_chunk_dependencies(&mut self, metas: &IndexVec<ModuleIdx, LinkingMetadata>) {
    for chunk_idx in self.chunks.indices() {
      let modules = std::mem::take(&mut self.chunks[chunk_idx].modules);
      for module_idx in &modules {
        let module_dependencies = &metas[*module_idx].dependencies;
        for &dep_module_idx in module_dependencies {
          if let Some(dep_chunk_idx) = self.module_to_chunk[dep_module_idx] {
            // Only add if dependency is in a different chunk
            if dep_chunk_idx != chunk_idx {
              self.chunks[chunk_idx].dependencies.insert(dep_chunk_idx);
            }
          }
        }
      }
      self.chunks[chunk_idx].modules = modules;
    }
  }

  pub fn add_entry_export_dependencies(&mut self, chunk_idx: ChunkIdx, targets: &[ModuleIdx]) {
    for &module_idx in targets {
      if let Some(dep_chunk_idx) = self.module_to_chunk[module_idx]
        && dep_chunk_idx != chunk_idx
      {
        self.chunks[chunk_idx].dependencies.insert(dep_chunk_idx);
      }
    }
  }

  /// Checks if merging `source_chunk` into `target_chunk` would create a circular dependency.
  ///
  /// Returns `true` if the merge would create a cycle, `false` if it's safe to merge.
  ///
  /// After merging, the combined chunk has deps = `source.deps ∪ target.deps`, and any chunk
  /// that previously depended on `source` now depends on `target`. A cycle exists iff `target`
  /// is reachable from `source.deps ∪ target.deps` in the resulting graph.
  ///
  /// We approximate this by doing a BFS from `source.deps ∪ target.deps`, treating any chunk
  /// that depends on `source` as also pointing to `target` (since after the merge they would).
  /// If `target` is reachable, the merge would create a cycle.
  ///
  /// This is similar to Rollup's check in `getAdditionalSizeIfNoTransitiveDependencyOrNonCorrelatedSideEffect`.
  pub fn would_create_circular_dependency(
    &self,
    source_chunk_idx: ChunkIdx,
    target_chunk_idx: ChunkIdx,
  ) -> bool {
    // Start BFS from the combined deps of source and target.
    let mut queue: VecDeque<ChunkIdx> = self.chunks[source_chunk_idx]
      .dependencies
      .iter()
      .chain(self.chunks[target_chunk_idx].dependencies.iter())
      .copied()
      .collect();
    let mut visited = FxHashSet::default();

    while let Some(chunk_idx) = queue.pop_front() {
      if chunk_idx == target_chunk_idx {
        return true;
      }
      if !visited.insert(chunk_idx) {
        continue;
      }
      for &dep in &self.chunks[chunk_idx].dependencies {
        if !visited.contains(&dep) {
          queue.push_back(dep);
        }
      }
      // Any chunk that depends on source will depend on target after the merge.
      // Simulate this by also queuing target when we encounter such a chunk.
      if self.chunks[chunk_idx].dependencies.contains(&source_chunk_idx) {
        queue.push_back(target_chunk_idx);
      }
    }

    false
  }

  /// Returns true if `from` can transitively reach `to` through the dependency graph.
  pub fn is_reachable(&self, from: ChunkIdx, to: ChunkIdx) -> bool {
    let mut queue: VecDeque<ChunkIdx> = self.chunks[from].dependencies.iter().copied().collect();
    let mut visited = FxHashSet::default();
    while let Some(chunk_idx) = queue.pop_front() {
      if chunk_idx == to {
        return true;
      }
      if !visited.insert(chunk_idx) {
        continue;
      }
      queue.extend(
        self.chunks[chunk_idx].dependencies.iter().copied().filter(|dep| !visited.contains(dep)),
      );
    }
    false
  }

  /// Merges the dependencies of source chunk into target chunk.
  ///
  /// When modules from one chunk are merged into another chunk, the dependencies
  /// of the source chunk should also be merged into the target chunk.
  /// Additionally, removes the target chunk from its own dependencies (self-reference).
  pub fn merge_chunk_dependencies(
    &mut self,
    target_chunk_idx: ChunkIdx,
    source_chunk_idx: ChunkIdx,
  ) {
    let source = &self.chunks[source_chunk_idx];
    let source_has_side_effects = source.has_side_effects;
    let source_dependencies = std::mem::take(&mut self.chunks[source_chunk_idx].dependencies);
    for dep_chunk_idx in source_dependencies {
      // Don't add self-reference
      if dep_chunk_idx != target_chunk_idx {
        self.chunks[target_chunk_idx].dependencies.insert(dep_chunk_idx);
      }
    }
    // Remove self-reference if it exists (source might have depended on target)
    self.chunks[target_chunk_idx].dependencies.remove(&target_chunk_idx);
    self.chunks[target_chunk_idx].has_side_effects |= source_has_side_effects;
  }
}

/// Result of assigning modules during chunk optimization.
enum ChunkAssignment {
  /// Modules were merged into an existing entry chunk (chunk_graph index).
  Merged(ChunkIdx),
  /// A new common chunk was created in chunk_graph (chunk_graph index).
  Created(ChunkIdx),
}

impl GenerateStage<'_> {
  /// Constructs a mapping from static entry chunks to the dynamic entry chunks they can reach.
  ///
  /// This is used to determine if a common module can be safely merged into an entry chunk
  /// when that entry chunk can reach all the dynamic entries that also need the module.
  fn construct_static_entry_to_reached_dynamic_entries_map(
    &self,
    chunk_graph: &ChunkGraph,
  ) -> ReachedDynamicEntries {
    let mut by_host_chunk: FxHashMap<ChunkIdx, FxHashSet<ChunkIdx>> = FxHashMap::default();
    let mut by_entry_chunk: FxHashMap<ChunkIdx, FxHashSet<ChunkIdx>> = FxHashMap::default();
    let dynamic_entry_modules = chunk_graph
      .chunk_table
      .iter_enumerated()
      .filter_map(|(idx, chunk)| match chunk.kind {
        ChunkKind::EntryPoint { meta, module, .. } => {
          (!meta.contains(ChunkMeta::UserDefinedEntry)).then_some((module, idx))
        }
        ChunkKind::Common => None,
      })
      .collect::<FxHashMap<ModuleIdx, ChunkIdx>>();
    for (entry_chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      let ChunkKind::EntryPoint { meta, module: module_idx, .. } = chunk.kind else {
        continue;
      };
      if !meta.intersects(ChunkMeta::UserDefinedEntry | ChunkMeta::EmittedChunk) {
        continue;
      }
      let mut reached = FxHashSet::default();
      let mut q = VecDeque::from_iter([module_idx]);
      let mut visited = FxHashSet::default();
      while let Some(cur) = q.pop_front() {
        if visited.contains(&cur) {
          continue;
        }
        visited.insert(cur);
        let Module::Normal(module) = &self.link_output.module_table[cur] else {
          continue;
        };

        for dep_idx in module.import_records.iter().filter_map(|r| r.resolved_module) {
          // Can't put it at the beginning of the loop,
          if let Some(chunk_idx) = dynamic_entry_modules.get(&dep_idx) {
            reached.insert(*chunk_idx);
          }
          q.push_back(dep_idx);
        }
      }
      if reached.is_empty() {
        continue;
      }
      if let Some(host_chunk_idx) = chunk_graph.module_to_chunk[module_idx] {
        by_host_chunk.entry(host_chunk_idx).or_default().extend(reached.iter().copied());
      }
      by_entry_chunk.insert(entry_chunk_idx, reached);
    }
    ReachedDynamicEntries { by_host_chunk, by_entry_chunk }
  }

  /// Tries to insert common modules into existing entry chunks instead of creating new common chunks.
  ///
  /// This optimization reduces the total number of chunks by merging shared modules into an appropriate
  /// entry chunk when possible. The function iterates through pending common chunks and either:
  /// 1. Merges modules into an existing entry chunk if safe to do so
  /// 2. Skips a re-export whose required chunk already loads before it
  /// 3. Creates a new common chunk for the remaining modules
  pub(super) fn try_insert_common_module_to_exist_chunk(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    bits_to_chunk: &mut FxHashMap<BitSet, ChunkIdx>,
    input_base: &ArcStr,
    temp_chunk_graph: &mut ChunkOptimizationGraph,
    dynamic_entry_merge_targets: &mut FxHashSet<ChunkIdx>,
    used_symbol_refs: UsedSymbolRefsView<'_>,
  ) {
    let reached_dynamic_entries =
      self.construct_static_entry_to_reached_dynamic_entries_map(chunk_graph);

    // Calculate on demand to avoid add a new field on each NormalModule.
    let dynamic_entry_to_dynamic_importers: FxHashMap<ModuleIdx, FxHashSet<ModuleIdx>> = {
      // Get dynamic entry modules from chunk_table, then find matched entry points
      // and extract importers from related_stmt_infos
      let mut map: FxHashMap<ModuleIdx, FxHashSet<ModuleIdx>> = FxHashMap::default();
      for chunk in chunk_graph.chunk_table.iter() {
        let ChunkKind::EntryPoint { meta, module, .. } = chunk.kind else {
          continue;
        };
        if meta != ChunkMeta::DynamicImported {
          continue;
        }
        // Find the matched dynamic entry point from link_output.entries
        if let Some(entries) = self.link_output.entries.get(&module) {
          for entry in entries.iter().filter(|e| e.kind.is_dynamic_import()) {
            // Extract importers from related_stmt_infos (first element is the importer ModuleIdx)
            for (importer_idx, _, _, _) in &entry.related_stmt_infos {
              map.entry(module).or_default().insert(*importer_idx);
            }
          }
        }
      }
      map
    };
    // First pass: collect chunk assignment decisions
    // (bits, temp_chunk_idx, chunk_idxs, merge_target)
    let assignments: Vec<_> = temp_chunk_graph
      .bits_to_chunk_idx
      .iter()
      .filter_map(|(bits, temp_chunk_idx)| {
        let temp_chunk = &temp_chunk_graph.chunks[*temp_chunk_idx];
        // Skip those chunks that are already created in chunk graph
        if !temp_chunk.needs_creation {
          return None;
        }
        let chunk_idxs: Vec<_> = bits.index_of_one().map(ChunkIdx::from_raw).collect();

        let merge_target = self
          .try_insert_into_existing_chunk(
            &chunk_idxs,
            &reached_dynamic_entries,
            chunk_graph,
            &dynamic_entry_to_dynamic_importers,
            temp_chunk,
            temp_chunk_graph,
          )
          .filter(|_| !self.prefers_inline_with_dynamic_entries(&temp_chunk.modules));

        Some((bits.clone(), *temp_chunk_idx, chunk_idxs, merge_target))
      })
      .collect();

    // Second pass: apply chunk assignments
    let can_skip_reexport_chunks = self.options.input.len() > 1
      && self.options.has_manual_code_splitting_groups()
      && self.options.inline_common_chunks.is_none()
      && !self.options.is_strict_execution_order_enabled();
    let pending_entry_merge_targets = if can_skip_reexport_chunks {
      assignments.iter().filter_map(|(_, _, _, target)| *target).collect()
    } else {
      FxHashSet::default()
    };
    for (bits, temp_chunk_idx, chunk_idxs, merge_target) in assignments {
      // Check if merging would create a circular dependency
      let merge_target = match merge_target {
        Some(target_chunk_idx)
          if temp_chunk_graph
            .would_create_circular_dependency(temp_chunk_idx, target_chunk_idx) =>
        {
          // Skip merge if it would create a circular dependency
          None
        }
        other => other,
      };

      let temp_modules = &temp_chunk_graph.chunks[temp_chunk_idx].modules;
      if merge_target.is_none()
        && can_skip_reexport_chunks
        && let [forwarder_idx] = *temp_modules.as_slice()
        && let Some(owner) = self.find_redundant_reexport_target(
          forwarder_idx,
          &bits,
          chunk_graph,
          &pending_entry_merge_targets,
          used_symbol_refs,
        )
        && let Some(owner_temp_idx) = temp_chunk_graph.to_temp_idx(owner)
        && !temp_chunk_graph.is_reachable(owner_temp_idx, temp_chunk_idx)
      {
        continue;
      }
      match self.assign_modules_to_chunk(
        merge_target,
        &chunk_idxs,
        temp_modules,
        &bits,
        chunk_graph,
        bits_to_chunk,
        input_base,
      ) {
        ChunkAssignment::Merged(target_chunk_idx) => {
          // Merge chunk dependencies immediately after successful merge
          temp_chunk_graph.merge_chunk_dependencies(target_chunk_idx, temp_chunk_idx);
          // The merged modules can make the chunk of a dynamic entry export bindings that its
          // entry module does not export. `find_leaking_dynamic_entry_namespaces` checks it.
          if is_pure_dynamic_entry_chunk(&chunk_graph.chunk_table[target_chunk_idx]) {
            dynamic_entry_merge_targets.insert(target_chunk_idx);
          }
        }
        ChunkAssignment::Created(new_chunk_id) => {
          temp_chunk_graph.register_chunk_graph_index(new_chunk_id, temp_chunk_idx);
        }
      }
    }
  }

  /// A bare re-export needs no chunk if all its importers already load its
  /// only effectful chunk before they would load the re-export.
  /// See internal-docs/code-splitting/implementation.md#common-module-merging-try_insert_common_module_to_exist_chunk.
  fn find_redundant_reexport_target(
    &mut self,
    module_idx: ModuleIdx,
    bits: &BitSet,
    chunk_graph: &ChunkGraph,
    pending_entry_merge_targets: &FxHashSet<ChunkIdx>,
    used_symbol_refs: UsedSymbolRefsView<'_>,
  ) -> Option<ChunkIdx> {
    let module = self.link_output.module_table[module_idx].as_normal()?;
    let meta = &self.link_output.metas[module_idx];
    let program = self.ast_table[module_idx].as_mut()?.program();
    if self.link_output.entries.contains_key(&module_idx)
      || !module.exports_kind.is_esm()
      || matches!(module.side_effects, DeterminedSideEffects::NoTreeshake)
      || !meta.wrap_kind().is_none()
      || meta.has_dynamic_exports
      || !meta.module_namespace_included_reason.is_empty()
      || !meta.execution_dependencies.is_empty()
      || !meta.shimmed_missing_exports.is_empty()
      || !meta.depended_runtime_helper.is_empty()
      || meta.has_side_effectful_runtime_dep
      || module.importers_idx.is_empty()
      || meta.canonical_exports(false).any(|(_, export)| {
        self.link_output.symbol_db.canonical_ref_for(export.symbol_ref).owner == module_idx
      })
      || !program.directives.is_empty()
      || program.comments.iter().any(Comment::is_legal)
      || !is_reexport_body(&program.body)
    {
      return None;
    }

    let mut owner = None;
    for rec in &module.import_records {
      let importee_idx = rec.resolved_module?;
      let importee = self.link_output.module_table[importee_idx].as_normal()?;
      let importee_meta = &self.link_output.metas[importee_idx];
      if !importee.exports_kind.is_esm()
        || !importee_meta.wrap_kind().is_none()
        || importee_meta.has_dynamic_exports
      {
        return None;
      }
      if !importee.side_effects.has_side_effects() {
        continue;
      }

      let importee_chunk_idx = chunk_graph.module_to_chunk[importee_idx]?;
      let importee_chunk = &chunk_graph.chunk_table[importee_chunk_idx];
      if !matches!(importee_chunk.kind, ChunkKind::Common)
        || importee_chunk.chunk_reason_type.group_index().is_none()
        || &importee_chunk.bits != bits
        || importee.exec_order >= module.exec_order
        || owner.is_some_and(|other| other != importee_chunk_idx)
      {
        return None;
      }
      owner = Some(importee_chunk_idx);
    }
    let owner = owner?;
    if chunk_graph.chunk_table[owner]
      .modules
      .iter()
      .any(|module_idx| self.link_output.entries.contains_key(module_idx))
    {
      return None;
    }

    // With a single source import target, removing its rank does not permute
    // the remaining imports. The already imported group has an earlier exec_order.
    module
      .importers_idx
      .iter()
      .all(|&importer_idx| {
        let Some(importer_chunk_idx) = chunk_graph.module_to_chunk[importer_idx] else {
          return false;
        };
        let importer_chunk = &chunk_graph.chunk_table[importer_chunk_idx];
        importer_chunk.user_defined_entry_module_idx() == Some(importer_idx)
          && importer_chunk.modules.as_slice() == [importer_idx]
          && !pending_entry_merge_targets.contains(&importer_chunk_idx)
          && self.link_output.module_table[importer_idx].as_normal().is_some_and(|importer| {
            importer.import_records.iter().all(|record| {
              record.kind == ImportKind::Import && record.resolved_module == Some(module_idx)
            })
          })
          && self.imports_chunk_via_included_reference(
            importer_idx,
            owner,
            chunk_graph,
            used_symbol_refs,
          )
      })
      .then_some(owner)
  }

  /// Assigns modules to either an existing entry chunk or a new common chunk.
  ///
  /// If a valid merge target is found (and it doesn't have strict entry signature preservation),
  /// modules are merged into that existing chunk. Otherwise, a new common chunk is created.
  #[expect(clippy::too_many_arguments)]
  fn assign_modules_to_chunk(
    &self,
    merge_target: Option<ChunkIdx>,
    chunk_idxs: &[ChunkIdx],
    modules: &[ModuleIdx],
    bits: &BitSet,
    chunk_graph: &mut ChunkGraph,
    bits_to_chunk: &mut FxHashMap<BitSet, ChunkIdx>,
    input_base: &ArcStr,
  ) -> ChunkAssignment {
    match merge_target {
      Some(chunk_idx) => {
        let chunk = &chunk_graph.chunk_table[chunk_idx];
        let is_async_entry_only = matches!(chunk.kind, ChunkKind::EntryPoint { meta, .. } if meta == ChunkMeta::DynamicImported);
        if matches!(chunk.preserve_entry_signature, Some(PreserveEntrySignatures::Strict)) {
          // We can safely merge into this chunk in two scenarios:
          // 1. The target chunk is an async entry - dynamic chunks are not restricted by `PreserveEntrySignatures`.
          // 2. The target chunk has strict signature preservation, but the modules being merged won't alter
          //    the entry's exported interface (they either have no exports or only re-export existing entry symbols).
          if is_async_entry_only || self.can_merge_without_changing_entry_signature(chunk, modules)
          {
            self.merge_modules_into_existing_chunk(chunk_idx, chunk_idxs, modules, chunk_graph);
            ChunkAssignment::Merged(chunk_idx)
          } else {
            let new_chunk_id =
              self.create_common_chunk(modules, bits, chunk_graph, bits_to_chunk, input_base);
            ChunkAssignment::Created(new_chunk_id)
          }
        } else {
          self.merge_modules_into_existing_chunk(chunk_idx, chunk_idxs, modules, chunk_graph);
          ChunkAssignment::Merged(chunk_idx)
        }
      }
      _ => {
        let new_chunk_id =
          self.create_common_chunk(modules, bits, chunk_graph, bits_to_chunk, input_base);
        ChunkAssignment::Created(new_chunk_id)
      }
    }
  }

  /// Merges modules into an existing entry chunk.
  ///
  /// Also initializes imports_from_other_chunks entries for user-defined entry chunks
  /// that will reference the merged chunk, ensuring proper chunk ordering and execution.
  fn merge_modules_into_existing_chunk(
    &self,
    target_chunk_idx: ChunkIdx,
    chunk_idxs: &[ChunkIdx],
    modules: &[ModuleIdx],
    chunk_graph: &mut ChunkGraph,
  ) {
    for idx in chunk_idxs.iter().copied().filter(|idx| *idx != target_chunk_idx) {
      let Some(chunk) = chunk_graph.chunk_table.get_mut(idx) else {
        continue;
      };
      if !matches!(chunk.kind, ChunkKind::EntryPoint { meta, ..} if meta.contains(ChunkMeta::UserDefinedEntry))
      {
        continue;
      }
      chunk.imports_from_other_chunks.entry(target_chunk_idx).or_default();
    }

    for &module_idx in modules {
      chunk_graph.add_module_to_chunk(
        module_idx,
        target_chunk_idx,
        self.link_output.metas[module_idx].depended_runtime_helper,
      );
    }
  }

  /// Creates a new common chunk and assigns modules to it.
  /// Returns the new chunk_graph index.
  fn create_common_chunk(
    &self,
    modules: &[ModuleIdx],
    bits: &BitSet,
    chunk_graph: &mut ChunkGraph,
    bits_to_chunk: &mut FxHashMap<BitSet, ChunkIdx>,
    input_base: &ArcStr,
  ) -> ChunkIdx {
    let mut chunk =
      Chunk::new(None, None, bits.clone(), vec![], ChunkKind::Common, input_base.clone(), None);
    chunk.add_creation_reason(
      ChunkCreationReason::CommonChunk { bits, link_output: self.link_output },
      self.options,
    );
    let chunk_id = chunk_graph.add_chunk(chunk);
    for &module_idx in modules {
      chunk_graph.add_module_to_chunk(
        module_idx,
        chunk_id,
        self.link_output.metas[module_idx].depended_runtime_helper,
      );
    }
    bits_to_chunk.insert(bits.clone(), chunk_id);
    chunk_id
  }

  /// Attempts to find an existing entry chunk that can absorb modules shared between multiple entries.
  ///
  /// This optimization reduces the number of chunks by merging shared modules into an appropriate
  /// entry chunk when possible, rather than creating a separate common chunk.
  ///
  /// Returns `Some(ChunkIdx)` if a suitable merge target is found, `None` otherwise.
  fn try_insert_into_existing_chunk(
    &self,
    chunk_idxs: &[ChunkIdx],
    reached_dynamic_entries: &ReachedDynamicEntries,
    chunk_graph: &ChunkGraph,
    dynamic_entry_to_dynamic_importers: &FxHashMap<ModuleIdx, FxHashSet<ModuleIdx>>,
    info: &ChunkCandidate,
    temp_chunk_graph: &ChunkOptimizationGraph,
  ) -> Option<ChunkIdx> {
    let module_table = &self.link_output.module_table;
    let linking_infos = &self.link_output.metas;
    let mut user_defined_entry = vec![];
    let mut dynamic_entry = vec![];
    for &idx in chunk_idxs {
      let Some(chunk) = chunk_graph.chunk_table.get(idx) else {
        continue;
      };
      match chunk.kind {
        ChunkKind::EntryPoint { meta, .. } => {
          if meta.intersects(ChunkMeta::UserDefinedEntry | ChunkMeta::EmittedChunk) {
            user_defined_entry.push(idx);
          } else {
            dynamic_entry.push(idx);
          }
        }
        ChunkKind::Common => return None,
      }
    }
    let user_defined_entry_modules = Self::collect_entry_modules(&user_defined_entry, chunk_graph)?;

    let merged_user_defined_chunk = Self::find_merge_target(
      &user_defined_entry,
      &user_defined_entry_modules,
      module_table,
      linking_infos,
    );
    if user_defined_entry.is_empty() {
      let dynamic_chunk_entry_modules = Self::collect_entry_modules(&dynamic_entry, chunk_graph)?;
      let target_chunk_idx = Self::find_merge_target(
        &dynamic_entry,
        &dynamic_chunk_entry_modules,
        module_table,
        linking_infos,
      )?;
      // Cyclic-merge export-pollution guard for `find_merge_target`.
      //
      // `find_merge_target` accepts any candidate whose entry module is
      // statically imported by every other entry module. In a dynamic-entry
      // static cycle, an exporting entry module can be merged into a
      // different dynamic-entry chunk. That chunk file is what
      // `import('./<target>.js')` resolves to at runtime, so the merged-in
      // entry's exports pollute the target dynamic-import namespace observed
      // by callers (issue #9320).
      //
      // See internal-docs/code-splitting/implementation.md for the merge-safety invariant.
      // The selected target may own its own exports, but no other pending
      // dynamic-entry module may contribute observable exports to the target
      // chunk's file-level export list.
      if dynamic_chunk_entry_modules.len() >= 2 {
        let target_entry_module =
          dynamic_entry.iter().zip(dynamic_chunk_entry_modules.iter()).find_map(
            |(chunk_idx, module_idx)| (*chunk_idx == target_chunk_idx).then_some(*module_idx),
          )?;
        let would_pollute_target_namespace = info.modules.iter().any(|&m| {
          m != target_entry_module
            && dynamic_chunk_entry_modules.contains(&m)
            && Self::module_has_observable_exports(m, module_table, linking_infos)
        });
        if would_pollute_target_namespace {
          return None;
        }
      }
      Some(target_chunk_idx)
    } else {
      let chunk_idx = merged_user_defined_chunk?;
      let chunk = &chunk_graph.chunk_table[chunk_idx];
      let reached_dynamic_chunk = reached_dynamic_entries.by_host_chunk.get(&chunk_idx);
      // Check if all dynamic entry chunks are reachable from the merged user-defined entry chunk.
      // If not, we cannot merge the shared modules into the user-defined entry chunk because
      // the dynamic entries would not be able to access the shared modules.
      let all_dynamic_entries_reachable =
        dynamic_entry.iter().all(|idx| reached_dynamic_chunk.is_some_and(|set| set.contains(idx)));
      if !all_dynamic_entries_reachable {
        return None;
      }
      // If any dynamic entry chunk depends on the pending common chunk,
      // merging into the user-defined entry would make the dynamic entry
      // import the entry chunk. This is only safe if the entry chunk
      // has no side effects; otherwise loading the dynamic chunk would
      // trigger the entry's side effects unexpectedly.
      //
      // However, the leak only happens if the dynamic entry can be reached
      // via some *other* user-defined entry. If the dynamic entry is only
      // reachable from `chunk_idx` (the merge target), then loading the
      // dynamic entry always implies `chunk_idx` has already been loaded,
      // so its side effects have already run — no leak.
      // All dynamic entries in `dynamic_entry` already depend on `temp_chunk_idx`
      // (that's how they ended up in `chunk_idxs`), so we check them all directly.
      if temp_chunk_graph.chunks[chunk_idx].has_side_effects && !dynamic_entry.is_empty() {
        // Check whether any *other* user-defined entry can reach these
        // dynamic entries (directly or transitively via dynamic import).
        // If yes, merging would leak `chunk_idx`'s side effects into that
        // other entry's dynamic load.
        let leak_possible =
          reached_dynamic_entries.by_entry_chunk.iter().any(|(other_entry_chunk_idx, reached)| {
            *other_entry_chunk_idx != chunk_idx
              && dynamic_entry.iter().any(|dyn_idx| reached.contains(dyn_idx))
          });
        if leak_possible {
          return None;
        }
      }
      let modules_set = chunk
        .modules
        .iter()
        .copied()
        .chain(
          info
            .modules
            .iter()
            .filter(|idx| !dynamic_entry_to_dynamic_importers.contains_key(idx))
            .copied(),
        )
        .collect::<FxHashSet<_>>();
      // For each module in the shared modules, if it is a dynamic entry module,
      // all its dynamic importers must be in the current chunk (including modules to be merged).
      // This ensures that when a dynamic import occurs, the merged entry chunk (containing the
      // dynamic entry module) is already loaded, preventing missing module errors at runtime.
      let all_dynamic_entry_importers_valid = info.modules.iter().all(|&module_idx| {
        let Some(importers) = dynamic_entry_to_dynamic_importers.get(&module_idx) else {
          // Not a dynamic entry module, no constraint
          return true;
        };
        // all importer are in current chunk (includes those modules will be merged)
        importers.iter().all(|importer| modules_set.contains(importer))
      });
      all_dynamic_entry_importers_valid.then_some(chunk_idx)
    }
  }

  /// Collects entry module indices from a list of chunk indices.
  /// Returns `None` if any chunk is missing or has no entry module.
  fn collect_entry_modules(
    chunk_indices: &[ChunkIdx],
    chunk_graph: &ChunkGraph,
  ) -> Option<Vec<ModuleIdx>> {
    let mut ret = Vec::with_capacity(chunk_indices.len());
    for chunk_idx in chunk_indices {
      let chunk = chunk_graph.chunk_table.get(*chunk_idx)?;
      ret.push(chunk.entry_module_idx()?);
    }
    Some(ret)
  }

  /// Checks if merging the given modules into an entry chunk would change the entry's export signature.
  ///
  /// With `preserveEntrySignatures: 'strict'`, we need to ensure that merging modules doesn't add
  /// new exports to the entry chunk. A module is safe to merge if:
  /// 1. It has no exports of its own (purely internal implementation code), OR
  /// 2. All its exports are already part of the entry's resolved exports (re-exported by the entry)
  pub(super) fn can_merge_without_changing_entry_signature(
    &self,
    chunk: &Chunk,
    modules: &[ModuleIdx],
  ) -> bool {
    let Some(entry_module_idx) = chunk.entry_module_idx() else {
      return false;
    };
    let metas = &self.link_output.metas;
    let module_table = &self.link_output.module_table;
    let merged: FxHashSet<ModuleIdx> = modules.iter().copied().collect();

    let entry_exports = &metas[entry_module_idx].resolved_exports;

    modules.iter().all(|&module_idx| {
      // Skip the entry module itself - it's always safe
      if module_idx == entry_module_idx || module_table[module_idx].as_normal().is_none() {
        return true;
      }

      let module_meta = &metas[module_idx];

      // A module is safe to merge if all its exports are already covered by the entry's exports.
      // This means either:
      // 1. The module has no exports (empty resolved_exports)
      // 2. All of the module's exports point to symbols that the entry also exports
      module_meta.resolved_exports.iter().all(|(export_name, resolved_export)| {
        // Judge by the symbol consumers are actually served: `canonical_ref_resolving_namespace`
        // redirects a CJS re-export facade to the namespace it aliases. Stopping at
        // `canonical_ref_for` would let an alias whose namespace lives inside the merged set slip
        // past as "owned elsewhere" while the merge does move that namespace into the entry chunk.
        let canonical_ref =
          self.link_output.symbol_db.canonical_ref_resolving_namespace(resolved_export.symbol_ref);
        if !merged.contains(&canonical_ref.owner) {
          return true;
        }
        // Check if the entry has an export with the same name that resolves to the same symbol
        entry_exports
          .get(export_name)
          .is_some_and(|entry_export| entry_export.symbol_ref == resolved_export.symbol_ref)
      })
    })
  }

  /// Finds a chunk that can serve as the merge target for all entries.
  /// A chunk can be the merge target if its entry module is equal to, or imported and loaded by,
  /// all other entry modules. An importer that only reads bindings re-exported by a
  /// side-effect-free entry does not load it, so that entry's chunk is not one it already fetches.
  fn find_merge_target(
    chunk_indices: &[ChunkIdx],
    entry_modules: &[ModuleIdx],
    module_table: &ModuleTable,
    linking_infos: &LinkingMetadataVec,
  ) -> Option<ChunkIdx> {
    chunk_indices.iter().zip(entry_modules.iter()).find_map(|(chunk_idx, entry_module_idx)| {
      let module = module_table[*entry_module_idx].as_normal().expect("Should be normal module");
      let can_merge = entry_modules.iter().all(|other_entry_module_idx| {
        *entry_module_idx == *other_entry_module_idx
          || (module.importers_idx.contains(other_entry_module_idx)
            && linking_infos[*other_entry_module_idx].load_dependencies.contains(entry_module_idx))
      });
      can_merge.then_some(*chunk_idx)
    })
  }

  /// Returns true when a module can contribute keys to a dynamic-import namespace.
  ///
  /// This intentionally uses linked export metadata instead of
  /// `NormalModule::named_exports`, because re-export-only modules can have no
  /// direct named exports while still exposing resolved exports through
  /// `export * from ...`.
  fn module_has_observable_exports(
    module_idx: ModuleIdx,
    module_table: &ModuleTable,
    linking_infos: &LinkingMetadataVec,
  ) -> bool {
    module_table[module_idx].as_normal().is_some()
      && (linking_infos[module_idx].has_dynamic_exports
        || linking_infos[module_idx].canonical_exports(false).next().is_some())
  }

  /// The bindings that modules in other chunks import from each chunk, predicted from the imports
  /// of the modules instead of the cross-chunk link pass: the canonical symbols of named imports
  /// and re-exports, the exports of modules read through a namespace import, the wrappers
  /// (`require_*`, `init_*`) of imported or required wrapped modules, and the exports of entry
  /// modules, which their entry chunks re-export.
  fn bindings_imported_from_other_chunks(
    &self,
    chunk_graph: &ChunkGraph,
  ) -> IndexVec<ChunkIdx, FxHashSet<SymbolRef>> {
    let symbol_db = &self.link_output.symbol_db;
    let metas = &self.link_output.metas;
    let mut imported_bindings = index_vec![FxHashSet::default(); chunk_graph.chunk_table.len()];
    let mut add = |symbol_ref: SymbolRef, reading_chunk_idx: Option<ChunkIdx>| {
      let symbol_ref = symbol_db.canonical_ref_for(symbol_ref);
      if let Some(owner_chunk_idx) = chunk_graph.module_to_chunk[symbol_ref.owner]
        && reading_chunk_idx.is_some_and(|chunk_idx| chunk_idx != owner_chunk_idx)
      {
        imported_bindings[owner_chunk_idx].insert(symbol_ref);
      }
    };
    for module in self.link_output.module_table.modules.iter().filter_map(Module::as_normal) {
      let chunk_idx = chunk_graph.module_to_chunk[module.idx];
      if chunk_idx.is_none() {
        continue;
      }
      for (&local_ref, named_import) in &module.named_imports {
        add(local_ref, chunk_idx);
        // A namespace import reads the exports of the importee through member accesses in this
        // chunk, or through the namespace object in the chunk of the importee.
        if matches!(named_import.imported, Specifier::Star)
          && let Some(importee_idx) = module.import_records[named_import.record_idx].resolved_module
        {
          for (_, export) in metas[importee_idx].canonical_exports(true) {
            add(export.symbol_ref, chunk_idx);
            add(export.symbol_ref, chunk_graph.module_to_chunk[importee_idx]);
          }
        }
      }
      for record in &module.import_records {
        if matches!(record.kind, ImportKind::Import | ImportKind::Require)
          && let Some(wrapper_ref) =
            record.resolved_module.and_then(|importee_idx| metas[importee_idx].wrapper_ref)
        {
          add(wrapper_ref, chunk_idx);
        }
      }
      if self.link_output.entries.contains_key(&module.idx) {
        for (_, export) in metas[module.idx].canonical_exports(true) {
          add(export.symbol_ref, chunk_idx);
        }
      }
    }
    imported_bindings
  }

  /// Whether `module` can be the facade of the chunk `chunk_idx`, as in Rollup's
  /// `canModuleBeFacade`: other chunks import from the chunk only bindings that `module` exports.
  /// The runtime is placed later, and the folded chunk keeps the reason of the group
  /// (`CommonChunkMerge::inherit_group`), so the runtime does not move into it for other consumers.
  /// See internal-docs/code-splitting/implementation.md.
  fn can_module_be_facade(
    &self,
    module: ModuleIdx,
    chunk_idx: ChunkIdx,
    imported_bindings: &IndexVec<ChunkIdx, FxHashSet<SymbolRef>>,
  ) -> bool {
    let symbol_db = &self.link_output.symbol_db;
    let exports: FxHashSet<SymbolRef> = self.link_output.metas[module]
      .canonical_exports(true)
      .map(|(_, export)| symbol_db.canonical_ref_for(export.symbol_ref))
      .collect();
    imported_bindings[chunk_idx].iter().all(|symbol_ref| exports.contains(symbol_ref))
  }

  /// Finds empty dynamic entry chunks that should be merged with their target common chunks.
  /// Returns a tuple of (facade_eliminations, common_chunk_merges, emitted_chunk_groups).
  fn find_facade_chunk_merge_ops(
    &mut self,
    chunk_graph: &ChunkGraph,
    temp_chunk_opt_graph: &ChunkOptimizationGraph,
  ) -> (Vec<FacadeChunkElimination>, Vec<CommonChunkMerge>, FxHashMap<ChunkIdx, Vec<ChunkIdx>>) {
    let mut facade_eliminations = vec![];
    let mut common_chunk_merges = vec![];
    let mut emitted_chunk_groups: FxHashMap<ChunkIdx, Vec<ChunkIdx>> = FxHashMap::default();
    let temp_runtime_chunk_idx = chunk_graph.module_to_chunk[self.link_output.runtime.id()]
      .and_then(|idx| temp_chunk_opt_graph.to_temp_idx(idx));
    let mut imported_bindings = None;
    let module_table = &self.link_output.module_table;
    let layout_sensitive = StmtInfoMeta::ImportMeta
      | StmtInfoMeta::NonStaticDynamicImport
      | StmtInfoMeta::HasDummyRecord;
    for (from_chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      let ChunkKind::EntryPoint { meta, module } = chunk.kind else {
        continue;
      };
      let is_emitted_entry_chunk = if meta.contains(ChunkMeta::EmittedChunk) {
        if matches!(chunk.preserve_entry_signature, Some(PreserveEntrySignatures::AllowExtension))
          && chunk.file_name.is_none()
        {
          true
        } else {
          // If an emitted chunk has other `preserveEntrySignatures` values or an explicit
          // `fileName`, we can't optimize it. The facade chunk needs to be preserved.
          // See internal-docs/code-splitting/implementation.md.
          continue;
        }
      } else {
        false
      };
      if !chunk.modules.is_empty() {
        continue;
      }

      let Some(target_chunk_idx) = chunk_graph.module_to_chunk[module] else {
        continue;
      };
      let target_chunk = &chunk_graph.chunk_table[target_chunk_idx];
      let is_target_manual_chunk = matches!(
        target_chunk.chunk_reason_type.as_ref(),
        ChunkReasonType::ManualCodeSplitting { .. }
      );

      if meta.intersects(ChunkMeta::UserDefinedEntry) {
        if matches!(target_chunk.kind, ChunkKind::Common) {
          // Execution-isolation guard (issue #9463).
          //
          // Folding the common chunk *into* this user-defined entry chunk makes the
          // entry chunk eagerly run this entry's top-level (its `init_*` call)
          // whenever the chunk is loaded. If the common chunk also holds *another*
          // user-defined entry's module, that other entry would be forced to import
          // this entry chunk just to reach its own module — and would then run this
          // entry's side effects. e.g. loading entry `b` would trigger entry `a`'s
          // side effects. This happens when manual code splitting (a `codeSplitting`
          // group, possibly via `entriesAware` subgroup merging) lumps several
          // entries' modules into one shared chunk.
          //
          // Keep the thin facade in that case, so each entry imports the (wrapped)
          // shared chunk and runs only its own `init_*`. A shared chunk that holds
          // just this entry's module (plus non-entry deps a sibling genuinely
          // depends on) is still folded in, preserving the #5726 facade-elimination.
          let holds_other_user_entry = target_chunk.modules.iter().any(|&module_idx| {
            module_idx != module
              && self.link_output.user_defined_entry_modules.contains(&module_idx)
          });
          let can_merge = !holds_other_user_entry
            && match chunk.preserve_entry_signature {
              Some(PreserveEntrySignatures::Strict) => {
                self.can_merge_without_changing_entry_signature(chunk, &target_chunk.modules)
                  || (meta.is_pure_user_defined_entry()
                    && !is_target_manual_chunk
                    && self.options.format.is_esm()
                    && !self.options.is_strict_execution_order_enabled()
                    && target_chunk.bits.index_of_one().map(ChunkIdx::from_raw).all(|peer| {
                      peer == from_chunk_idx
                        || chunk_graph.chunk_table[peer]
                          .user_defined_entry_module(module_table)
                          .filter(|m| !m.import_records.is_empty())
                          .filter(|m| {
                            m.import_records.iter().all(|r| r.resolved_module == Some(module))
                          })
                          .and_then(|m| self.ast_table[m.idx].as_mut())
                          .is_some_and(|ast| is_reexport_body(&ast.program().body))
                    })
                    && target_chunk.modules.iter().all(|&idx| {
                      let meta = &self.link_output.metas[idx];
                      meta.wrap_kind().is_none()
                        && !meta.has_dynamic_exports
                        && module_table[idx].import_records().iter().all(|rec| {
                          rec.resolved_module.map_or(!rec.kind.is_static(), |dep| {
                            !module_table[dep].is_external()
                              && (!rec.kind.is_static()
                                || chunk_graph.module_to_chunk[dep] == Some(target_chunk_idx))
                          })
                        })
                        && !meta.stmt_info_included.index_of_one().any(|stmt| {
                          self.link_output.stmt_infos[idx][stmt].meta.intersects(layout_sensitive)
                        })
                    })
                    && self.can_module_be_facade(
                      module,
                      target_chunk_idx,
                      imported_bindings.get_or_insert_with(|| {
                        self.bindings_imported_from_other_chunks(chunk_graph)
                      }),
                    ))
              }
              _ => true,
            };
          if can_merge {
            // merge all common chunk modules into entry chunk
            // swap original from_chunk_idx and target_chunk_idx
            common_chunk_merges.push(CommonChunkMerge {
              from_chunk_idx: target_chunk_idx,
              to_chunk_idx: from_chunk_idx,
              inherit_group: false,
            });
          }
        }
        continue;
      }

      let is_target_pure_user_entry_chunk = matches!(target_chunk.kind, ChunkKind::EntryPoint { meta, module: _ } if meta.is_pure_user_defined_entry());
      let is_target_common_chunk = matches!(target_chunk.kind, ChunkKind::Common);
      // Six optimization scenarios (scenario 1 is handled above for user-defined entries):
      // 1. User-defined facade entry chunk merged with common chunk
      //    → Common chunk modules are moved into the entry chunk (handled above)
      // 2. Emitted chunk (AllowExtension) merged into manual code splitting group
      //    → Group by target chunk to detect export name conflicts before merging
      // 3. Dynamic entry chunk targeting a manual code splitting group with no other entry module,
      //    from which other chunks import only exports of the entry module
      //    → Group modules are moved into the entry chunk, which keeps the group's name
      // 4. Dynamic entry chunk merged into any other manual code splitting group
      //    → Directly merge, the facade chunk can be removed
      // 5. Dynamic entry chunk merged into user-defined entry chunk
      //    → Directly merge, the facade chunk can be removed
      // 6. Dynamic entry chunk merged into common chunk
      //    → Directly merge, the facade chunk can be removed
      if is_target_manual_chunk
        && !is_emitted_entry_chunk
        && !target_chunk.modules.iter().any(|&module_idx| {
          module_idx != module && self.link_output.entries.contains_key(&module_idx)
        })
        && self.can_module_be_facade(
          module,
          target_chunk_idx,
          imported_bindings
            .get_or_insert_with(|| self.bindings_imported_from_other_chunks(chunk_graph)),
        )
      {
        common_chunk_merges.push(CommonChunkMerge {
          from_chunk_idx: target_chunk_idx,
          to_chunk_idx: from_chunk_idx,
          inherit_group: true,
        });
      } else if is_target_manual_chunk && is_emitted_entry_chunk {
        emitted_chunk_groups.entry(target_chunk_idx).or_default().push(from_chunk_idx);
      } else if !is_emitted_entry_chunk {
        // Check if merging would create a circular dependency.
        // Translate chunk_graph indices to temp_chunk_graph indices, since the two
        // graphs may diverge once new common chunks are materialised.
        if temp_runtime_chunk_idx
          .and_then(|temp_runtime_idx| {
            let temp_target_idx = temp_chunk_opt_graph.to_temp_idx(target_chunk_idx)?;
            Some(temp_chunk_opt_graph.is_reachable(temp_runtime_idx, temp_target_idx))
          })
          // If runtime is not included before, it will not create circular dependency, because
          // the runtime module will be either included in the target chunk or in a separate chunk loaded before.
          // If either index has no temp counterpart, we conservatively allow the merge.
          .unwrap_or(false)
        {
          continue;
        }
        let reason = if is_target_manual_chunk {
          FacadeChunkEliminationReason::DynamicEntryMergedIntoManualGroup
        } else if is_target_pure_user_entry_chunk {
          FacadeChunkEliminationReason::DynamicEntryMergedIntoUserDefinedEntry
        } else if is_target_common_chunk {
          FacadeChunkEliminationReason::DynamicEntryMergedIntoCommonChunk
        } else {
          continue;
        };
        facade_eliminations.push(FacadeChunkElimination {
          reason,
          from_chunk_idx,
          to_chunk_idx: target_chunk_idx,
          entry_module_idx: module,
        });
      }
    }
    (facade_eliminations, common_chunk_merges, emitted_chunk_groups)
  }

  /// Batch process emitted chunk groups to detect export name conflicts.
  /// Chunks with conflicting export names need to keep their facade chunks.
  fn resolve_emitted_chunk_group_conflicts(
    &self,
    chunk_graph: &ChunkGraph,
    emitted_chunks_by_target: FxHashMap<ChunkIdx, Vec<ChunkIdx>>,
    facade_eliminations: &mut Vec<FacadeChunkElimination>,
  ) {
    for (target_chunk_idx, emitted_chunk_indices) in emitted_chunks_by_target {
      let Some(_target_chunk) = chunk_graph.chunk_table.get(target_chunk_idx) else {
        continue;
      };
      let mut emitted_entry_modules: Vec<(ChunkIdx, ModuleIdx)> = emitted_chunk_indices
        .iter()
        .filter_map(|item| {
          let chunk = chunk_graph.chunk_table.get(*item)?;
          let entry_module_idx = chunk.entry_module_idx()?;
          Some((*item, entry_module_idx))
        })
        .collect_vec();
      // Sort by reverse execution order to match the naming order in deconflict_chunk_symbol
      emitted_entry_modules.sort_by_cached_key(|(_idx, module_idx)| {
        std::cmp::Reverse(self.link_output.module_table[*module_idx].exec_order())
      });

      let mut allocated_export_by_name = FxHashMap::default();
      // If an emitted chunk exports a name that conflicts with an already allocated export,
      // its facade chunk cannot be removed.
      for (chunk_idx, entry_module_idx) in emitted_entry_modules {
        let module_meta = &self.link_output.metas[entry_module_idx];
        let needs_facade =
          module_meta.resolved_exports.iter().any(|(export_name, resolved_export)| {
            let canonical_ref =
              resolved_export.symbol_ref.canonical_ref(&self.link_output.symbol_db);
            match allocated_export_by_name.entry(export_name) {
              Entry::Occupied(occupied_entry) => canonical_ref != *occupied_entry.get(),
              Entry::Vacant(vacant_entry) => {
                vacant_entry.insert(canonical_ref);
                false
              }
            }
          });
        if !needs_facade {
          facade_eliminations.push(FacadeChunkElimination {
            reason: FacadeChunkEliminationReason::EmittedChunkMergedIntoManualGroup,
            entry_module_idx,
            from_chunk_idx: chunk_idx,
            to_chunk_idx: target_chunk_idx,
          });
        }
      }
    }
  }

  /// This optimization handles the case where a facade entry chunk (dynamic, emitted, or user-defined)
  /// has no modules of its own because all of its modules were moved to another chunk
  /// (e.g., a common chunk, manual code splitting group, or user-defined entry chunk).
  /// Instead of keeping an empty facade chunk, we rewrite references to point directly to the target chunk
  /// and ensure proper symbol inclusion.
  pub(super) fn optimize_facade_entry_chunks(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    index_splitting_info: &IndexSplittingInfo,
    input_base: &ArcStr,
    module_is_assigned: &mut IndexBitSet<ModuleIdx>,
    temp_chunk_opt_graph: &ChunkOptimizationGraph,
    used_symbol_refs_builder: &mut UsedSymbolRefsBuilder,
  ) {
    // Find empty dynamic entry chunks that should be merged with their target common chunks
    let (mut facade_eliminations, common_chunk_merges, emitted_chunk_groups) =
      self.find_facade_chunk_merge_ops(chunk_graph, temp_chunk_opt_graph);

    if facade_eliminations.is_empty()
      && common_chunk_merges.is_empty()
      && emitted_chunk_groups.is_empty()
    {
      return;
    }

    self.resolve_emitted_chunk_group_conflicts(
      chunk_graph,
      emitted_chunk_groups,
      &mut facade_eliminations,
    );

    let direct_same_chunk_source_modules =
      self.find_direct_same_chunk_source_phase_entries(chunk_graph, &facade_eliminations);

    for elimination in &facade_eliminations {
      if direct_same_chunk_source_modules.contains_key(&elimination.entry_module_idx) {
        continue;
      }
      self.narrow_namespace_stmt_to_used_symbols(
        elimination.entry_module_idx,
        used_symbol_refs_builder,
      );
    }

    self.replay_link_stage_inclusion(used_symbol_refs_builder, |context| {
      let mut needs_export_all_helper = false;
      for elimination in &facade_eliminations {
        let FacadeChunkElimination { reason, entry_module_idx, from_chunk_idx, to_chunk_idx } =
          elimination;
        // Point the entry module to related common chunk
        chunk_graph.entry_module_to_entry_chunk.remove(entry_module_idx);

        let Some(module) = context.modules[*entry_module_idx].as_normal() else {
          continue;
        };

        chunk_graph.entry_module_to_entry_chunk.insert(*entry_module_idx, *to_chunk_idx);
        let from_chunk = &chunk_graph.chunk_table[*from_chunk_idx];
        let ChunkKind::EntryPoint { meta: chunk_meta, .. } = from_chunk.kind else {
          // We don't have any optimization to merge common chunks into other chunks.
          continue;
        };

        chunk_graph.post_chunk_optimization_operations.insert(
          *from_chunk_idx,
          if chunk_meta.contains(ChunkMeta::EmittedChunk) {
            PostChunkOptimizationOperation::RemovedWithPreservedExports
          } else {
            PostChunkOptimizationOperation::Removed
          },
        );

        // If a chunk is not dynamically imported, we don't need to simulate a facade chunk.
        if !chunk_meta.contains(ChunkMeta::DynamicImported) {
          continue;
        }
        chunk_graph
          .common_chunk_exported_facade_chunk_namespace
          .entry(*to_chunk_idx)
          .or_default()
          .insert(*entry_module_idx);

        // Add debug info about eliminated facade chunk to target chunk
        if context.options.experimental.is_attach_debug_info_full() || context.options.devtools {
          let eliminated_chunk_name = chunk_graph.chunk_table[*from_chunk_idx]
            .name
            .as_ref()
            .map_or_else(|| "unnamed".to_string(), ArcStr::to_string);
          let module_stable_id = module.stable_id.to_string();
          chunk_graph.chunk_table[*to_chunk_idx].debug_info.push(
            ChunkDebugInfo::EliminatedFacadeChunk {
              chunk_name: eliminated_chunk_name,
              entry_module_id: module_stable_id,
              reason: *reason,
            },
          );
        }

        if direct_same_chunk_source_modules.contains_key(entry_module_idx) {
          continue;
        }
        if include_simulated_facade_namespace(context, *entry_module_idx) {
          let target_chunk = &mut chunk_graph.chunk_table[*to_chunk_idx];
          target_chunk.depended_runtime_helper.insert(RuntimeHelper::ExportAll);
          needs_export_all_helper = true;
        }
      }
      needs_export_all_helper
    });
    chunk_graph.direct_same_chunk_source_phase_defaults.extend(direct_same_chunk_source_modules);

    Self::apply_common_chunk_merges(chunk_graph, &common_chunk_merges);

    // The runtime stays in its own chunk until the final links exist.
    // See internal-docs/code-splitting/implementation.md#runtime-module-placement.
    self.extract_standalone_runtime_chunk(
      index_splitting_info,
      module_is_assigned,
      chunk_graph,
      input_base,
    );
  }

  /// Dynamic entries merged into a chunk where every live dynamic importer is a same-chunk
  /// `import.source()` that can read the module's local `default` export directly, so no simulated
  /// facade namespace object (`var x_exports = __exportAll(...)`) is needed. Recorded on
  /// `ChunkGraph::direct_same_chunk_source_phase_defaults` so deconfliction and finalization share
  /// the exact same decision.
  /// See internal-docs/source-phase-imports/implementation.md.
  fn find_direct_same_chunk_source_phase_entries(
    &self,
    chunk_graph: &ChunkGraph,
    facade_eliminations: &[FacadeChunkElimination],
  ) -> FxHashMap<ModuleIdx, SymbolRef> {
    if self.options.code_splitting.is_disabled() || self.options.is_strict_execution_order_enabled()
    {
      return FxHashMap::default();
    }
    let mut candidates: FxHashMap<ModuleIdx, (ChunkIdx, SymbolRef)> = FxHashMap::default();
    let dev_mode = self.options.is_dev_mode_enabled();
    let symbol_db = &self.link_output.symbol_db;

    for elimination in facade_eliminations {
      let ChunkKind::EntryPoint { meta: chunk_meta, .. } =
        chunk_graph.chunk_table[elimination.from_chunk_idx].kind
      else {
        continue;
      };
      if !chunk_meta.contains(ChunkMeta::DynamicImported) {
        continue;
      }
      let entry_idx = elimination.entry_module_idx;
      let Some(module) = self.link_output.module_table[entry_idx].as_normal() else {
        continue;
      };
      let meta = &self.link_output.metas[entry_idx];
      if !module.id.is_source_phase()
        || module.exports_kind != ExportsKind::Esm
        || !meta.wrap_kind().is_none()
        || meta.dynamic_defer_target
        || (dev_mode && is_lazy_proxy(&module.id))
        || chunk_graph.module_to_chunk[entry_idx] != Some(elimination.to_chunk_idx)
      {
        continue;
      }
      let Some(default_export) = meta.resolved_exports.get("default") else {
        continue;
      };
      if default_export.potentially_ambiguous_symbol_refs.is_some() {
        continue;
      }
      let canonical_ref = symbol_db.canonical_ref_for(default_export.symbol_ref);
      let resolved_ref = symbol_db.canonical_ref_resolving_namespace(default_export.symbol_ref);
      if resolved_ref != canonical_ref
        || resolved_ref.owner != entry_idx
        || meta.is_inlined_json_key(module, symbol_db, canonical_ref)
      {
        continue;
      }
      candidates.insert(entry_idx, (elimination.to_chunk_idx, canonical_ref));
    }

    if candidates.is_empty() {
      return FxHashMap::default();
    }

    for (importer_idx, module) in self.link_output.module_table.iter_enumerated() {
      let Some(module) = module.as_normal() else {
        continue;
      };
      if !self.link_output.metas[importer_idx].is_included {
        continue;
      }
      let importer_chunk = chunk_graph.module_to_chunk[importer_idx];
      for rec in &module.import_records {
        let Some(target) = rec.resolved_module else {
          continue;
        };
        let Some(&(host_chunk, _)) = candidates.get(&target) else {
          continue;
        };
        if !self.is_live_dynamic_import(importer_idx, rec, target) {
          continue;
        }
        if !rec.is_source_phase() || importer_chunk != Some(host_chunk) {
          candidates.remove(&target);
          if candidates.is_empty() {
            return FxHashMap::default();
          }
        }
      }
    }

    candidates.into_iter().map(|(module_idx, (_, default_ref))| (module_idx, default_ref)).collect()
  }

  /// Move modules from common chunks into facade entry chunks, then retarget
  /// all chunk-graph references that still point at the removed common chunk.
  fn apply_common_chunk_merges(
    chunk_graph: &mut ChunkGraph,
    common_chunk_merges: &[CommonChunkMerge],
  ) {
    for merge in common_chunk_merges {
      let from_chunk = &mut chunk_graph.chunk_table[merge.from_chunk_idx];
      let from_chunk_modules = std::mem::take(&mut from_chunk.modules);
      let from_chunk_debug_info = std::mem::take(&mut from_chunk.debug_info);
      let from_chunk_runtime_helper = std::mem::take(&mut from_chunk.depended_runtime_helper);
      let from_chunk_name = if merge.inherit_group { from_chunk.name.take() } else { None };
      let from_chunk_reason =
        merge.inherit_group.then(|| std::mem::take(&mut from_chunk.chunk_reason_type));
      for module_idx in &from_chunk_modules {
        chunk_graph.module_to_chunk[*module_idx] = Some(merge.to_chunk_idx);
      }
      let to_chunk = &mut chunk_graph.chunk_table[merge.to_chunk_idx];
      to_chunk.modules.extend(from_chunk_modules);
      to_chunk.debug_info.extend(from_chunk_debug_info);
      to_chunk.depended_runtime_helper.insert(from_chunk_runtime_helper);
      if from_chunk_name.is_some() {
        to_chunk.name = from_chunk_name;
      }
      if let Some(reason) = from_chunk_reason {
        to_chunk.chunk_reason_type = reason;
      }
      chunk_graph
        .post_chunk_optimization_operations
        .insert(merge.from_chunk_idx, PostChunkOptimizationOperation::Removed);

      // Retarget entry mappings that point at the removed chunk
      for entry_chunk_idx in chunk_graph.entry_module_to_entry_chunk.values_mut() {
        if *entry_chunk_idx == merge.from_chunk_idx {
          *entry_chunk_idx = merge.to_chunk_idx;
        }
      }

      // Retarget facade chunk namespace exports
      if let Some(modules) =
        chunk_graph.common_chunk_exported_facade_chunk_namespace.remove(&merge.from_chunk_idx)
      {
        chunk_graph
          .common_chunk_exported_facade_chunk_namespace
          .entry(merge.to_chunk_idx)
          .or_default()
          .extend(modules);
      }
    }
  }
}

fn is_reexport_body(body: &[Statement<'_>]) -> bool {
  !body.is_empty()
    && body.iter().all(|stmt| {
      matches!(stmt, Statement::ExportAllDeclaration(_) | Statement::ExportFromDeclaration(_))
    })
}
