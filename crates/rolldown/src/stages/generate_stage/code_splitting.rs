use std::{borrow::Cow, cmp::Ordering, collections::VecDeque, path::Path};

use crate::{
  chunk_graph::ChunkGraph,
  esm_init_obligations::{
    ObligationPurpose, WrappedEsmInitTarget, WrappedEsmInitTargetContext,
    collect_eager_order_cjs_carriers_for_consumer_local_route,
    collect_wrapped_esm_init_targets_for_import_record, import_record_has_live_binding_consumer,
    record_is_init_obligation,
  },
  stages::generate_stage::{
    chunk_ext::ChunkDebugExt,
    chunk_optimizer::{ChunkOptimizationGraph, RuntimeMergeCascade},
  },
  types::linking_metadata::{LinkingMetadata, LinkingMetadataVec},
  utils::chunk::normalize_preserve_entry_signature,
};
use arcstr::ArcStr;
use itertools::Itertools;
use oxc_index::{IndexVec, index_vec};
use rolldown_common::{
  Chunk, ChunkIdx, ChunkKind, ChunkMeta, EntryPointKind, ExportsKind, ImportKind, ImportRecordIdx,
  ImportRecordMeta, IndexModules, Module, ModuleId, ModuleIdx, ModuleNamespaceIncludedReason,
  ModuleTag, ModuleTagBitSet, ModuleTagRegistry, ModuleType, NormalModule, OutputExports,
  OutputFormat, PostChunkOptimizationOperation, PreserveEntrySignatures, ResolvedImportRecord,
  RetainedExportSymbols, SymbolRef, SymbolRefDb, UsedSymbolRefs, UsedSymbolRefsBuilder, WrapKind,
};
use rolldown_error::BuildResult;
use rolldown_std_utils::PathBufExt as _;
use rolldown_utils::{
  BitSet, IndexBitSet, commondir,
  index_vec_ext::IndexVecRefExt,
  indexmap::FxIndexMap,
  node_style_absolute,
  rayon::ParallelIterator,
  rustc_hash::{FxHashMapExt, FxHashSetExt},
};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{
  GenerateStage, chunk_ext::ChunkCreationReason, manual_code_splitting::ManualGroupPlan,
};

#[derive(Clone, Debug)]
pub struct SplittingInfo {
  pub bits: BitSet,
  pub share_count: u32,
  /// Module tags bitset. See internal-docs/module-tags/implementation.md
  pub tags_bit_set: ModuleTagBitSet,
}

pub type IndexSplittingInfo = IndexVec<ModuleIdx, SplittingInfo>;

struct EntryStarReachEdges {
  forward: IndexVec<ModuleIdx, Vec<(ModuleIdx, bool)>>,
  rev_eager_static: IndexVec<ModuleIdx, Vec<ModuleIdx>>,
}

impl GenerateStage<'_> {
  #[tracing::instrument(level = "debug", skip_all)]
  pub async fn generate_chunks(
    &mut self,
    used_symbol_refs_builder: &mut UsedSymbolRefsBuilder,
  ) -> BuildResult<ChunkGraph> {
    // Count total entry points (not unique modules) to handle duplicates correctly
    let entries_len: u32 = self
      .link_output
      .entries
      .values()
      .map(Vec::len)
      .sum::<usize>()
      .try_into()
      .expect("Too many entries, u32 overflowed.");
    let mut chunk_graph = ChunkGraph::new(self.link_output.module_table.modules.len());
    let pre_chunk_order_state = self.pre_chunk_order_state(used_symbol_refs_builder);
    chunk_graph.chunk_table.chunks.reserve(entries_len as usize);

    let mut index_splitting_info: IndexSplittingInfo = oxc_index::index_vec![SplittingInfo {
        bits: BitSet::new(entries_len),
        share_count: 0,
        tags_bit_set: ModuleTagBitSet::default(),
      }; self.link_output.module_table.modules.len()];
    let mut bits_to_chunk = FxHashMap::with_capacity(entries_len as usize);

    let input_base = ArcStr::from(
      self
        .get_common_dir_of_all_modules(self.link_output.module_table.modules.as_vec())
        .unwrap_or_default(),
    );
    if self.options.preserve_modules {
      let modules_len = self
        .link_output
        .module_table
        .modules
        .len()
        .try_into()
        .expect("Entry length exceeds u32::MAX");
      // Module indices follow the order in which modules finished loading, so the chunks are created
      // in execution order instead. Their order decides which of two identical chunks keeps the
      // hashed file name.
      let mut modules = self.link_output.module_table.modules.iter_enumerated().collect::<Vec<_>>();
      modules.sort_by_key(|(_, module)| module.exec_order());
      for (idx, module) in modules {
        let Module::Normal(module) = module else {
          continue;
        };
        let matched_entry =
          self.link_output.entries.get(&module.idx).and_then(|entries| entries.first());
        if !self.link_output.metas[module.idx].is_included {
          continue;
        }

        let count = idx.raw();
        let mut bits = BitSet::new(modules_len);
        bits.set_bit(count);
        let mut chunk = Chunk::new(
          matched_entry.and_then(|item| item.name.clone()),
          matched_entry.and_then(|item| item.file_name.clone()),
          bits.clone(),
          vec![],
          ChunkKind::EntryPoint {
            meta: {
              let mut meta = ChunkMeta::default();
              meta.set(
                ChunkMeta::UserDefinedEntry,
                matched_entry
                  .map(|entry_point| matches!(entry_point.kind, EntryPointKind::UserDefined))
                  .unwrap_or(false),
              );
              meta.set(ChunkMeta::DynamicImported, !module.dynamic_importers.is_empty());
              meta.set(
                ChunkMeta::EmittedChunk,
                matched_entry
                  .map(|entry_point| entry_point.kind.is_emitted_user_defined())
                  .unwrap_or(false),
              );
              meta
            },
            module: module.idx,
          },
          input_base.clone(),
          // The preserve_entry_signatures has no effect when `preserve_modules` is enabled.
          None,
        );
        chunk.add_creation_reason(
          ChunkCreationReason::PreserveModules {
            is_user_defined_entry: self
              .link_output
              .user_defined_entry_modules
              .contains(&module.idx),
            module_stable_id: &module.stable_id,
          },
          self.options,
        );
        let chunk_idx = chunk_graph.add_chunk(chunk);
        if let Some(entries) = self.link_output.entries.get(&module.idx) {
          for entry in entries {
            if let Some(reference_ids) = self.link_output.entry_point_to_reference_ids.get(entry) {
              chunk_graph
                .chunk_idx_to_reference_ids
                .entry(chunk_idx)
                .or_default()
                .extend(reference_ids.iter().cloned());
            }
          }
        }
        chunk_graph.add_module_to_chunk(
          module.idx,
          chunk_idx,
          self.link_output.metas[module.idx].depended_runtime_helper,
        );
        // bits_to_chunk.insert(bits, chunk); // This line is intentionally commented out because `bits_to_chunk` is not used in this loop. It is updated elsewhere in the `init_entry_point` and `split_chunks` methods.
        chunk_graph.entry_module_to_entry_chunk.entry(module.idx).or_insert(chunk_idx);
      }
    } else {
      self.init_entry_point(&mut chunk_graph, &mut bits_to_chunk, entries_len, &input_base);

      self
        .split_chunks(
          &mut index_splitting_info,
          &mut chunk_graph,
          &mut bits_to_chunk,
          &input_base,
          used_symbol_refs_builder,
          &pre_chunk_order_state,
        )
        .await?;
    }
    // Before the merge of the external import symbols: it groups the symbols by chunk.
    self.split_modules_before_deferred_imports(&mut chunk_graph);
    self.merge_external_import_symbols(&chunk_graph, used_symbol_refs_builder);

    chunk_graph.sort_chunk_modules(self.link_output, self.options);

    self.assign_chunk_exec_orders(&mut chunk_graph);
    chunk_graph.rebuild_sorted_chunk_idx_vec(false);

    Ok(chunk_graph)
  }

  /// Assign each live chunk a render `exec_order` from the execution order of its lead module, so
  /// that both `sorted_chunk_idx_vec` and the cross-chunk import sort (`compute_cross_chunk_links`)
  /// reflect real evaluation order. A `Common` chunk keys on `modules[0]` — the lowest-`exec_order`
  /// module after `sort_chunk_modules`. An `EntryPoint` chunk keys on `entry_chunk_exec_order`,
  /// which skips the runtime module, so hosting the runtime does not move it.
  ///
  /// This keying is sensitive to chunk *membership*: the runtime module has `exec_order` 0 and
  /// `sort_chunk_modules` always places it first, so any chunk hosting the runtime keys on 0. The
  /// provisional call in `generate_chunks` runs before the post-chunking
  /// `sweep_unused_runtime_module`, so a still-live chunk the sweep later strips the runtime out of
  /// would otherwise keep an `exec_order` derived from a module it no longer contains — sorting
  /// ahead of chunks it should follow. When the runtime sweep removes the runtime,
  /// `finalize_chunk_plan` recomputes live chunk order from the current layout.
  ///
  /// `renumber_live_chunks` (after order-wrap
  /// lowering) merely *compacts* existing `exec_order` values to close tombstone gaps; it never
  /// re-derives them from `modules[0]`. The two compose by last-writer-wins: the re-run happens after
  /// lowering, so when the sweep removes the runtime it re-derives every live chunk's order from its
  /// current `modules[0]`, producing a dense, correctly-keyed order that supersedes any earlier
  /// `renumber_live_chunks` compaction. (They rarely both fire anyway, for two different reasons:
  /// an order wrapper's synthetic statements keep `required_runtime_helpers()` non-empty, which
  /// skips the sweep outright, while the empty-plan facade path leaves that set empty and is
  /// instead stopped inside the sweep — an empty plan makes the `plan.modules()` collection in
  /// `create_order_wrap_entry_facades` contribute nothing, leaving only its two
  /// `wrap_kind() != WrapKind::None` filters, and such an entry always force-includes a wrapper
  /// statement referencing `__commonJS`/`__esm`, so `runtime_helpers_still_demanded` keeps the
  /// runtime.)
  ///
  /// The esbuild-style `Chunk#bits` sort is intentionally avoided: `Chunk#bits` is not stably
  /// ordered (e.g. `BitSet(0) 00000001_00000000` > `BitSet(8) 00000000_00000001`), so it cannot fix
  /// the relative order of dynamic and common chunks. `Chunk#exec_order` is both cheaper and stable,
  /// and guarantees entry chunks precede others, static chunks precede dynamic ones, and every chunk
  /// has a stable order at the per-entry-chunk level.
  pub(super) fn assign_chunk_exec_orders(&self, chunk_graph: &mut ChunkGraph) {
    let module_to_chunk = &chunk_graph.module_to_chunk;
    chunk_graph
      .chunk_table
      .iter_mut_enumerated()
      .filter(|(chunk_idx, _chunk)| {
        chunk_graph.post_chunk_optimization_operations.get(chunk_idx).copied()
          != Some(PostChunkOptimizationOperation::Removed)
      })
      .sorted_by(|(ai, a), (bi, b)| {
        let a_should_be_first = Ordering::Less;
        let b_should_be_first = Ordering::Greater;

        match (&a.kind, &b.kind) {
          (
            ChunkKind::EntryPoint { module: a_module_id, .. },
            ChunkKind::EntryPoint { module: b_module_id, .. },
          ) => self
            .entry_chunk_exec_order(module_to_chunk, *ai, a, *a_module_id)
            .cmp(&self.entry_chunk_exec_order(module_to_chunk, *bi, b, *b_module_id)),
          (ChunkKind::EntryPoint { module: a_module_id, .. }, ChunkKind::Common) => {
            let a_module_exec_order =
              self.entry_chunk_exec_order(module_to_chunk, *ai, a, *a_module_id);
            let b_chunk_first_module_exec_order =
              self.link_output.module_table[b.modules[0]].exec_order();
            if a_module_exec_order == b_chunk_first_module_exec_order {
              a_should_be_first
            } else {
              a_module_exec_order.cmp(&b_chunk_first_module_exec_order)
            }
          }
          (ChunkKind::Common, ChunkKind::EntryPoint { module: b_module_id, .. }) => {
            let b_module_exec_order =
              self.entry_chunk_exec_order(module_to_chunk, *bi, b, *b_module_id);
            let a_chunk_first_module_exec_order =
              self.link_output.module_table[a.modules[0]].exec_order();
            if a_chunk_first_module_exec_order == b_module_exec_order {
              b_should_be_first
            } else {
              a_chunk_first_module_exec_order.cmp(&b_module_exec_order)
            }
          }
          (ChunkKind::Common, ChunkKind::Common) => {
            let a_chunk_first_module_exec_order =
              self.link_output.module_table[a.modules[0]].exec_order();
            let b_chunk_first_module_exec_order =
              self.link_output.module_table[b.modules[0]].exec_order();
            a_chunk_first_module_exec_order.cmp(&b_chunk_first_module_exec_order)
          }
        }
      })
      .enumerate()
      .for_each(|(i, (_chunk_idx, chunk))| {
        chunk.exec_order = i.try_into().expect("Too many chunks, u32 overflowed.");
      });
  }

  /// The key of an `EntryPoint` chunk in `assign_chunk_exec_orders`: the earlier of its entry
  /// module and its first non-runtime module. A chunk whose entry module is in another chunk keys
  /// on its entry module.
  pub(super) fn entry_chunk_exec_order(
    &self,
    module_to_chunk: &IndexVec<ModuleIdx, Option<ChunkIdx>>,
    chunk_idx: ChunkIdx,
    chunk: &Chunk,
    entry_module_idx: ModuleIdx,
  ) -> u32 {
    let module_table = &self.link_output.module_table;
    let runtime_idx = self.link_output.runtime.id();
    let entry_exec_order = module_table[entry_module_idx].exec_order();
    if module_to_chunk[entry_module_idx] != Some(chunk_idx) {
      return entry_exec_order;
    }
    chunk
      .modules
      .iter()
      .find(|&&module_idx| module_idx != runtime_idx)
      .map_or(entry_exec_order, |&first_module_idx| {
        entry_exec_order.min(module_table[first_module_idx].exec_order())
      })
  }

  /// Merge symbols that import the same binding from the same external module, now that chunk
  /// assignment is known. Merging is strictly per chunk: the canonical symbol of a group always
  /// stays inside the chunk that declares its members, so every chunk keeps rendering its own
  /// `import ... from 'ext'` statement and cross-chunk references keep flowing through the
  /// regular cross-chunk import/export machinery (the constraint behind #3405).
  fn merge_external_import_symbols(
    &mut self,
    chunk_graph: &ChunkGraph,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) {
    // Merge external import namespaces at chunk level.
    for symbol_set in self.link_output.external_import_namespace_merger.values() {
      for (_, mut group) in symbol_set
        .iter()
        .filter_map(|item| {
          let module = self.link_output.module_table[item.owner].as_normal()?;
          self.link_output.metas[module.idx].is_included.then_some(item)
        })
        .into_group_map_by(|item| {
          chunk_graph.module_to_chunk[item.owner].expect("should have chunk idx")
        })
      {
        if group.len() <= 1 {
          continue;
        }
        group.sort_unstable_by_key(|item| self.link_output.module_table[item.owner].exec_order());
        let Some(idx) = group.iter().position(|item| used_symbol_refs_builder.contains(item))
        else {
          continue;
        };
        // In the extreme case, idx would eq to group.len() - 1, which means the first symbol is the only one that is used.
        // `idx + 1` would eq to len of the group, the iteration is still safe,
        // https://play.rust-lang.org/?version=stable&mode=debug&edition=2024&gist=38bb53e79b4f7aaa73ef9d6b4cfb3cc2
        for symbol in &group[idx + 1..] {
          self.link_output.symbol_db.link(**symbol, *group[idx]);
        }
      }
    }

    // Merge external source phase imports at chunk level. Like a `default` import, a source has no
    // intrinsic name, so pick the binding with the smallest `(exec_order, name)`.
    for symbol_set in self.link_output.external_import_source_merger.values() {
      for (_, mut group) in symbol_set
        .iter()
        .copied()
        .filter(|item| {
          self.link_output.metas[item.owner].is_included && used_symbol_refs_builder.contains(item)
        })
        .into_group_map_by(|item| {
          chunk_graph.module_to_chunk[item.owner].expect("should have chunk idx")
        })
      {
        if group.len() <= 1 {
          continue;
        }
        group.sort_unstable_by_key(|item| {
          (
            self.link_output.module_table[item.owner].exec_order(),
            item.name(&self.link_output.symbol_db),
            item.symbol,
          )
        });
        let target = group[0];
        for symbol in &group[1..] {
          self.link_output.symbol_db.link(*symbol, target);
        }
      }
    }
  }

  #[expect(clippy::too_many_lines)]
  pub fn ensure_lazy_module_initialization_order(&self, chunk_graph: &mut ChunkGraph) {
    // Prepends `init` to `recipient`, keeping the recipient's own wrapped imports that run before
    // it ahead of the moved call.
    fn push_init(
      recipient: ModuleIdx,
      init: (ModuleIdx, ImportRecordIdx),
      self_inserts: &mut Vec<(ModuleIdx, ImportRecordIdx)>,
      insert_map: &mut FxHashMap<ModuleIdx, Vec<(ModuleIdx, ImportRecordIdx)>>,
      remove_map: &mut FxHashMap<ModuleIdx, Vec<ImportRecordIdx>>,
    ) {
      for (donor, rec_idx) in self_inserts.drain(..) {
        insert_map.entry(recipient).or_default().push((donor, rec_idx));
        remove_map.entry(donor).or_default().push(rec_idx);
      }
      insert_map.entry(recipient).or_default().push(init);
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FirstImportState {
      Unseen,
      Single(ModuleIdx),
      Conflict,
    }

    impl FirstImportState {
      fn record(&mut self, module: ModuleIdx) {
        *self = match *self {
          Self::Unseen => Self::Single(module),
          Self::Single(existing) if existing == module => Self::Single(existing),
          Self::Single(_) | Self::Conflict => Self::Conflict,
        };
      }

      fn single(self) -> Option<ModuleIdx> {
        match self {
          Self::Single(module) => Some(module),
          Self::Unseen | Self::Conflict => None,
        }
      }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CachedWalkScope {
      None,
      SelfChunk(ChunkIdx),
      FullChunk(ChunkIdx),
    }

    // Pruned, early-stopping preorder DFS over eager imports for candidate ranking.
    // Restricts traversal to chunks that can still reach an unvisited target (preserving exact
    // preorder among targets because vertices outside that backward-reachable closure cannot reach
    // any vertex inside it) and reuses flat O(M + C) buffers across all chunks.
    struct RankWalker {
      unassigned_chunk: ChunkIdx,
      eager_consumers: IndexVec<ChunkIdx, Vec<ChunkIdx>>,
      allowed_chunk_gen: IndexVec<ChunkIdx, u32>,
      allowed_stamp: u32,
      chunk_target_counts: IndexVec<ChunkIdx, u32>,
      target_chunks: Vec<ChunkIdx>,
      bfs_queue: Vec<ChunkIdx>,
      visited_gen: IndexVec<ModuleIdx, u32>,
      visit_stamp: u32,
      target_gen: IndexVec<ModuleIdx, u32>,
      target_stamp: u32,
      dfs_stack: Vec<(ModuleIdx, usize)>,
      cached_scope: CachedWalkScope,
      cached_stamp: u32,
    }

    impl RankWalker {
      fn new(chunk_graph: &ChunkGraph, modules: &IndexModules, dynamic_is_eager: bool) -> Self {
        let chunk_count = chunk_graph.chunk_table.len();
        let unassigned_chunk = ChunkIdx::new(chunk_count);
        let module_to_chunk = &chunk_graph.module_to_chunk;
        let mut eager_consumers: IndexVec<ChunkIdx, Vec<ChunkIdx>> =
          index_vec![Vec::new(); chunk_count + 1];
        let mut seen_dst_gen: IndexVec<ChunkIdx, u32> = index_vec![0; chunk_count + 1];
        let mut stamp = 0u32;

        let mut add_edges_from_module =
          |src: ChunkIdx,
           module_idx: ModuleIdx,
           stamp: u32,
           seen_dst_gen: &mut IndexVec<ChunkIdx, u32>| {
            let Some(module) = modules[module_idx].as_normal() else { return };
            for rec in &module.import_records {
              if !(rec.kind.is_static() || (dynamic_is_eager && rec.kind.is_dynamic())) {
                continue;
              }
              let Some(target) = rec.resolved_module else { continue };
              if !matches!(modules[target], Module::Normal(_)) {
                continue;
              }
              let dst = module_to_chunk[target].unwrap_or(unassigned_chunk);
              if src != dst && seen_dst_gen[dst] != stamp {
                seen_dst_gen[dst] = stamp;
                eager_consumers[dst].push(src);
              }
            }
          };

        for (src, chunk) in chunk_graph.chunk_table.iter_enumerated() {
          stamp += 1;
          for &module_idx in &chunk.modules {
            add_edges_from_module(src, module_idx, stamp, &mut seen_dst_gen);
          }
        }
        stamp += 1;
        for (module_idx, assigned_chunk) in module_to_chunk.iter_enumerated() {
          if assigned_chunk.is_none() {
            add_edges_from_module(unassigned_chunk, module_idx, stamp, &mut seen_dst_gen);
          }
        }

        Self {
          unassigned_chunk,
          eager_consumers,
          allowed_chunk_gen: index_vec![0; chunk_count + 1],
          allowed_stamp: 0,
          chunk_target_counts: index_vec![0; chunk_count + 1],
          target_chunks: Vec::new(),
          bfs_queue: Vec::new(),
          visited_gen: index_vec![0; modules.len()],
          visit_stamp: 0,
          target_gen: index_vec![0; modules.len()],
          target_stamp: 0,
          dfs_stack: Vec::new(),
          cached_scope: CachedWalkScope::None,
          cached_stamp: 0,
        }
      }

      #[inline]
      fn chunk_of(
        &self,
        module_idx: ModuleIdx,
        module_to_chunk: &IndexVec<ModuleIdx, Option<ChunkIdx>>,
      ) -> ChunkIdx {
        module_to_chunk[module_idx].unwrap_or(self.unassigned_chunk)
      }

      fn mark_allowed_chunks(&mut self) {
        self.allowed_stamp += 1;
        let stamp = self.allowed_stamp;
        self.bfs_queue.clear();
        for &chunk_idx in &self.target_chunks {
          if self.chunk_target_counts[chunk_idx] > 0 && self.allowed_chunk_gen[chunk_idx] != stamp {
            self.allowed_chunk_gen[chunk_idx] = stamp;
            self.bfs_queue.push(chunk_idx);
          }
        }
        while let Some(current) = self.bfs_queue.pop() {
          for &consumer in &self.eager_consumers[current] {
            if self.allowed_chunk_gen[consumer] != stamp {
              self.allowed_chunk_gen[consumer] = stamp;
              self.bfs_queue.push(consumer);
            }
          }
        }
      }

      fn reset_target_counts(&mut self) {
        for &chunk_idx in &self.target_chunks {
          self.chunk_target_counts[chunk_idx] = 0;
        }
      }

      // Walks static (and, when code splitting is disabled, dynamic) imports in preorder from
      // `root`, calling `on_target(module, rank)` for each module in `targets` reached.
      // `exec_order` numbers a module when the walk leaves it, which puts the inner member of a
      // cycle first, while a `require` cycle starts at the member the walk enters first.
      fn walk_from_root<I, F>(
        &mut self,
        root: ModuleIdx,
        targets: I,
        modules: &IndexModules,
        module_to_chunk: &IndexVec<ModuleIdx, Option<ChunkIdx>>,
        dynamic_is_eager: bool,
        mut on_target: F,
      ) where
        I: IntoIterator<Item = ModuleIdx>,
        F: FnMut(ModuleIdx, u32),
      {
        self.target_stamp += 1;
        let target_stamp = self.target_stamp;
        self.target_chunks.clear();
        let mut remaining = 0usize;
        for target in targets {
          if self.target_gen[target] != target_stamp {
            self.target_gen[target] = target_stamp;
            remaining += 1;
            let c = self.chunk_of(target, module_to_chunk);
            if self.chunk_target_counts[c] == 0 {
              self.target_chunks.push(c);
            }
            self.chunk_target_counts[c] += 1;
          }
        }
        if remaining == 0 {
          return;
        }

        self.mark_allowed_chunks();
        let root_chunk = self.chunk_of(root, module_to_chunk);
        if self.allowed_chunk_gen[root_chunk] != self.allowed_stamp {
          self.reset_target_counts();
          return;
        }

        self.visit_stamp += 1;
        let visit_stamp = self.visit_stamp;
        self.visited_gen[root] = visit_stamp;
        let mut next_rank = 1u32;
        if self.target_gen[root] == target_stamp {
          on_target(root, 0);
          remaining -= 1;
          self.chunk_target_counts[root_chunk] -= 1;
          if remaining == 0 {
            self.reset_target_counts();
            return;
          }
          if self.chunk_target_counts[root_chunk] == 0 {
            self.mark_allowed_chunks();
            if self.allowed_chunk_gen[root_chunk] != self.allowed_stamp {
              self.reset_target_counts();
              return;
            }
          }
        }

        self.dfs_stack.clear();
        self.dfs_stack.push((root, 0));
        while let Some(&(idx, mut next_rec)) = self.dfs_stack.last() {
          let Some(module) = modules[idx].as_normal() else {
            self.dfs_stack.pop();
            continue;
          };
          let mut child = None;
          let mut shrunk = false;
          while next_rec < module.import_records.len() {
            let rec = &module.import_records[ImportRecordIdx::new(next_rec)];
            next_rec += 1;
            if !(rec.kind.is_static() || (dynamic_is_eager && rec.kind.is_dynamic())) {
              continue;
            }
            let Some(target) = rec.resolved_module else { continue };
            if !matches!(modules[target], Module::Normal(_)) {
              continue;
            }
            let target_chunk = self.chunk_of(target, module_to_chunk);
            if self.allowed_chunk_gen[target_chunk] != self.allowed_stamp
              || self.visited_gen[target] == visit_stamp
            {
              continue;
            }
            self.visited_gen[target] = visit_stamp;
            let rank = next_rank;
            next_rank += 1;
            if self.target_gen[target] == target_stamp {
              on_target(target, rank);
              remaining -= 1;
              self.chunk_target_counts[target_chunk] -= 1;
              if remaining == 0 {
                self.dfs_stack.clear();
                self.reset_target_counts();
                return;
              }
              if self.chunk_target_counts[target_chunk] == 0 {
                self.mark_allowed_chunks();
                shrunk = true;
              }
            }
            child = Some((target, target_chunk));
            break;
          }
          let top = self.dfs_stack.len() - 1;
          self.dfs_stack[top].1 = next_rec;
          match child {
            Some((child, child_chunk)) => {
              if self.allowed_chunk_gen[child_chunk] == self.allowed_stamp {
                self.dfs_stack.push((child, 0));
              } else if shrunk {
                while self.dfs_stack.last().is_some_and(|&(f_idx, _)| {
                  self.allowed_chunk_gen[self.chunk_of(f_idx, module_to_chunk)]
                    != self.allowed_stamp
                }) {
                  self.dfs_stack.pop();
                }
              }
            }
            None => {
              self.dfs_stack.pop();
            }
          }
        }
        self.reset_target_counts();
      }
    }

    if self.options.is_strict_execution_order_enabled() {
      // If `strict_execution_order` is enabled, the lazy module initialization order is already
      // guaranteed.
      return;
    }
    if !self.link_output.metas.iter().any(|meta| !meta.wrap_kind().is_none()) {
      return;
    }
    // A build that keeps the deferral of `import defer` wraps each module of a deferred closure. A
    // deferred record evaluates nothing, and a wrapped importer can come early in chunk order but
    // run late. Thus the init position of a wrapped module is the record that starts it in an eager
    // walk. See `js_import_order`.
    let keeps_deferral = self.options.experimental.is_import_defer_enabled()
      && self.link_output.metas.iter().any(|meta| meta.wrapped_by_import_defer);
    let modules = &self.link_output.module_table.modules;
    let chunk_count = chunk_graph.chunk_table.len();
    let module_count = modules.len();
    let mut module_seen_gen: IndexVec<ModuleIdx, u32> = index_vec![0; module_count];
    let mut mod_gen = 0u32;
    let common_roots = |chunk: &Chunk,
                        entry: Option<ModuleIdx>,
                        module_seen_gen: &mut IndexVec<ModuleIdx, u32>,
                        mod_gen: &mut u32|
     -> Vec<ModuleIdx> {
      *mod_gen += 1;
      let stamp = *mod_gen;
      for &idx in &chunk.modules {
        let Some(importer) = modules[idx].as_normal() else { continue };
        for rec in &importer.import_records {
          // A back edge revisits a module already being evaluated. Counting it as a
          // parent would remove the entry into a cycle from the chunk's roots.
          if rec.kind == ImportKind::Import
            && let Some(target) = rec.resolved_module
            && entry != Some(target)
            && modules[target].exec_order() < importer.exec_order
          {
            module_seen_gen[target] = stamp;
          }
        }
      }
      let mut roots: Vec<ModuleIdx> =
        chunk.modules.iter().copied().filter(|&idx| module_seen_gen[idx] != stamp).collect();
      roots.sort_unstable_by_key(|idx| modules[*idx].exec_order());
      roots
    };

    // The chunks that statically import one of a chunk's modules (sorted and deduplicated).
    let mut consumers: IndexVec<ChunkIdx, Vec<ChunkIdx>> = index_vec![Vec::new(); chunk_count];
    let mut imports_chunks: IndexVec<ChunkIdx, Vec<ChunkIdx>> = index_vec![Vec::new(); chunk_count];
    let mut in_degree: IndexVec<ChunkIdx, u32> = index_vec![0; chunk_count];
    let mut chunk_seen_gen: IndexVec<ChunkIdx, u32> = index_vec![0; chunk_count];
    let mut chunk_gen = 0u32;
    let entry_chunk_module: IndexVec<ChunkIdx, Option<ModuleIdx>> = chunk_graph
      .chunk_table
      .iter()
      .map(|chunk| match chunk.kind {
        ChunkKind::EntryPoint { module, .. } => Some(module),
        ChunkKind::Common => None,
      })
      .collect();
    for (consumer_idx, consumer) in chunk_graph.chunk_table.iter_enumerated() {
      if !chunk_graph.chunk_is_live(consumer_idx) {
        continue;
      }
      chunk_gen += 1;
      for &module_idx in &consumer.modules {
        let Some(module) = modules[module_idx].as_normal() else { continue };
        for rec in &module.import_records {
          if rec.kind != ImportKind::Import {
            continue;
          }
          let Some(target) = rec.resolved_module else { continue };
          let Some(target_chunk) = chunk_graph.module_to_chunk[target] else { continue };
          if target_chunk != consumer_idx && chunk_seen_gen[target_chunk] != chunk_gen {
            chunk_seen_gen[target_chunk] = chunk_gen;
            consumers[target_chunk].push(consumer_idx);
            imports_chunks[consumer_idx].push(target_chunk);
            in_degree[target_chunk] += 1;
          }
        }
      }
    }

    // The module that every chunk importing a chunk imports first is an entry of that chunk: the
    // eager walk of the chunk starts there, even when a module of the chunk also imports it. A
    // chunk that reaches a module directly decides when that module runs in this chunk, which the
    // internal importer's order does not capture.
    let mut chunk_roots: IndexVec<ChunkIdx, Vec<ModuleIdx>> = index_vec![Vec::new(); chunk_count];
    {
      // Records, for each chunk a chunk's static imports leave for, the first module of that chunk
      // the walk reaches. The walk follows the chunk's own modules from its roots, depth-first in
      // import order, so an import that leaves the chunk is seen where the evaluation enters it.
      #[expect(clippy::too_many_arguments)]
      fn record_first_imports(
        chunk_idx: ChunkIdx,
        roots: &[ModuleIdx],
        modules: &IndexModules,
        module_to_chunk: &IndexVec<ModuleIdx, Option<ChunkIdx>>,
        first_import: &mut IndexVec<ChunkIdx, FirstImportState>,
        visited_gen: &mut IndexVec<ModuleIdx, u32>,
        visit_stamp: u32,
        seen_target_gen: &mut IndexVec<ChunkIdx, u32>,
        target_stamp: u32,
        stack: &mut Vec<(ModuleIdx, usize)>,
      ) {
        stack.clear();
        for &root in roots {
          if visited_gen[root] == visit_stamp {
            continue;
          }
          visited_gen[root] = visit_stamp;
          stack.push((root, 0));
          while let Some(&(idx, mut next_rec)) = stack.last() {
            let Some(module) = modules[idx].as_normal() else {
              stack.pop();
              continue;
            };
            let mut child = None;
            while next_rec < module.import_records.len() {
              let rec = &module.import_records[ImportRecordIdx::new(next_rec)];
              next_rec += 1;
              if rec.kind != ImportKind::Import {
                continue;
              }
              let Some(target) = rec.resolved_module else { continue };
              let Some(target_chunk) = module_to_chunk[target] else { continue };
              if target_chunk == chunk_idx {
                if visited_gen[target] != visit_stamp {
                  visited_gen[target] = visit_stamp;
                  child = Some(target);
                  break;
                }
              } else if seen_target_gen[target_chunk] != target_stamp {
                seen_target_gen[target_chunk] = target_stamp;
                first_import[target_chunk].record(target);
              }
            }
            let top = stack.len() - 1;
            stack[top].1 = next_rec;
            match child {
              Some(child) => stack.push((child, 0)),
              None => {
                stack.pop();
              }
            }
          }
        }
      }

      let mut first_import: IndexVec<ChunkIdx, FirstImportState> =
        index_vec![FirstImportState::Unseen; chunk_count];
      let mut walked: IndexVec<ChunkIdx, bool> = index_vec![false; chunk_count];
      let mut queue: VecDeque<ChunkIdx> = VecDeque::new();
      let mut stack: Vec<(ModuleIdx, usize)> = Vec::new();
      for chunk_idx in (0..chunk_count).map(ChunkIdx::new) {
        if chunk_graph.chunk_is_live(chunk_idx) && in_degree[chunk_idx] == 0 {
          queue.push_back(chunk_idx);
        }
      }
      // A common chunk starts at the module its consumers enter it through, so walk a chunk after
      // the chunks that import it (Kahn's topological order).
      while let Some(chunk_idx) = queue.pop_front() {
        walked[chunk_idx] = true;
        let chunk = &chunk_graph.chunk_table[chunk_idx];
        let roots = match entry_chunk_module[chunk_idx] {
          Some(module) => vec![module],
          None => common_roots(
            chunk,
            first_import[chunk_idx].single(),
            &mut module_seen_gen,
            &mut mod_gen,
          ),
        };
        mod_gen += 1;
        chunk_gen += 1;
        record_first_imports(
          chunk_idx,
          &roots,
          modules,
          &chunk_graph.module_to_chunk,
          &mut first_import,
          &mut module_seen_gen,
          mod_gen,
          &mut chunk_seen_gen,
          chunk_gen,
          &mut stack,
        );
        chunk_roots[chunk_idx] = roots;
        for &target_chunk in &imports_chunks[chunk_idx] {
          in_degree[target_chunk] -= 1;
          if in_degree[target_chunk] == 0 && chunk_graph.chunk_is_live(target_chunk) {
            queue.push_back(target_chunk);
          }
        }
      }
      // Chunks whose importers form a cycle keep the roots of their own modules while walking, then
      // adopt an agreed entry module if every consumer starts at the same module.
      let mut cycle_chunks = Vec::new();
      for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
        if !chunk_graph.chunk_is_live(chunk_idx) || walked[chunk_idx] {
          continue;
        }
        walked[chunk_idx] = true;
        cycle_chunks.push(chunk_idx);
        let roots = match entry_chunk_module[chunk_idx] {
          Some(module) => vec![module],
          None => common_roots(chunk, None, &mut module_seen_gen, &mut mod_gen),
        };
        mod_gen += 1;
        chunk_gen += 1;
        record_first_imports(
          chunk_idx,
          &roots,
          modules,
          &chunk_graph.module_to_chunk,
          &mut first_import,
          &mut module_seen_gen,
          mod_gen,
          &mut chunk_seen_gen,
          chunk_gen,
          &mut stack,
        );
        chunk_roots[chunk_idx] = roots;
      }
      for chunk_idx in cycle_chunks {
        if entry_chunk_module[chunk_idx].is_none()
          && let Some(entry) = first_import[chunk_idx].single()
        {
          chunk_roots[chunk_idx] = common_roots(
            &chunk_graph.chunk_table[chunk_idx],
            Some(entry),
            &mut module_seen_gen,
            &mut mod_gen,
          );
        }
      }
    }
    drop(imports_chunks);
    drop(in_degree);

    let dynamic_is_eager = self.options.code_splitting.is_disabled();
    let mut rank_walker: Option<RankWalker> = None;
    let mut cached_ranks: IndexVec<ModuleIdx, u32> = IndexVec::new();
    let mut cached_ranks_gen: IndexVec<ModuleIdx, u32> = IndexVec::new();
    let mut wrapped_pos: IndexVec<ModuleIdx, usize> = index_vec![0; module_count];
    let mut wrapped_pos_gen: IndexVec<ModuleIdx, u32> = index_vec![0; module_count];
    let mut wrapped_pos_stamp = 0u32;

    for chunk_idx in (0..chunk_count).map(ChunkIdx::new) {
      let roots = &chunk_roots[chunk_idx];

      if roots.is_empty() {
        continue;
      }

      // After modules in chunk is sorted, it is always sorted by execution order whatever the
      // `chunk_modules_order` is `exec_order` or `module_id`. Because for `module_id` we only sort
      // by `module_id` for side effects free leaf modules, those should always execute first and
      // has no wrapping.
      let mut wrapped_modules = vec![];
      wrapped_pos_stamp += 1;
      // If a none wrapped module has higher execution order than a wrapped module
      // we called the none wrapped module depended on the wrapped module(e.g. the none wrapped
      // module may depended on a global variable initialization in the wrapped module, however
      // the wrapped module are usually lazy evaluate). So we need to adjust the initialization
      // order
      // manually.
      let chunk = &chunk_graph.chunk_table[chunk_idx];
      let imported_symbol_owner_from_other_chunk = chunk
        .imports_from_other_chunks
        .iter()
        .flat_map(|(_, import_items)| {
          import_items
            .iter()
            .map(|item| self.link_output.symbol_db.canonical_ref_for(item.import_ref).owner)
        })
        .filter_map(|idx| {
          let module = self.link_output.module_table[idx].as_normal()?;
          (!self.link_output.metas[module.idx].wrap_kind().is_none()).then_some(idx)
        })
        .collect::<FxHashSet<_>>();
      let chunk_module_to_exec_order = chunk
        .modules
        .iter()
        .chain(imported_symbol_owner_from_other_chunk.iter())
        .map(|idx| (*idx, self.link_output.module_table[*idx].exec_order()))
        .collect::<FxHashMap<_, _>>();

      // the key is the module_idx of none wrapped module
      // the value is the how many wrapped modules did the none wrapped module depends on.
      // when getting all depended wrapped modules, just use wrapped_modules[0..none_wrapped_module_to_wrapped_dependency_length[none_wrap_module_idx]].
      let mut none_wrapped_module_to_wrapped_dependency_length = FxHashMap::default();
      let (js_import_order, start_records) =
        self.js_import_order(roots, &chunk_module_to_exec_order, keeps_deferral);
      for idx in js_import_order {
        match self.link_output.metas[idx].wrap_kind() {
          WrapKind::None => {
            // An unwrapped JSON module declares only data, so it needs no other module to
            // initialize first and is never a target (#10999). A wrapped JSON module stays a
            // dependency: its data exists only after its wrapper runs.
            // See internal-docs/code-splitting/implementation.md.
            let is_json = self.link_output.module_table[idx]
              .as_normal()
              .is_some_and(|module| matches!(module.module_type, ModuleType::Json));
            if !wrapped_modules.is_empty() && !is_json {
              none_wrapped_module_to_wrapped_dependency_length.insert(idx, wrapped_modules.len());
            }
          }
          WrapKind::Cjs | WrapKind::Esm => {
            wrapped_pos_gen[idx] = wrapped_pos_stamp;
            wrapped_pos[idx] = wrapped_modules.len();
            wrapped_modules.push(idx);
          }
        }
      }
      // All modules that we need to ensure the initialization order.
      let mut modules_need_to_check: FxHashSet<ModuleIdx> = FxHashSet::default();
      let mut max_length = 0;
      for (none_wrapped, dep_length) in &none_wrapped_module_to_wrapped_dependency_length {
        modules_need_to_check.insert(*none_wrapped);
        max_length = max_length.max(*dep_length);
      }
      modules_need_to_check.extend(&wrapped_modules[0..max_length]);

      if modules_need_to_check.is_empty() {
        // No wrapped modules or none wrapped modules that depends on wrapped modules, so we can
        // skip the initialization order check.
        continue;
      }

      // Record each module in `modules_need_to_check` first init position.
      let mut module_init_position = FxIndexMap::default();
      // The modules whose first record in this scan is a tree-shaken CommonJS import. Without the
      // skip below, that record is the init position, and it moves nothing.
      let mut tree_shaken_first = FxHashSet::default();
      let is_wrapped = |idx: ModuleIdx| !self.link_output.metas[idx].wrap_kind().is_none();
      // With the deferral kept, a record is the init position of a wrapped module only when it
      // starts the module and its importer has no wrapper. A start record in a wrapped importer
      // runs inside the start of the importer, for example in a cycle, so the module needs no
      // move of its own.
      let is_init_position =
        |importer: ModuleIdx, rec_idx: ImportRecordIdx, importee: ModuleIdx| {
          !is_wrapped(importee)
            || (!is_wrapped(importer) && start_records.get(&importee) == Some(&(importer, rec_idx)))
        };

      for idx in &chunk.modules {
        let Some(module) = self.link_output.module_table[*idx].as_normal() else {
          continue;
        };
        module
          .import_records
          .iter_enumerated()
          .filter_map(|(rec_idx, rec)| {
            rec.resolved_module.map(|module_idx| (rec_idx, rec, module_idx))
          })
          .for_each(|(rec_idx, rec, module_idx)| {
            // With the deferral kept, a deferred record evaluates nothing.
            if keeps_deferral
              && (rec.is_defer_phase() || !is_init_position(*idx, rec_idx, module_idx))
            {
              return;
            }
            if rec.kind != ImportKind::Import || !modules_need_to_check.contains(&module_idx) {
              return;
            }
            if !self.is_tree_shaken_cjs_import(rec, module_idx) {
              module_init_position.entry(module_idx).or_insert((*idx, rec_idx));
            } else if !module_init_position.contains_key(&module_idx) {
              tree_shaken_first.insert(module_idx);
            }
          });
        if module_init_position.len() == modules_need_to_check.len() {
          break;
        }
      }

      let mut module_init_position = module_init_position.into_iter().collect_vec();
      module_init_position.sort_by_cached_key(|(idx, _)| chunk_module_to_exec_order[idx]);

      let mut pending_transfer = vec![];
      let mut insert_map: FxHashMap<ModuleIdx, Vec<(ModuleIdx, ImportRecordIdx)>> =
        FxHashMap::default();
      let mut remove_map: FxHashMap<ModuleIdx, Vec<ImportRecordIdx>> = FxHashMap::default();
      // The init calls that go to the start of a site, each with the record of the site that
      // runs it in the source. They join `insert_map` in record order after the loop.
      let mut site_inserts: FxHashMap<ModuleIdx, Vec<_>> = FxHashMap::default();
      // Computed lazily on the first unwrapped module in this chunk with > 1 candidate.
      let mut lazy_common_walk_roots: Option<Vec<ModuleIdx>> = None;
      for (module_idx, (importer_idx, rec_idx)) in module_init_position {
        match self.link_output.metas[module_idx].wrap_kind() {
          WrapKind::None => {
            if let Some(deps_length) =
              none_wrapped_module_to_wrapped_dependency_length.get(&module_idx)
            {
              let mut candidates = pending_transfer
                .extract_if(0.., |(midx, _, _)| {
                  wrapped_pos_gen[*midx] == wrapped_pos_stamp && wrapped_pos[*midx] < *deps_length
                })
                .collect_vec();
              // The init calls run in the order the eager walk reaches the modules. `exec_order`
              // numbers a module when the walk leaves it, so on its own it starts a `require` cycle
              // at the inner member. A chunk runs where its consumers reach it, so the walk starts
              // at the entries of the entry chunks that import it: an import a consumer already
              // made ranks ahead of one the chunk's own modules make.
              if candidates.len() > 1 {
                let single_entry_root = entry_chunk_module[chunk_idx].map(|m| [m]);
                let walk_roots: &[ModuleIdx] = if let Some(ref single) = single_entry_root {
                  single.as_slice()
                } else {
                  lazy_common_walk_roots
                    .get_or_insert_with(|| {
                      chunk_gen += 1;
                      let stamp = chunk_gen;
                      let mut pending = vec![chunk_idx];
                      let mut entries = vec![];
                      while let Some(current) = pending.pop() {
                        for &consumer in &consumers[current] {
                          if chunk_seen_gen[consumer] == stamp {
                            continue;
                          }
                          chunk_seen_gen[consumer] = stamp;
                          if let Some(module) = entry_chunk_module[consumer] {
                            entries.push((consumer, module));
                          } else {
                            pending.push(consumer);
                          }
                        }
                      }
                      entries.sort_unstable_by_key(|(consumer, _)| *consumer);
                      entries.into_iter().map(|(_, module)| module).collect_vec()
                    })
                    .as_slice()
                };
                if let Some(&first_root) = walk_roots.first() {
                  let walker = rank_walker.get_or_insert_with(|| {
                    cached_ranks = index_vec![0; module_count];
                    cached_ranks_gen = index_vec![0; module_count];
                    RankWalker::new(chunk_graph, modules, dynamic_is_eager)
                  });
                  let module_to_chunk = &chunk_graph.module_to_chunk;
                  let all_in_self_chunk =
                    candidates.iter().all(|(midx, _, _)| module_to_chunk[*midx] == Some(chunk_idx));
                  let need_walk = match walker.cached_scope {
                    CachedWalkScope::FullChunk(c) if c == chunk_idx => false,
                    CachedWalkScope::SelfChunk(c) if c == chunk_idx && all_in_self_chunk => false,
                    _ => true,
                  };
                  if need_walk {
                    walker.cached_stamp += 1;
                    let stamp = walker.cached_stamp;
                    let targets = wrapped_modules[0..max_length]
                      .iter()
                      .copied()
                      .filter(|&m| !all_in_self_chunk || module_to_chunk[m] == Some(chunk_idx));
                    walker.walk_from_root(
                      first_root,
                      targets,
                      modules,
                      module_to_chunk,
                      dynamic_is_eager,
                      |midx, rank| {
                        cached_ranks_gen[midx] = stamp;
                        cached_ranks[midx] = rank;
                      },
                    );
                    walker.cached_scope = if all_in_self_chunk {
                      CachedWalkScope::SelfChunk(chunk_idx)
                    } else {
                      CachedWalkScope::FullChunk(chunk_idx)
                    };
                  }
                  let stamp = walker.cached_stamp;
                  let mut candidate_ranks = Vec::with_capacity(candidates.len());
                  let mut unranked = Vec::new();
                  for (i, &(midx, _, _)) in candidates.iter().enumerate() {
                    if cached_ranks_gen[midx] == stamp {
                      candidate_ranks.push((0usize, cached_ranks[midx]));
                    } else {
                      candidate_ranks.push((usize::MAX, u32::MAX));
                      unranked.push(i);
                    }
                  }
                  if !unranked.is_empty() && walk_roots.len() > 1 {
                    for (root_idx, &root) in walk_roots.iter().enumerate().skip(1) {
                      let targets = unranked.iter().map(|&i| candidates[i].0);
                      walker.walk_from_root(
                        root,
                        targets,
                        modules,
                        module_to_chunk,
                        dynamic_is_eager,
                        |midx, rank| {
                          for &i in &unranked {
                            if candidates[i].0 == midx {
                              candidate_ranks[i] = (root_idx, rank);
                              break;
                            }
                          }
                        },
                      );
                      unranked.retain(|&i| candidate_ranks[i].0 == usize::MAX);
                      if unranked.is_empty() {
                        break;
                      }
                    }
                  }
                  if candidate_ranks.iter().any(|&(root_idx, _)| root_idx != usize::MAX) {
                    let mut indexed: Vec<_> = candidates.into_iter().zip(candidate_ranks).collect();
                    indexed.sort_by_key(|&(_, rank)| rank);
                    candidates = indexed.into_iter().map(|(c, _)| c).collect();
                  }
                }
              }
              let mut self_inserts = Vec::new();
              for (midx, iidx, ridx) in candidates {
                // Should always avoid transfer any initialization from a low execution order module to a high execution order module.
                if chunk_module_to_exec_order[&iidx] <= chunk_module_to_exec_order[&module_idx] {
                  // If the module is the same, we can skip the transfer.
                  if iidx == module_idx {
                    self_inserts.push((iidx, ridx));
                  }
                  continue;
                }
                // When tree shaking removed the record that starts the CommonJS module, the source
                // runs the module at that record. The init goes there when its importer (the site)
                // runs no later than this module.
                let site = start_records.get(&midx).copied().and_then(|(site, site_rec)| {
                  let site_module = self.link_output.module_table[site].as_normal()?;
                  self
                    .is_tree_shaken_cjs_import(&site_module.import_records[site_rec], midx)
                    .then_some((site_module, site_rec))
                });
                match site {
                  // A site with a wrapper runs its body in its init call, and the finalizer writes
                  // the init calls of `export *` in place, so they cannot move with the init. Keep
                  // the result without the tree-shaken filter: a tree-shaken first record moves
                  // nothing.
                  Some((site_module, site_rec))
                    if is_wrapped(site_module.idx)
                      || site_module.import_records.iter_enumerated().any(|(rec_idx, rec)| {
                        rec_idx < site_rec && rec.meta.contains(ImportRecordMeta::IsExportStar)
                      }) =>
                  {
                    if tree_shaken_first.contains(&midx) {
                      continue;
                    }
                    push_init(
                      module_idx,
                      (iidx, ridx),
                      &mut self_inserts,
                      &mut insert_map,
                      &mut remove_map,
                    );
                  }
                  Some((site_module, site_rec))
                    if chunk_module_to_exec_order[&site_module.idx]
                      <= chunk_module_to_exec_order[&module_idx] =>
                  {
                    // The init goes to the start of the site. The init calls of the earlier
                    // imports of the site move there too, so they still run before it.
                    let site = site_module.idx;
                    let inserts = site_inserts.entry(site).or_default();
                    for (rec_idx, rec) in site_module
                      .import_records
                      .iter_enumerated()
                      .take_while(|(rec_idx, _)| *rec_idx < site_rec)
                    {
                      if rec.kind == ImportKind::Import
                        && rec.resolved_module.is_some_and(|importee| {
                          is_wrapped(importee) && !self.is_tree_shaken_cjs_import(rec, importee)
                        })
                        && !remove_map
                          .get(&site)
                          .is_some_and(|recs: &Vec<ImportRecordIdx>| recs.contains(&rec_idx))
                      {
                        inserts.push((rec_idx, (site, rec_idx)));
                        remove_map.entry(site).or_default().push(rec_idx);
                      }
                    }
                    inserts.push((site_rec, (iidx, ridx)));
                  }
                  _ => push_init(
                    module_idx,
                    (iidx, ridx),
                    &mut self_inserts,
                    &mut insert_map,
                    &mut remove_map,
                  ),
                }
                remove_map.entry(iidx).or_default().push(ridx);
              }
            }
          }
          WrapKind::Cjs | WrapKind::Esm => {
            pending_transfer.push((module_idx, importer_idx, rec_idx));
          }
        }
      }
      // The loop handles the modules in execution order, which is not the record order of a site
      // (a `require()` can give a later import of the site a lower execution order).
      for (site, mut inserts) in site_inserts {
        inserts.sort_unstable_by_key(|&(rec_idx, _)| rec_idx);
        insert_map.entry(site).or_default().extend(inserts.into_iter().map(|(_, init)| init));
      }
      if keeps_deferral {
        // Placement order includes deferred requests, so multiple calls moved to the same
        // recipient can arrive out of eager order. Sort them by each target's first visit in
        // `js_import_order` (its index in `start_records`).
        for calls in insert_map.values_mut() {
          if calls.len() > 1 {
            calls.sort_by_key(|&(importer_idx, rec_idx)| {
              let rank = self.link_output.module_table[importer_idx]
                .as_normal()
                .and_then(|module| module.import_records[rec_idx].resolved_module)
                .and_then(|target| start_records.get_index_of(&target));
              debug_assert!(rank.is_some());
              rank.unwrap_or(usize::MAX)
            });
          }
        }
      }
      let chunk = &mut chunk_graph.chunk_table[chunk_idx];
      chunk.insert_map = insert_map;
      chunk.remove_map = remove_map;
    }
  }

  /// The walk of the eager imports of a chunk: both `require()` and `import()` are lazy
  /// initialization. A build that keeps the deferral of `import defer` (`skips_deferred`) also skips
  /// the deferred records, because such a record evaluates nothing. Returns the modules in the order
  /// of the walk, and the start record of each module that is not a root: the record through which
  /// the walk first reaches the module, as the native evaluation does.
  ///
  /// The first importer of a module in chunk order is not always its start. It can be a deferred
  /// module, which comes early in chunk order through the deferred record but runs late. In a
  /// cycle, it can be another module of the cycle, or a later module that imports a module of the
  /// cycle other than the module that the evaluation enters first. An importer also runs after the
  /// modules of its later imports, but it starts its first import before them.
  /// See internal-docs/import-defer/implementation.md ("Cycles").
  fn js_import_order(
    &self,
    roots: &[ModuleIdx],
    chunk_modules_map: &FxHashMap<ModuleIdx, u32>,
    skips_deferred: bool,
  ) -> (Vec<ModuleIdx>, FxIndexMap<ModuleIdx, (ModuleIdx, ImportRecordIdx)>) {
    let mut stack: Vec<(ModuleIdx, Option<(ModuleIdx, ImportRecordIdx)>)> =
      roots.iter().rev().map(|&idx| (idx, None)).collect();
    let mut visited = FxHashSet::default();
    let mut order = vec![];
    let mut start_records = FxIndexMap::default();
    while let Some((module_idx, start_record)) = stack.pop() {
      if !visited.insert(module_idx) {
        continue;
      }
      let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
        continue;
      };
      order.push(module_idx);
      if let Some(start_record) = start_record {
        start_records.insert(module_idx, start_record);
      }
      for (rec_idx, rec) in module.import_records.iter_enumerated().rev() {
        if let Some(dependency) = rec.resolved_module
          && rec.kind == ImportKind::Import
          && !(skips_deferred && rec.is_defer_phase())
          && chunk_modules_map.contains_key(&dependency)
        {
          stack.push((dependency, Some((module_idx, rec_idx))));
        }
      }
    }
    (order, start_records)
  }

  /// Tree shaking removed the statement that declares the namespace of this CommonJS import, so
  /// the importer has no `require_*()` call for it: the record is not an init position.
  /// See internal-docs/code-splitting/implementation.md ("Lazy Module Initialization Order").
  fn is_tree_shaken_cjs_import(&self, rec: &ResolvedImportRecord, importee: ModuleIdx) -> bool {
    self.link_output.metas[importee].wrap_kind() == WrapKind::Cjs
      && !self.cjs_namespace_stmt_is_included(rec.namespace_ref)
  }

  fn cjs_namespace_stmt_is_included(&self, namespace: SymbolRef) -> bool {
    self.link_output.stmt_infos[namespace.owner]
      .declared_stmts_by_symbol(&namespace)
      .iter()
      .all(|&idx| self.link_output.metas[namespace.owner].stmt_info_included.has_bit(idx))
  }

  pub fn merge_cjs_namespace(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    order_state: &super::order_wrap_state::OrderWrapState,
  ) {
    let mut chunk_list: IndexVec<ChunkIdx, FxHashMap<(ModuleIdx, bool), Vec<SymbolRef>>> =
      index_vec![FxHashMap::default(); chunk_graph.chunk_table.len()];
    for (k, info) in &self.link_output.safely_merge_cjs_ns_map {
      for symbol_ref in info
        .namespace_refs
        .iter()
        .filter(|ns| !order_state.is_order_cjs_carrier_namespace(**ns))
        .filter(|ns| self.cjs_namespace_stmt_is_included(**ns))
        // Determine safely merged cjs ns binding should put in where
        // We should put it in the importRecord which first reference the cjs ns binding.
        .sorted_by_key(|item| self.link_output.module_table[item.owner].exec_order())
      {
        let owner = symbol_ref.owner;
        let chunk_idx = chunk_graph.module_to_chunk[owner].expect("Module should be in chunk");

        if !self.link_output.metas[owner].wrap_kind().is_none() {
          continue;
        }
        // Without `__toESM`, the namespace is `module.exports` in both interop modes.
        let node_mode = info.needs_interop
          && self.link_output.module_table[owner]
            .as_normal()
            .expect("namespace owner is a normal module")
            .should_consider_node_esm_spec_for_static_import();
        chunk_list[chunk_idx].entry((*k, node_mode)).or_default().push(*symbol_ref);
      }
    }

    for (chunk_idx, mut safely_merge_cjs_ns_map) in chunk_list.into_iter_enumerated() {
      let finalized_cjs_ns_map = &mut chunk_graph.finalized_cjs_ns_map_idx_vec[chunk_idx];
      for symbol_refs in safely_merge_cjs_ns_map.values_mut() {
        let first = symbol_refs[0];
        let root = cjs_namespace_link_root(
          &chunk_graph.chunk_table[chunk_idx],
          &self.link_output.symbol_db,
          symbol_refs,
        );
        // The namespace takes the name of the root. The import statement of the first importer
        // in the chunk declares it, also for the group of the other interop mode.
        for &symbol_ref in symbol_refs.iter() {
          if symbol_ref != root {
            self.link_output.symbol_db.link(symbol_ref, root);
          }
          finalized_cjs_ns_map.insert(symbol_ref, first);
        }
      }
    }
  }

  /// Links the deferred CommonJS namespaces (`import defer * as ns from './x.cjs'`) of the
  /// unwrapped importers in one chunk, for each CommonJS module and interop mode. These importers
  /// then read one deferred namespace object (`x_deferred`) and one namespace (`import_x`).
  /// - The deferred records do not join the groups of `merge_cjs_namespace`: an eager import
  ///   assigns its namespace at the import statement, and a deferred import at the first access.
  /// - The importer gives the interop mode of `__toESM`, so two modes read two namespaces.
  /// - A wrapped importer declares its records in its wrapper, where other modules cannot read
  ///   them. Nothing merges with strict execution order, as in `determine_safely_merge_cjs_ns`:
  ///   the order wraps of `finalize_chunk_plan` give the importers wrappers that `wrap_kind()`
  ///   does not show.
  /// - The first record by execution order keeps each declaration, so a linked record gets its
  ///   object at the same time or earlier. `import_x` and `x_deferred` link apart, because a
  ///   record with only static accesses keeps `import_x` and drops its object.
  ///
  /// See internal-docs/import-defer/implementation.md ("Shared CommonJS namespaces").
  pub fn merge_deferred_cjs_namespaces(&mut self, chunk_graph: &mut ChunkGraph) {
    if !self.options.experimental.is_import_defer_enabled()
      || self.options.is_strict_execution_order_enabled()
    {
      return;
    }
    // The group key (chunk, CommonJS module, interop mode), then the execution order of the
    // importer, the importer and the record.
    let mut records = vec![];
    for (importer_idx, meta) in self.link_output.metas.iter_enumerated() {
      if meta.deferred_cjs_namespaces.is_empty() || !meta.wrap_kind().is_none() {
        continue;
      }
      let Some(chunk_idx) = chunk_graph.module_to_chunk[importer_idx] else { continue };
      let Module::Normal(importer) = &self.link_output.module_table[importer_idx] else {
        continue;
      };
      let node_mode = importer.should_consider_node_esm_spec_for_static_import();
      for &rec_idx in meta.deferred_cjs_namespaces.keys() {
        let Some(target) = importer.import_records[rec_idx].resolved_module else { continue };
        if !matches!(self.link_output.module_table[target], Module::Normal(_)) {
          continue;
        }
        records.push((chunk_idx, target, node_mode, importer.exec_order, importer_idx, rec_idx));
      }
    }
    records.sort_unstable();
    let chunk_table = &chunk_graph.chunk_table;
    let merged = &mut chunk_graph.merged_deferred_cjs_namespace_refs;
    let symbol_db = &mut self.link_output.symbol_db;
    // Links the symbols of one group, in execution order. The first symbol keeps the declaration.
    let mut link_group = |chunk_idx: ChunkIdx, symbols: &[SymbolRef]| {
      let Some((_, rest)) = symbols.split_first() else { return };
      let root = cjs_namespace_link_root(&chunk_table[chunk_idx], symbol_db, symbols);
      for &symbol_ref in symbols {
        if symbol_ref != root {
          symbol_db.link(symbol_ref, root);
        }
      }
      merged.extend(rest);
    };
    let (mut namespaces, mut objects) = (vec![], vec![]);
    for group in records.chunk_by(|a, b| (a.0, a.1, a.2) == (b.0, b.1, b.2)) {
      namespaces.clear();
      objects.clear();
      for &(.., importer_idx, rec_idx) in group {
        let Module::Normal(importer) = &self.link_output.module_table[importer_idx] else {
          continue;
        };
        let meta = &self.link_output.metas[importer_idx];
        // The import statement declares `import_x`, and a facade statement declares
        // `x_deferred`. A statement that tree shaking drops declares nothing, so its symbol does
        // not take part.
        let namespace_ref = importer.import_records[rec_idx].namespace_ref;
        if self.link_output.stmt_infos[importer_idx]
          .declared_stmts_by_symbol(&namespace_ref)
          .iter()
          .all(|stmt| meta.stmt_info_included.has_bit(*stmt))
        {
          namespaces.push(namespace_ref);
        }
        let object = meta.deferred_cjs_namespaces[&rec_idx];
        if meta.stmt_info_included.has_bit(object.stmt_info_idx) {
          objects.push(object.symbol_ref);
        }
      }
      link_group(group[0].0, &namespaces);
      link_group(group[0].0, &objects);
    }
  }

  /// Finalizes which module namespace objects should be included in the output bundle.
  ///
  /// This method determines whether each ESM module's namespace object (e.g., `import * as ns from './module'`)
  /// should be kept in the final bundle based on how it's used. This is an optimization to avoid
  /// generating unnecessary namespace objects that aren't actually referenced.
  ///
  /// The decision is based on three cases:
  /// 1. **Unknown usage**: Keep the namespace (conservative approach when we can't prove it's unused)
  /// 2. **Re-exporting external modules**: Keep only if the module has dynamic exports after flattening
  ///    entry-level external modules (see [`find_entry_level_external_module`]), this is used for
  ///    indirect external module re-exports optimization.
  /// 3. **All other cases**: Remove the namespace object
  ///
  pub fn finalized_module_namespace_ref_usage(
    &mut self,
    chunk_graph: &ChunkGraph,
    order_state: &super::order_wrap_state::OrderWrapState,
  ) {
    let to_eliminate = self
      .link_output
      .module_table
      .iter_enumerated()
      .filter_map(|(module_idx, module)| {
        let m = module.as_normal()?;
        let meta = &self.link_output.metas[module_idx];

        let is_namespace_referenced =
          module_namespace_is_referenced(m, meta, order_state, |importer_idx| {
            chunk_graph.module_is_in_live_chunk(importer_idx)
          });
        Some((module_idx, is_namespace_referenced))
      })
      .collect_vec();
    for (module_idx, flag) in to_eliminate {
      self.link_output.metas[module_idx].namespace_included = flag;
    }
  }

  /// Projects `used_symbol_refs` onto the export domain: for every module's resolved export,
  /// record the export's symbol ref and its canonical form when used. Must run after
  /// [`Self::finalized_module_namespace_ref_usage`] so the namespace decision is folded in
  /// (an `export * as ns` export resolves to a namespace ref).
  pub fn compute_retained_export_symbols(&mut self, used_symbol_refs: &UsedSymbolRefs) {
    let link_output = &self.link_output;
    // A normal module's namespace ref answers to the namespace decision, not to the
    // inclusion fixpoint (see `finalized_module_namespace_ref_usage`).
    let is_used = |symbol_ref: SymbolRef| {
      if let Some(m) = link_output.module_table[symbol_ref.owner].as_normal()
        && m.namespace_object_ref == symbol_ref
      {
        link_output.metas[symbol_ref.owner].namespace_included
      } else {
        used_symbol_refs.contains(&symbol_ref)
      }
    };
    let mut retained = RetainedExportSymbols::default();
    for meta in &link_output.metas {
      for export in meta.resolved_exports.values() {
        if is_used(export.symbol_ref) {
          retained.insert(export.symbol_ref);
        }
        let canonical_ref = link_output.symbol_db.canonical_ref_for(export.symbol_ref);
        if is_used(canonical_ref) {
          retained.insert(canonical_ref);
        }
      }
    }
    self.link_output.retained_export_symbols = retained;
  }

  /// Rebuilds `Chunk::entry_level_external_module_idx` for each live entry chunk, and
  /// `ChunkGraph::entry_level_star_records`. Then it re-propagates `has_dynamic_exports` for the
  /// modules whose entry-level star records changed.
  /// See internal-docs/external-star-exports/implementation.md.
  pub(super) fn find_entry_level_external_module(&mut self, chunk_graph: &mut ChunkGraph) {
    let previous_records = std::mem::take(&mut chunk_graph.entry_level_star_records);
    chunk_graph.entry_level_star_records_needing_chunk_import.clear();
    for chunk in chunk_graph.chunk_table.iter_mut() {
      chunk.entry_level_external_module_idx.clear();
    }

    let module_table = &self.link_output.module_table;
    let graph = &*chunk_graph;
    // The walk follows the `export *` edges from each live entry module, in breadth-first order.
    // The entry chunk re-exports at entry level each external that the walk reaches.
    let walks = graph
      .chunk_table
      .par_iter_enumerated()
      .filter_map(|(chunk_idx, chunk)| {
        let ChunkKind::EntryPoint { module, .. } = &chunk.kind else {
          return None;
        };
        if !graph.chunk_is_live(chunk_idx) {
          return None;
        }
        let mut queue = VecDeque::from([*module]);
        let mut visited = FxHashSet::default();
        let mut records: Vec<(ModuleIdx, ImportRecordIdx)> = vec![];
        let mut externals: FxHashSet<ModuleIdx> = FxHashSet::default();
        while let Some(module_idx) = queue.pop_front() {
          if !visited.insert(module_idx) {
            continue;
          }
          let Module::Normal(module) = &module_table[module_idx] else {
            continue;
          };
          for (rec_idx, rec) in module.import_records.iter_enumerated() {
            if !rec.meta.contains(ImportRecordMeta::IsExportStar) {
              continue;
            }
            let Some(importee_idx) = rec.resolved_module else {
              continue;
            };
            if module_table[importee_idx].is_normal() {
              queue.push_back(importee_idx);
              continue;
            }
            records.push((module_idx, rec_idx));
            externals.insert(importee_idx);
          }
        }
        (!records.is_empty()).then_some((chunk_idx, records, externals))
      })
      .collect::<Vec<_>>();

    let mut records_by_external: FxHashMap<ModuleIdx, FxHashSet<(ModuleIdx, ImportRecordIdx)>> =
      FxHashMap::default();
    let mut reexporting_chunks_by_external: FxHashMap<ModuleIdx, Vec<ChunkIdx>> =
      FxHashMap::default();
    for (chunk_idx, records, externals) in walks {
      let mut externals = externals.into_iter().collect_vec();
      // Each statically imported external has a different exec order, so the order of the hash
      // set does not change the result.
      externals.sort_unstable_by_key(|idx| module_table[*idx].exec_order());
      for &ext_idx in &externals {
        reexporting_chunks_by_external.entry(ext_idx).or_default().push(chunk_idx);
      }
      for &(owner, rec_idx) in &records {
        if let Some(ext_idx) =
          module_table[owner].as_normal().and_then(|m| m.import_records[rec_idx].resolved_module)
          && module_table[ext_idx]
            .as_external()
            .is_some_and(|ext| ext.side_effects.has_side_effects())
        {
          records_by_external.entry(ext_idx).or_default().insert((owner, rec_idx));
        }
      }
      chunk_graph.chunk_table[chunk_idx].entry_level_external_module_idx = externals;
      chunk_graph.entry_level_star_records.extend(records);
    }

    if !records_by_external.is_empty() {
      self.collect_entry_level_star_records_needing_chunk_import(
        chunk_graph,
        &records_by_external,
        reexporting_chunks_by_external,
      );
    }

    // The seeds are the modules with an entry-level star record from this walk or from the
    // previous walk. Thus a module whose record is no longer at entry level gets its dynamic
    // exports back. A module with an observed namespace (`Unknown`) still merges the external at
    // runtime. Thus it stays dynamic, and it is not a seed.
    let mut invalidated_modules: FxHashSet<ModuleIdx> = chunk_graph
      .entry_level_star_records
      .iter()
      .chain(&previous_records)
      .map(|(module_idx, _)| *module_idx)
      .filter(|module_idx| {
        !self.link_output.metas[*module_idx]
          .module_namespace_included_reason
          .contains(ModuleNamespaceIncludedReason::Unknown)
      })
      .collect();
    // Re-propagate `meta.has_dynamic_exports` for affected modules: the seeds (modules whose
    // external star re-exports were just flattened) plus every transitive importer, since any
    // module whose own star chain passes through a seed derived its flag from the seed's
    // pre-flattening value. Enqueue importers on first discovery — the seeds themselves are
    // already members, so testing membership on pop would skip them and never traverse.
    let mut q = invalidated_modules.iter().copied().collect::<VecDeque<_>>();
    while let Some(idx) = q.pop_front() {
      let Module::Normal(module) = &self.link_output.module_table[idx] else {
        continue;
      };
      for importer_idx in module.importers_idx.iter().copied() {
        if invalidated_modules.insert(importer_idx) {
          q.push_back(importer_idx);
        }
      }
    }

    if invalidated_modules.is_empty() {
      return;
    }

    let mut visited = FxHashSet::with_capacity(invalidated_modules.len());
    for module_idx in invalidated_modules.clone() {
      propagate_has_dynamic_exports(
        module_idx,
        &self.link_output.module_table,
        &mut self.link_output.metas,
        &chunk_graph.entry_level_star_records,
        &mut visited,
        &mut invalidated_modules,
      );
    }
  }

  /// Populates `chunk_graph.entry_level_star_records_needing_chunk_import` with every entry-level
  /// external `export *` record reachable from an included entry without passing through a live
  /// chunk that already re-exports that external at entry level.
  ///
  /// Externals sharing the exact same set of live re-exporting chunks are grouped so every
  /// non-reexporting entry shares a single walk per distinct stop-chunk set instead of walking the
  /// module graph once per entry.
  fn collect_entry_level_star_records_needing_chunk_import(
    &self,
    chunk_graph: &mut ChunkGraph,
    records_by_external: &FxHashMap<ModuleIdx, FxHashSet<(ModuleIdx, ImportRecordIdx)>>,
    reexporting_chunks_by_external: FxHashMap<ModuleIdx, Vec<ChunkIdx>>,
  ) {
    let mut externals_by_stop_chunks: FxHashMap<Vec<ChunkIdx>, Vec<ModuleIdx>> =
      FxHashMap::default();
    for (ext_idx, stop_chunks) in reexporting_chunks_by_external {
      externals_by_stop_chunks.entry(stop_chunks).or_default().push(ext_idx);
    }

    let included_entries: Vec<ModuleIdx> = self
      .link_output
      .entries
      .keys()
      .copied()
      .filter(|&entry_mod| self.link_output.metas[entry_mod].is_included)
      .collect();
    let modules_len = self.link_output.module_table.modules.len();
    let mut reach_edges: Option<EntryStarReachEdges> = None;
    let mut visited_gen: IndexVec<ModuleIdx, u32> = oxc_index::index_vec![0; modules_len];
    let mut stop_load_gen: IndexVec<ModuleIdx, u32> = oxc_index::index_vec![0; modules_len];
    let mut current_gen: u32 = 0;
    let mut stack: Vec<ModuleIdx> = vec![];
    let mut stop_queue: VecDeque<ModuleIdx> = VecDeque::new();

    for (stop_chunks, ext_ids) in externals_by_stop_chunks {
      debug_assert!(stop_chunks.windows(2).all(|w| w[0] < w[1]));
      let mut group_records_by_owner: FxHashMap<ModuleIdx, Vec<ImportRecordIdx>> =
        FxHashMap::default();
      for ext_idx in ext_ids {
        if let Some(recs) = records_by_external.get(&ext_idx) {
          for &(owner, rec_idx) in recs {
            group_records_by_owner.entry(owner).or_default().push(rec_idx);
          }
        }
      }
      if group_records_by_owner.is_empty() {
        continue;
      }

      let reexporting_entries: FxHashSet<ModuleIdx> = stop_chunks
        .iter()
        .filter_map(|&chunk_idx| match chunk_graph.chunk_table[chunk_idx].kind {
          ChunkKind::EntryPoint { module, .. } => Some(module),
          ChunkKind::Common => None,
        })
        .collect();

      stack.clear();
      for &entry_mod in &included_entries {
        if !reexporting_entries.contains(&entry_mod) {
          stack.push(entry_mod);
        }
      }
      if stack.is_empty() {
        continue;
      }

      let edges = reach_edges.get_or_insert_with(|| self.build_entry_star_reach_edges());
      current_gen += 1;

      // Mark every module that unconditionally loads a live `stop_chunk` via eager kept static
      // imports. Any import of a module strictly after such an eager edge runs after `ext` has
      // already been loaded by that `stop_chunk`.
      stop_queue.clear();
      for &stop_chunk in &stop_chunks {
        for &mod_idx in &chunk_graph.chunk_table[stop_chunk].modules {
          if stop_load_gen[mod_idx] != current_gen {
            stop_load_gen[mod_idx] = current_gen;
            stop_queue.push_back(mod_idx);
          }
        }
      }
      while let Some(target) = stop_queue.pop_front() {
        for &importer in &edges.rev_eager_static[target] {
          if stop_load_gen[importer] != current_gen {
            stop_load_gen[importer] = current_gen;
            stop_queue.push_back(importer);
          }
        }
      }

      while let Some(mod_idx) = stack.pop() {
        if visited_gen[mod_idx] == current_gen {
          continue;
        }
        visited_gen[mod_idx] = current_gen;
        if let Some(chunk_idx) = chunk_graph.module_to_chunk[mod_idx]
          && stop_chunks.binary_search(&chunk_idx).is_ok()
        {
          continue;
        }
        if let Some(rec_indices) = group_records_by_owner.get(&mod_idx) {
          for &rec_idx in rec_indices {
            chunk_graph.entry_level_star_records_needing_chunk_import.insert((mod_idx, rec_idx));
          }
        }
        for &(target, is_eager_static) in &edges.forward[mod_idx] {
          if visited_gen[target] != current_gen {
            stack.push(target);
          }
          if is_eager_static && stop_load_gen[target] == current_gen {
            break;
          }
        }
      }
    }
  }

  /// Builds kept static (eager before deferred) and `require()` reachability edges over included
  /// normal modules, plus reverse eager-static edges for stop-chunk propagation.
  fn build_entry_star_reach_edges(&self) -> EntryStarReachEdges {
    let modules_len = self.link_output.module_table.modules.len();
    let mut forward: IndexVec<ModuleIdx, Vec<(ModuleIdx, bool)>> =
      oxc_index::index_vec![vec![]; modules_len];
    let mut rev_eager_static: IndexVec<ModuleIdx, Vec<ModuleIdx>> =
      oxc_index::index_vec![vec![]; modules_len];
    let mut importees = vec![];

    for (mod_idx, module) in self.link_output.module_table.modules.iter_enumerated() {
      let Module::Normal(normal) = module else {
        continue;
      };
      if !self.link_output.metas[mod_idx].is_included {
        continue;
      }
      importees.clear();
      let eager_len = self.push_kept_static_importees(mod_idx, &mut importees);
      let edges = &mut forward[mod_idx];
      for (idx, target) in importees.drain(..).enumerate() {
        if self.link_output.module_table[target].is_normal()
          && self.link_output.metas[target].is_included
        {
          let is_eager_static = idx < eager_len;
          edges.push((target, is_eager_static));
          if is_eager_static {
            rev_eager_static[target].push(mod_idx);
          }
        }
      }
      for rec in &normal.import_records {
        if rec.kind == ImportKind::Require
          && let Some(target) = rec.resolved_module
          && self.link_output.module_table[target].is_normal()
          && self.link_output.metas[target].is_included
        {
          edges.push((target, false));
        }
      }
    }

    EntryStarReachEdges { forward, rev_eager_static }
  }

  // ref:
  // - https://github.com/rollup/rollup/blob/99d4bee3277b96b30e871fb471f6c7ed55f94850/src/Bundle.ts?plain=1#L267-L278
  // - https://github.com/rollup/rollup/blob/99d4bee3277b96b30e871fb471f6c7ed55f94850/src/utils/commondir.ts?plain=1#L4-L24
  pub fn get_common_dir_of_all_modules(&self, modules: &[Module]) -> Option<String> {
    /// A module id usable for the common-dir computation: an absolute
    /// filesystem path, with rooted-but-volume-less ids (`/favicon.ico` from a
    /// plugin) anchored to the cwd volume root (a drive or UNC share). Such ids
    /// are classified `Bare` on Windows even though Node treats them as
    /// absolute; leaving them out here would make the input base and the
    /// preserve-modules chunk names disagree about where the module lives.
    fn common_dir_input<'a>(id: &'a ModuleId, cwd: &Path) -> Option<Cow<'a, str>> {
      if id.is_path() {
        return Some(Cow::Borrowed(id.raw_id()));
      }
      let glued = node_style_absolute(Path::new(id.raw_id()), cwd)?;
      Some(Cow::Owned(glued.into_owned().expect_into_string()))
    }

    let mut ret: Option<String> = None;
    let iter = modules.iter().filter_map(|m| match m {
      Module::Normal(item) => {
        if !self.link_output.metas[item.idx].is_included {
          return None;
        }
        if self.options.preserve_modules
          || self.link_output.user_defined_entry_modules.contains(&item.idx)
        {
          common_dir_input(&item.id, &self.options.cwd)
        } else {
          None
        }
      }
      // External modules never produce preserved chunks, so they must not
      // affect preserved chunk names: Rollup's `getIncludedModules` keeps
      // internal modules only. An absolute external id (e.g. a plugin
      // resolving `/favicon` with `external: true`) would otherwise drag the
      // input base up to the filesystem root and nest every real chunk under
      // the entry's absolute path.
      Module::External(_) => None,
    });
    let mut modules_count = 0;
    for id in iter {
      if let Some(ref mut ret_id) = ret {
        *ret_id = commondir::extract_longest_common_path(ret_id.as_str(), &id);
      } else {
        ret = Some(id.into_owned());
      }
      modules_count += 1;
    }
    match modules_count {
      0 => None,
      1 => ret
        .and_then(|item| Path::new(&item).parent().and_then(Path::to_str).map(ToString::to_string)),
      _ => ret,
    }
  }

  /// A user-defined wrapped CommonJS entry in `cjs` output with `exports` "auto" or "default":
  /// its chunk renders `module.exports = require_x()` and none of the entry's other exports.
  pub(super) fn cjs_entry_returns_module_exports(
    &self,
    kind: EntryPointKind,
    entry: ModuleIdx,
  ) -> bool {
    matches!(kind, EntryPointKind::UserDefined)
      && matches!(self.options.format, OutputFormat::Cjs)
      && matches!(self.options.exports, OutputExports::Auto | OutputExports::Default)
      && matches!(self.link_output.metas[entry].wrap_kind(), WrapKind::Cjs)
  }

  fn init_entry_point(
    &self,
    chunk_graph: &mut ChunkGraph,
    bits_to_chunk: &mut FxHashMap<BitSet, ChunkIdx>,
    entries_len: u32,
    input_base: &ArcStr,
  ) {
    // Create chunk for each static and dynamic entry
    for (entry_index, (&module_idx, entry_point)) in self
      .link_output
      .entries
      .iter()
      .flat_map(|(idx, entries)| entries.iter().map(move |e| (idx, e)))
      .enumerate()
    {
      let Module::Normal(module) = &self.link_output.module_table[module_idx] else {
        continue;
      };

      let count: u32 = entry_index.try_into().expect("Too many entries, u32 overflowed.");
      let mut bits = BitSet::new(entries_len);
      bits.set_bit(count);

      // Override `preserve_entry_signatures` if the entry point emitted by `this.emitFile({})` has
      // specified `preserveSignatures`.
      let finalized_preserve_entry_signatures = normalize_preserve_entry_signature(
        &self.link_output.overrode_preserve_entry_signature_map,
        self.options,
        module.idx,
      );

      let is_user_defined_entry = self.link_output.user_defined_entry_modules.contains(&module.idx);
      let preserve_entry_signature = if is_user_defined_entry {
        match finalized_preserve_entry_signatures {
          // A CJS default entry returns module.exports; extra exports would overwrite that value.
          // See internal-docs/code-splitting/implementation.md.
          _ if self.cjs_entry_returns_module_exports(entry_point.kind, module.idx) => {
            Some(PreserveEntrySignatures::Strict)
          }
          PreserveEntrySignatures::AllowExtension
          | PreserveEntrySignatures::Strict
          | PreserveEntrySignatures::False => Some(finalized_preserve_entry_signatures),
          PreserveEntrySignatures::ExportsOnly => {
            let meta = &self.link_output.metas[module.idx];
            if meta.is_canonical_exports_empty() && !meta.has_dynamic_exports {
              Some(PreserveEntrySignatures::AllowExtension)
            } else {
              Some(PreserveEntrySignatures::Strict)
            }
          }
        }
      } else {
        None
      };
      let mut chunk = Chunk::new(
        entry_point.name.clone(),
        entry_point.file_name.clone(),
        bits.clone(),
        vec![],
        ChunkKind::EntryPoint {
          meta: {
            let mut meta = ChunkMeta::default();
            meta.set(
              ChunkMeta::UserDefinedEntry,
              matches!(entry_point.kind, EntryPointKind::UserDefined),
            );
            meta.set(ChunkMeta::DynamicImported, !module.dynamic_importers.is_empty());
            meta.set(ChunkMeta::EmittedChunk, entry_point.kind.is_emitted_user_defined());
            meta
          },
          module: module_idx,
        },
        input_base.clone(),
        preserve_entry_signature,
      );
      chunk.add_creation_reason(
        ChunkCreationReason::Entry {
          is_user_defined_entry,
          entry_module_id: &module.debug_id,
          name: entry_point.name.as_ref(),
        },
        self.options,
      );
      let chunk_idx = chunk_graph.add_chunk(chunk);

      if let Some(reference_ids) = self.link_output.entry_point_to_reference_ids.get(entry_point) {
        chunk_graph.chunk_idx_to_reference_ids.insert(chunk_idx, reference_ids.clone());
      }

      bits_to_chunk.insert(bits, chunk_idx);
      // Use or_insert to keep the first entry's chunk when multiple entry points share the same module
      chunk_graph.entry_module_to_entry_chunk.entry(module_idx).or_insert(chunk_idx);
    }
  }

  /// Plans the manual group chunks and runs the already-loaded fold against them. Returns the plan
  /// for `apply_manual_code_splitting`.
  /// See internal-docs/code-splitting/implementation.md#dynamic-already-loaded-analysis.
  async fn avoid_redundant_chunk_loads(
    &mut self,
    index_splitting_info: &mut IndexSplittingInfo,
    chunk_graph: &mut ChunkGraph,
    used_symbol_refs_builder: &mut UsedSymbolRefsBuilder,
    dynamic_entry_merge_targets: &mut FxHashSet<ChunkIdx>,
    tag_registry: &ModuleTagRegistry,
  ) -> BuildResult<Option<ManualGroupPlan>> {
    let entries_len: u32 = self
      .link_output
      .entries
      .values()
      .map(Vec::len)
      .sum::<usize>()
      .try_into()
      .expect("Too many entries, u32 overflowed.");
    let (group_plan, fold) = Box::pin(self.plan_manual_groups_for_fold(
      index_splitting_info,
      chunk_graph,
      entries_len,
      used_symbol_refs_builder,
      tag_registry,
    ))
    .await?
    .unzip();
    self.optimize_dynamic_entry_bits(
      index_splitting_info,
      chunk_graph,
      entries_len,
      used_symbol_refs_builder,
      dynamic_entry_merge_targets,
      group_plan.as_ref().zip(fold),
    );
    Ok(group_plan)
  }

  async fn split_chunks(
    &mut self,
    index_splitting_info: &mut IndexSplittingInfo,
    chunk_graph: &mut ChunkGraph,
    bits_to_chunk: &mut FxHashMap<BitSet, ChunkIdx>,
    input_base: &ArcStr,
    used_symbol_refs_builder: &mut UsedSymbolRefsBuilder,
    pre_chunk_order_state: &super::order_wrap_state::OrderWrapState,
  ) -> BuildResult<()> {
    // Determine which modules belong to which chunk. A module could belong to multiple chunks.
    let tag_registry = ModuleTagRegistry::new();
    let init_dependencies = self
      .options
      .is_strict_execution_order_enabled()
      .then(|| self.pre_chunk_init_dependencies(used_symbol_refs_builder, pre_chunk_order_state));
    for (entry_index, (&module_idx, entry_point)) in self
      .link_output
      .entries
      .iter()
      .flat_map(|(idx, entries)| entries.iter().map(move |e| (idx, e)))
      .enumerate()
    {
      let is_user_defined_entry = matches!(
        entry_point.kind,
        EntryPointKind::UserDefined | EntryPointKind::EmittedUserDefined
      );
      self.determine_reachable_modules_for_entry(
        module_idx,
        entry_index.try_into().expect("Too many entries, u32 overflowed."),
        index_splitting_info,
        is_user_defined_entry,
        init_dependencies.as_ref(),
        pre_chunk_order_state,
      );
    }
    self.place_unselected_consumer_local_reexport_targets(
      index_splitting_info,
      pre_chunk_order_state,
    );

    let mut module_is_assigned: IndexBitSet<ModuleIdx> =
      IndexBitSet::new(self.link_output.module_table.modules.len());

    let has_tla_or_tla_dependency =
      self.link_output.metas.iter().any(|meta| meta.is_tla_or_contains_tla_dependency);
    let allow_merge_common_chunks =
      self.options.experimental.is_merge_common_chunks_enabled() && !has_tla_or_tla_dependency;
    let allow_avoid_redundant_chunk_loads =
      self.options.experimental.is_avoid_redundant_chunk_loads_enabled()
        && !has_tla_or_tla_dependency;
    // The pure dynamic entry chunks that a merge gives modules of other entries. See
    // `find_leaking_dynamic_entry_namespaces`.
    let mut dynamic_entry_merge_targets = FxHashSet::default();
    let group_plan = if allow_avoid_redundant_chunk_loads {
      self
        .avoid_redundant_chunk_loads(
          index_splitting_info,
          chunk_graph,
          used_symbol_refs_builder,
          &mut dynamic_entry_merge_targets,
          &tag_registry,
        )
        .await?
    } else {
      None
    };
    self.extract_standalone_runtime_chunk(
      index_splitting_info,
      &mut module_is_assigned,
      chunk_graph,
      input_base,
    );

    Box::pin(self.apply_manual_code_splitting(
      group_plan,
      index_splitting_info,
      &mut module_is_assigned,
      chunk_graph,
      input_base,
      &tag_registry,
    ))
    .await?;

    // If it is allow to allow that entry chunks have the different exports as the underlying entry module.
    // This is used to generate less chunks when possible.
    // TODO: maybe we could bailout peer chunk?
    let mut temp_chunk_graph = ChunkOptimizationGraph::new(
      allow_merge_common_chunks,
      chunk_graph,
      bits_to_chunk,
      &self.link_output.module_table,
    );

    // 1. Assign modules to corresponding chunks
    // 2. Create shared chunks to store modules that belong to multiple chunks.
    for idx in &self.link_output.sorted_modules {
      let Some(normal_module) = self.link_output.module_table[*idx].as_normal() else {
        continue;
      };
      if !self.link_output.metas[normal_module.idx].is_included {
        continue;
      }

      if module_is_assigned.has_bit(normal_module.idx) {
        continue;
      }

      module_is_assigned.set_bit(normal_module.idx);

      let bits = &index_splitting_info[normal_module.idx].bits;
      debug_assert!(
        !bits.is_empty(),
        "Empty bits means the module is not reachable, so it should bail out with `is_included: false` {:?}",
        normal_module.stable_id
      );
      if let Some(chunk_id) = bits_to_chunk.get(bits).copied() {
        chunk_graph.add_module_to_chunk(
          normal_module.idx,
          chunk_id,
          self.link_output.metas[normal_module.idx].depended_runtime_helper,
        );
        if allow_merge_common_chunks {
          temp_chunk_graph.add_module_to_chunk(
            normal_module.idx,
            chunk_id,
            &self.link_output.module_table,
          );
        }
      } else if allow_merge_common_chunks {
        temp_chunk_graph.init_module_assignment(
          normal_module.idx,
          bits,
          &self.link_output.module_table,
        );
      } else {
        let mut chunk =
          Chunk::new(None, None, bits.clone(), vec![], ChunkKind::Common, input_base.clone(), None);
        chunk.add_creation_reason(
          ChunkCreationReason::CommonChunk { bits, link_output: self.link_output },
          self.options,
        );
        let chunk_id = chunk_graph.add_chunk(chunk);
        chunk_graph.add_module_to_chunk(
          normal_module.idx,
          chunk_id,
          self.link_output.metas[normal_module.idx].depended_runtime_helper,
        );
        bits_to_chunk.insert(bits.clone(), chunk_id);
      }
    }

    if allow_merge_common_chunks {
      temp_chunk_graph.calc_chunk_dependencies(&self.link_output.metas);
      // Empty entry facades also import the owners of their exported bindings.
      // See internal-docs/code-splitting/implementation.md#common-module-merging-try_insert_common_module_to_exist_chunk.
      for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
        if let Some(entry_module_idx) = chunk.entry_module_idx() {
          let mut targets = vec![];
          self.entry_export_service_targets(
            entry_module_idx,
            used_symbol_refs_builder.view(),
            true,
            &mut targets,
          );
          temp_chunk_graph.add_entry_export_dependencies(chunk_idx, &targets);
        }
      }
      self.try_insert_common_module_to_exist_chunk(
        chunk_graph,
        bits_to_chunk,
        input_base,
        &mut temp_chunk_graph,
        &mut dynamic_entry_merge_targets,
        used_symbol_refs_builder.view(),
      );
    }

    let facade_runtime_consumers = if allow_merge_common_chunks {
      self.optimize_facade_entry_chunks(
        chunk_graph,
        index_splitting_info,
        input_base,
        &mut module_is_assigned,
        &temp_chunk_graph,
        used_symbol_refs_builder,
      )
    } else {
      None
    };
    let namespace_extractions = self.find_leaking_dynamic_entry_namespaces(
      chunk_graph,
      &mut dynamic_entry_merge_targets,
      used_symbol_refs_builder,
    );
    if !namespace_extractions.is_empty() {
      self.apply_dynamic_entry_namespace_extractions(
        chunk_graph,
        &namespace_extractions,
        used_symbol_refs_builder,
      );
      // The extraction can include `__exportAll`. Then the runtime module can need its own chunk,
      // as after the replay in `optimize_facade_entry_chunks`.
      self.extract_standalone_runtime_chunk(
        index_splitting_info,
        &mut module_is_assigned,
        chunk_graph,
        input_base,
      );
    }

    // Check the final placement of user modules while the runtime still has its own chunk.
    self.split_async_fallback_chunks(chunk_graph);
    for consumers in facade_runtime_consumers.iter().map(Some).chain([None]) {
      self.try_merge_runtime_chunk(
        chunk_graph,
        consumers,
        RuntimeMergeCascade::Full,
        used_symbol_refs_builder,
      );
    }

    Ok(())
  }

  pub(super) fn extract_standalone_runtime_chunk(
    &self,
    index_splitting_info: &IndexSplittingInfo,
    module_is_assigned: &mut IndexBitSet<ModuleIdx>,
    chunk_graph: &mut ChunkGraph,
    input_base: &ArcStr,
  ) {
    let runtime_module_idx = self.link_output.runtime.id();
    if self.options.code_splitting.is_disabled()
      || !self.link_output.metas[runtime_module_idx].is_included
      || module_is_assigned.has_bit(runtime_module_idx)
    {
      return;
    }

    debug_assert!(
      matches!(&self.link_output.module_table[runtime_module_idx], Module::Normal(_)),
      "rolldown runtime is always a normal module"
    );

    // See internal-docs/code-splitting/implementation.md#runtime-module-placement.
    let bits = &index_splitting_info[runtime_module_idx].bits;
    // Keep the `rolldown-runtime` name: downstream tooling (Vite / @vitejs/plugin-rsc)
    // identifies the runtime chunk by it. `None` emits a generic `chunk-[hash].js`
    // and silently breaks them. See rolldown/rolldown#9685.
    let mut runtime_chunk = Chunk::new(
      Some("rolldown-runtime".into()),
      None,
      bits.clone(),
      vec![],
      ChunkKind::Common,
      input_base.clone(),
      None,
    );
    runtime_chunk.add_creation_reason(
      ChunkCreationReason::CommonChunk { bits, link_output: self.link_output },
      self.options,
    );
    let runtime_chunk_idx = chunk_graph.add_chunk(runtime_chunk);
    chunk_graph.add_module_to_chunk(
      runtime_module_idx,
      runtime_chunk_idx,
      self.link_output.metas[runtime_module_idx].depended_runtime_helper,
    );
    module_is_assigned.set_bit(runtime_module_idx);
  }

  // See internal-docs/code-splitting/implementation.md#reachability-propagation.
  // Init imports must affect placement before a target can be co-hosted with a lazy entry.
  fn pre_chunk_init_dependencies(
    &self,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
    pre_chunk_order_state: &super::order_wrap_state::OrderWrapState,
  ) -> IndexVec<ModuleIdx, Vec<ModuleIdx>> {
    let mut dependencies = index_vec![Vec::new(); self.link_output.module_table.modules.len()];
    for module in self.link_output.module_table.modules.iter().filter_map(Module::as_normal) {
      let meta = &self.link_output.metas[module.idx];
      if !meta.is_included {
        continue;
      }
      let ctx = WrappedEsmInitTargetContext {
        importer: module,
        importer_meta: meta,
        modules: &self.link_output.module_table.modules,
        metas: &self.link_output.metas,
        stmt_infos: &self.link_output.stmt_infos,
        symbol_db: &self.link_output.symbol_db,
        constant_value_map: &self.link_output.global_constant_symbol_map,
        inline_const_mode: self.options.optimization.inline_const.map(|config| config.mode),
        order_wrap_state: pre_chunk_order_state,
        strict_execution_order: true,
      };
      let mut init_targets = self.pre_chunk_transitive_esm_init_targets(
        module,
        pre_chunk_order_state,
        used_symbol_refs_builder.view(),
      );
      for (stmt_idx, stmt_info) in self.link_output.stmt_infos[module.idx].iter_enumerated() {
        let stmt_is_included = meta.stmt_info_included.has_bit(stmt_idx);
        for &rec_idx in &stmt_info.import_records {
          let record = &module.import_records[rec_idx];
          let Some(importee_idx) = record.resolved_module else {
            continue;
          };
          if record.kind != ImportKind::Import {
            continue;
          }
          let routes_consumer_local_importee = (pre_chunk_order_state
            .is_consumer_local_reexport_route(importee_idx)
            || pre_chunk_order_state.has_consumer_local_reexport_records(importee_idx))
            && (record_is_init_obligation(
              ObligationPurpose::Project,
              pre_chunk_order_state,
              module,
              record,
              rec_idx,
              stmt_is_included,
            ) || import_record_has_live_binding_consumer(&ctx, rec_idx, |symbol_ref| {
              used_symbol_refs_builder.contains(&symbol_ref)
            }));
          if !routes_consumer_local_importee
            && !record_is_init_obligation(
              ObligationPurpose::Register,
              pre_chunk_order_state,
              module,
              record,
              rec_idx,
              stmt_is_included,
            )
          {
            continue;
          }
          init_targets.extend(collect_wrapped_esm_init_targets_for_import_record(
            &ctx,
            rec_idx,
            |symbol_ref| used_symbol_refs_builder.contains(&symbol_ref),
            |_| true,
            |_| false,
          ));
        }
      }
      let targets = &mut dependencies[module.idx];
      for target in init_targets {
        let target_idx = match target {
          WrappedEsmInitTarget::Module(target_idx)
          | WrappedEsmInitTarget::SharedDeferredEagerInit(target_idx) => target_idx,
          WrappedEsmInitTarget::CjsCarrier(key) => {
            pre_chunk_order_state
              .order_cjs_carrier(key)
              .expect("pre-chunk order CJS carrier should exist")
              .importee
          }
        };
        if !meta.load_dependencies.contains(&target_idx) {
          targets.push(target_idx);
        }
      }
      targets.sort_unstable();
      targets.dedup();
    }
    dependencies
  }

  fn determine_reachable_modules_for_entry(
    &self,
    entry_module_idx: ModuleIdx,
    entry_index: u32,
    index_splitting_info: &mut IndexSplittingInfo,
    is_user_defined_entry: bool,
    init_dependencies: Option<&IndexVec<ModuleIdx, Vec<ModuleIdx>>>,
    pre_chunk_order_state: &super::order_wrap_state::OrderWrapState,
  ) {
    debug_assert!(
      self.link_output.module_table[entry_module_idx].is_normal(),
      "Entry module {entry_module_idx:?} should be a normal module. External dynamic imports should be filtered out in module_loader.rs."
    );
    let mut q = VecDeque::from([entry_module_idx]);
    while let Some(module_idx) = q.pop_front() {
      if !self.link_output.module_table[module_idx].is_normal() {
        continue;
      }

      let meta = &self.link_output.metas[module_idx];

      if !self.link_output.metas[module_idx].is_included {
        continue;
      }

      if index_splitting_info[module_idx].bits.has_bit(entry_index) {
        continue;
      }

      index_splitting_info[module_idx].bits.set_bit(entry_index);
      index_splitting_info[module_idx].share_count += 1;
      // Tag as initial if reachable from a user-defined entry via static imports.
      // See internal-docs/module-tags/implementation.md
      if is_user_defined_entry {
        index_splitting_info[module_idx].tags_bit_set.set_bit(ModuleTag::INITIAL_BIT);
      }
      let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
        continue;
      };
      let ctx = WrappedEsmInitTargetContext {
        importer: module,
        importer_meta: meta,
        modules: &self.link_output.module_table.modules,
        metas: &self.link_output.metas,
        stmt_infos: &self.link_output.stmt_infos,
        symbol_db: &self.link_output.symbol_db,
        constant_value_map: &self.link_output.global_constant_symbol_map,
        inline_const_mode: self.options.optimization.inline_const.map(|config| config.mode),
        order_wrap_state: pre_chunk_order_state,
        strict_execution_order: self.options.is_strict_execution_order_enabled(),
      };
      let is_consumer_local_barrel =
        pre_chunk_order_state.is_consumer_local_reexport_route(module_idx);

      // A carrierized direct re-export barrel has no shared executable body after order lowering.
      // Its module-wide `load_dependencies` is the union of every re-export used by any entry, so
      // traversing it here would couple all routes before the per-record carrier even exists. A
      // barrel that is itself the entry still exposes its whole namespace and therefore keeps the
      // ordinary full traversal. Otherwise preserve only consumer-local waypoint chains and
      // effectful carriers unconditionally. Selected leaves come from the consuming modules'
      // precomputed initialization dependencies.
      if is_consumer_local_barrel && module_idx != entry_module_idx {
        if module_namespace_is_referenced(module, meta, pre_chunk_order_state, |idx| {
          self.link_output.metas[idx].is_included
        }) {
          // Namespace getters still reference nested namespace objects after forwarding
          // statements disappear. Preserve those owners separately from leaf init demands.
          for name in meta.sorted_and_non_ambiguous_resolved_exports.keys() {
            let symbol_ref = self
              .link_output
              .symbol_db
              .canonical_ref_resolving_namespace(meta.resolved_exports[name].symbol_ref);
            if self.link_output.module_table[symbol_ref.owner]
              .as_normal()
              .is_some_and(|owner| owner.namespace_object_ref == symbol_ref)
            {
              q.push_back(symbol_ref.owner);
            }
          }
        }
        for rec in &module.import_records {
          // A materialized namespace belongs to the consumers of that object. Adding it as an
          // unconditional waypoint would import all its getter targets into unrelated consumers.
          if rec.kind == ImportKind::Import
            && let Some(importee_idx) = rec.resolved_module
            && pre_chunk_order_state.is_consumer_local_reexport_route(importee_idx)
            && !self.link_output.metas[importee_idx]
              .module_namespace_included_reason
              .contains(ModuleNamespaceIncludedReason::Unknown)
          {
            q.push_back(importee_idx);
          }
        }
        for target in
          collect_eager_order_cjs_carriers_for_consumer_local_route(&ctx, module_idx, |_| true)
        {
          let WrappedEsmInitTarget::CjsCarrier(key) = target else {
            unreachable!("eager consumer-local target should be an order CJS carrier");
          };
          let carrier = pre_chunk_order_state
            .order_cjs_carrier(key)
            .expect("pre-chunk order CJS carrier should exist");
          q.push_back(carrier.importee);
        }
        continue;
      }
      meta.load_dependencies.iter().copied().for_each(|dep_idx| {
        q.push_back(dep_idx);
      });
      if let Some(dependencies) = init_dependencies {
        q.extend(dependencies[module_idx].iter().copied());
      }
    }
  }

  // See internal-docs/code-splitting/implementation.md#reachability-propagation.
  fn place_unselected_consumer_local_reexport_targets(
    &self,
    index_splitting_info: &mut IndexSplittingInfo,
    pre_chunk_order_state: &super::order_wrap_state::OrderWrapState,
  ) {
    if !pre_chunk_order_state.has_consumer_local_reexport_routes() {
      return;
    }
    for module in self.link_output.module_table.modules.iter().filter_map(Module::as_normal) {
      if !self.link_output.metas[module.idx].is_included
        || !index_splitting_info[module.idx].bits.is_empty()
      {
        continue;
      }
      let mut bits = index_splitting_info[module.idx].bits.clone();
      let mut is_initial = false;
      for &importer_idx in &module.importers_idx {
        if pre_chunk_order_state.is_consumer_local_reexport_route(importer_idx) {
          let importer = &index_splitting_info[importer_idx];
          bits.union(&importer.bits);
          is_initial |= importer.tags_bit_set.has_bit(ModuleTag::INITIAL_BIT);
        }
      }
      let info = &mut index_splitting_info[module.idx];
      info.share_count = bits.bit_count();
      info.bits = bits;
      if is_initial {
        info.tags_bit_set.set_bit(ModuleTag::INITIAL_BIT);
      }
    }
  }
}

pub(super) fn module_namespace_is_referenced(
  module: &NormalModule,
  meta: &LinkingMetadata,
  order_state: &super::order_wrap_state::OrderWrapState,
  importer_is_live: impl Fn(ModuleIdx) -> bool,
) -> bool {
  let reason = meta.module_namespace_included_reason;
  // An inlined import or merged dynamic entry needs a namespace even with no retained getters.
  if order_state.requires_namespace(module.namespace_object_ref, importer_is_live)
    || reason.intersects(
      ModuleNamespaceIncludedReason::SimulateFacadeChunk
        | ModuleNamespaceIncludedReason::InlinedDynamicImport,
    )
  {
    true
  } else if meta
    .deferred_namespace_stmt_info
    .is_some_and(|stmt_info_idx| meta.stmt_info_included.has_bit(stmt_info_idx))
  {
    // The kept deferred namespace object (`x_deferred`) reads the namespace, also when the module
    // has no exports. The finalizer declares it with the namespace.
    true
  } else if matches!(module.exports_kind, ExportsKind::Esm)
    // A module of a deferred closure is wrapped as ESM also with no exports, and `import()` of it
    // can read its namespace from its chunk (`ChunkGraph::lazy_dynamic_defer_host`).
    || (meta.wrapped_by_import_defer && matches!(module.exports_kind, ExportsKind::None))
  {
    reason.contains(ModuleNamespaceIncludedReason::Unknown)
      || (reason.contains(ModuleNamespaceIncludedReason::ReExportDynamicExports)
        && meta.has_dynamic_exports)
  } else {
    false
  }
}

/// The symbol that the merged CommonJS namespaces `symbols` of `chunk` link to. `symbols` is in
/// execution order. The root is the first symbol whose canonical symbol is a key of
/// `exports_to_other_chunks` (another chunk imports it, or its entry chunk exports it), else the
/// first symbol. `commit_cross_chunk_links` builds that table before the merges, and a read in
/// `cjs` output looks it up by the canonical symbol after them. Thus the canonical symbol of each
/// key must stay a key. A second key can link to the root: the chunk then exports one object under
/// two names.
fn cjs_namespace_link_root(
  chunk: &Chunk,
  symbol_db: &SymbolRefDb,
  symbols: &[SymbolRef],
) -> SymbolRef {
  symbols
    .iter()
    .copied()
    .find(|symbol_ref| {
      chunk.exports_to_other_chunks.contains_key(&symbol_db.canonical_ref_for(*symbol_ref))
    })
    .unwrap_or(symbols[0])
}

fn propagate_has_dynamic_exports(
  target: ModuleIdx,
  modules: &IndexModules,
  linking_infos: &mut LinkingMetadataVec,
  entry_level_star_records: &FxHashSet<(ModuleIdx, ImportRecordIdx)>,
  visited_modules: &mut FxHashSet<ModuleIdx>,
  invalidate_modules: &mut FxHashSet<ModuleIdx>,
) -> bool {
  if !invalidate_modules.contains(&target) || visited_modules.contains(&target) {
    return linking_infos[target].has_dynamic_exports;
  }
  visited_modules.insert(target);

  let has_dynamic_exports = match &modules[target] {
    Module::Normal(module) => {
      if matches!(module.exports_kind, ExportsKind::CommonJs) {
        true
      } else {
        module
          .import_records
          .iter_enumerated()
          .filter_map(|(rec_idx, rec)| {
            rec.resolved_module.map(|module_idx| (rec_idx, rec, module_idx))
          })
          .any(|(rec_idx, rec, module_idx)| {
            if module_idx == target || !rec.meta.contains(ImportRecordMeta::IsExportStar) {
              return false;
            }
            if entry_level_star_records.contains(&(target, rec_idx)) {
              return false;
            }
            propagate_has_dynamic_exports(
              module_idx,
              modules,
              linking_infos,
              entry_level_star_records,
              visited_modules,
              invalidate_modules,
            )
          })
      }
    }
    Module::External(_) => true,
  };

  linking_infos[target].has_dynamic_exports = has_dynamic_exports;
  invalidate_modules.remove(&target);
  has_dynamic_exports
}
