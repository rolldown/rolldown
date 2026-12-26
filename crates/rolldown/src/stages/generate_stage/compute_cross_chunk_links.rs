use super::{FinalEsmInitMetadata, GenerateStage, Sealed};
use crate::chunk_graph::ChunkGraph;
use crate::esm_init_obligations::{
  ObligationPurpose, WrappedEsmInitTarget, WrappedEsmInitTargetContext,
  canonical_ref_resolving_namespace_before_external_merge, collect_entry_reexported_wrapper_inits,
  collect_wrapped_esm_init_targets_for_import_record, for_each_init_obligation_record,
};
use crate::utils::chunk::conflict_resolver::{ConflictResolver, deconflict_order_key};
use crate::utils::chunk::determine_export_mode::classify_export_mode;
use crate::utils::chunk::normalize_preserve_entry_signature;
use crate::utils::external_import_interop::external_import_needs_interop;
use itertools::{Itertools, multizip};
use oxc_index::{IndexVec, index_vec};
use oxc_str::CompactStr;
use rolldown_common::{
  ChunkIdx, ChunkKind, ChunkMeta, CrossChunkImportItem, EntryPointKind, ExportsKind, ImportKind,
  ImportRecordIdx, ImportRecordMeta, Module, ModuleIdx, ModuleNamespaceIncludedReason, NamedImport,
  NormalModule, OutputExports, OutputFormat, PostChunkOptimizationOperation,
  PreserveEntrySignatures, RUNTIME_HELPER_NAMES, ResolvedExport, ResolvedImportRecord,
  RuntimeHelper, StaticImport, StmtInfos, SymbolOrMemberExprRef, SymbolRef, SymbolRefDb,
  UsedSymbolRefs, UsedSymbolRefsBuilder, UsedSymbolRefsView, WrapKind,
};
use rolldown_utils::index_vec_ext::IndexVecRefExt as _;
use rolldown_utils::indexmap::{FxIndexMap, FxIndexSet};
#[cfg(not(target_family = "wasm"))]
use rolldown_utils::rayon::IndexedParallelIterator;
use rolldown_utils::rayon::{
  IntoParallelRefMutIterator, ParallelBridge, ParallelIterator, ParallelSlice,
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
  hash::Hash,
  sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
  },
};
use xxhash_rust::xxh3::Xxh3;

type IndexChunkDependedSymbols = IndexVec<ChunkIdx, FxIndexSet<SymbolRef>>;
type IndexChunkImportsFromExternalModules =
  IndexVec<ChunkIdx, FxHashMap<ModuleIdx, Vec<(ModuleIdx, NamedImport)>>>;
type IndexChunkAllImportsFromExternalModules = IndexVec<ChunkIdx, FxIndexSet<ModuleIdx>>;
type IndexChunkExportedSymbols = IndexVec<ChunkIdx, FxHashMap<SymbolRef, Vec<CompactStr>>>;
type IndexCrossChunkImports = IndexVec<ChunkIdx, FxHashSet<ChunkIdx>>;
type IndexCrossChunkDynamicImports = IndexVec<ChunkIdx, FxIndexSet<ChunkIdx>>;
type IndexChunkDynamicImportsFromExternalModules = IndexVec<ChunkIdx, FxIndexSet<ModuleIdx>>;
type IndexImportsFromOtherChunks =
  IndexVec<ChunkIdx, FxHashMap<ChunkIdx, Vec<CrossChunkImportItem>>>;

/// The ranks that the source order walk of a chunk gives the chunks and the external modules that
/// it imports, in one sequence (`GenerateStage::chunk_import_ranks`).
#[derive(Default)]
pub(super) struct ChunkImportRanks {
  chunks: FxHashMap<ChunkIdx, u32>,
  pub(super) externals: FxHashMap<ModuleIdx, u32>,
  /// The earliest kept barrel that loads each unranked declaring chunk.
  barrel_by_owner: FxHashMap<ChunkIdx, ChunkIdx>,
}

/// A chunk is loaded through `import('./chunk.js')`, whose promise resolves with the chunk's
/// namespace object. Promise resolution assimilates any value with a callable `then` as a
/// thenable, so a chunk exporting `then` hijacks every dynamic import of that chunk — including
/// the `.then((n) => n.ns)` the finalizer generates to reach a merged dynamic entry, whose
/// callback then receives whatever the exported `then` resolved with instead of the namespace.
///
/// Internal cross-chunk export names are bundler-owned, so simply never hand out `then` for one.
/// Names the user can observe — an entry chunk's public exports and the export names an
/// `emitFile` consumer relies on — are a contract and keep whatever they declare.
const THENABLE_HAZARD_EXPORT_NAME: &str = "then";

pub(super) struct CrossChunkLinkState {
  pub(super) index_chunk_exported_symbols: IndexChunkExportedSymbols,
  pub(super) index_chunk_direct_imports_from_external_modules: IndexChunkImportsFromExternalModules,
  pub(super) index_chunk_indirect_imports_from_external_modules:
    IndexChunkAllImportsFromExternalModules,
  index_imports_from_other_chunks: IndexImportsFromOtherChunks,
  index_cross_chunk_imports: IndexCrossChunkImports,
  pub(super) index_cross_chunk_dynamic_imports: IndexCrossChunkDynamicImports,
  pub(super) index_chunk_dynamic_imports_from_external_modules:
    IndexChunkDynamicImportsFromExternalModules,
  pub(super) order_live_symbols: FxHashSet<SymbolRef>,
  symbol_chunk_table: SymbolChunkTable,
  inlined_constant_chunks: FxHashSet<ChunkIdx>,
}

impl CrossChunkLinkState {
  /// The chunk that owns `symbol_ref` once this derivation is committed: the chunk whose included
  /// or synthetic statement declares it, which for an order wrapper's interop symbols is not the
  /// chunk of the module that owns the symbol.
  pub(super) fn symbol_chunk(
    &self,
    symbol_ref: SymbolRef,
    symbols: &SymbolRefDb,
  ) -> Option<ChunkIdx> {
    self.symbol_chunk_table.chunk_of(symbol_ref, symbols)
  }

  /// The static importees `commit_cross_chunk_links` writes for every chunk: the edges this
  /// derivation found plus the ones chunk merging pre-wrote on `Chunk::imports_from_other_chunks`
  /// (a user-defined entry chunk referencing a chunk merged into another). Inline common chunk
  /// selection decides on this table; the commit's debug assertion checks that the written
  /// `imports_from_other_chunks` keys are exactly this table.
  pub(super) fn static_importee_table(
    &self,
    chunk_graph: &ChunkGraph,
  ) -> IndexVec<ChunkIdx, FxHashSet<ChunkIdx>> {
    chunk_graph
      .chunk_table
      .iter_enumerated()
      .map(|(chunk_idx, chunk)| {
        self.index_imports_from_other_chunks[chunk_idx]
          .keys()
          .copied()
          .chain(chunk.imports_from_other_chunks.keys().copied())
          .collect()
      })
      .collect()
  }
}

#[derive(Clone, Copy)]
pub(super) enum FinalEsmInitMetadataAvailability<'a> {
  /// The prediction pass runs before wrapper selection and final chunk topology are fixed.
  Unavailable,
  /// Final cross-chunk linking can only receive metadata through the sealed boundary.
  Sealed(&'a Sealed<FinalEsmInitMetadata>),
}

impl<'a> FinalEsmInitMetadataAvailability<'a> {
  fn sealed(self) -> Option<&'a Sealed<FinalEsmInitMetadata>> {
    match self {
      Self::Unavailable => None,
      Self::Sealed(metadata) => Some(metadata),
    }
  }
}

/// Inline-first bitset of `SymbolId` indices within one module. Almost all modules declare < 64
/// symbols, so their declared-symbol sets require zero heap allocations.
#[derive(Clone, Default)]
struct SmallSymbolBitSet(smallvec::SmallVec<[u64; 1]>);

impl SmallSymbolBitSet {
  fn insert(&mut self, index: usize) {
    let word = index / 64;
    if word >= self.0.len() {
      self.0.resize(word + 1, 0);
    }
    self.0[word] |= 1 << (index % 64);
  }

  fn contains(&self, index: usize) -> bool {
    self.0.get(index / 64).is_some_and(|bits| bits & (1 << (index % 64)) != 0)
  }

  fn for_each_set(&self, mut visit: impl FnMut(usize)) {
    for (i, &word) in self.0.iter().enumerate() {
      let mut bits = word;
      while bits != 0 {
        visit(i * 64 + bits.trailing_zeros() as usize);
        bits &= bits - 1;
      }
    }
  }
}

/// Symbol -> owning chunk, derived by [`GenerateStage::collect_depended_symbols`] for one
/// cross-chunk link pass.
///
/// The derivation used to be written into the shared symbol database mid-pass so that
/// [`GenerateStage::compute_chunk_imports`] could read it back — a load-bearing write that forced
/// every link pass, including the what-if ones, to mutate shared state and undo it afterwards.
/// Carried as pass-local data instead, the whole pass is read-only by construction: a pass whose
/// result is never committed (the prediction pass, the entry-facade edge query) simply drops its
/// table, and the final [`GenerateStage::compute_cross_chunk_links`] remains the single writer,
/// flushing its table into the database in one place for the downstream consumers of
/// `chunk_idx` (the CJS cross-chunk reference rendering in the module finalizer and the
/// chunk-export generator).
struct SymbolChunkTable {
  declared_in_owner_chunk: IndexVec<ModuleIdx, SmallSymbolBitSet>,
  module_to_chunk: IndexVec<ModuleIdx, Option<ChunkIdx>>,
  overrides: FxHashMap<SymbolRef, ChunkIdx>,
}

impl SymbolChunkTable {
  /// The chunk owning `symbol_ref`, as this pass derived it; falls back to the value already in
  /// the symbol database, mirroring the write-then-read behavior this table replaced (a symbol
  /// the pass did not assign resolves exactly as it did then).
  #[inline]
  fn chunk_of(&self, symbol_ref: SymbolRef, symbols: &SymbolRefDb) -> Option<ChunkIdx> {
    if let Some(&chunk_idx) = self.overrides.get(&symbol_ref) {
      return Some(chunk_idx);
    }
    if self
      .declared_in_owner_chunk
      .get(symbol_ref.owner)
      .is_some_and(|set| set.contains(symbol_ref.symbol.index()))
    {
      return self.module_to_chunk[symbol_ref.owner];
    }
    symbols.get(symbol_ref).chunk_idx
  }
}

impl GenerateStage<'_> {
  /// The final cross-chunk link pass is `compute_cross_chunk_link_state` followed by this commit,
  /// the single writer of the cross-chunk facts: symbol ownership, export names, and every
  /// chunk's import and export tables come from `state` and nothing else. `generate()` keeps the
  /// two halves apart because `inlineChunks` decides on the derived state and
  /// registers runtime demand in between; see internal-docs/inline-common-chunks/implementation.md.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn commit_cross_chunk_links(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    state: CrossChunkLinkState,
    used_symbol_refs: &UsedSymbolRefs,
    order_state: &super::order_wrap_state::OrderWrapState,
  ) {
    #[cfg(debug_assertions)]
    let predicted_static_import_edges = state.static_importee_table(chunk_graph);
    let CrossChunkLinkState {
      index_chunk_exported_symbols,
      mut index_chunk_direct_imports_from_external_modules,
      mut index_chunk_indirect_imports_from_external_modules,
      index_imports_from_other_chunks,
      index_cross_chunk_imports,
      index_cross_chunk_dynamic_imports,
      index_chunk_dynamic_imports_from_external_modules,
      order_live_symbols,
      symbol_chunk_table,
      inlined_constant_chunks,
    } = state;
    // The single flush of symbol->chunk ownership into the shared symbol database. Everything
    // downstream that reads `chunk_idx` — the module finalizer and the chunk-export generator
    // rendering CJS cross-chunk references — sees exactly this pass's derivation; the what-if
    // passes (prediction, the entry-facade edge query) never write at all.
    self.commit_symbol_chunk_table(&symbol_chunk_table);
    self.mark_namespace_star_externals_used(
      chunk_graph,
      &mut index_chunk_direct_imports_from_external_modules,
    );

    #[cfg(debug_assertions)]
    self.debug_assert_module_level_static_import_prediction(
      chunk_graph,
      used_symbol_refs.view(),
      &index_imports_from_other_chunks,
    );

    self.deconflict_exported_names(
      chunk_graph,
      index_chunk_exported_symbols,
      used_symbol_refs,
      &order_live_symbols,
    );

    #[cfg(debug_assertions)]
    self.debug_assert_native_chunk_namespaces(chunk_graph);

    self.preserve_entry_external_order_for_common_chunks(
      chunk_graph,
      &mut index_chunk_direct_imports_from_external_modules,
      &index_cross_chunk_imports,
      order_state,
    );

    // The strict path keeps the `exec_order` sort of chunk importees: its order analysis models
    // chunk evaluation with that order, and the plan's wrappers fix the module order. The analysis
    // does not model external imports, so they get ranks on both paths. On the strict path the ranks
    // of the chunk importees only place the external imports among the chunk imports.
    let is_strict_execution_order = self.options.is_strict_execution_order_enabled();
    let index_import_ranks = chunk_graph
      .chunk_table
      .par_iter_enumerated()
      .map(|(chunk_idx, chunk)| {
        // Only a chunk with two or more static imports has an order to choose.
        let import_count = index_cross_chunk_imports[chunk_idx].len()
          + chunk.imports_from_other_chunks.len()
          + index_chunk_direct_imports_from_external_modules[chunk_idx].len()
          + chunk.entry_level_external_module_idx.len();
        (import_count > 1)
          .then(|| self.chunk_import_ranks(chunk_graph, chunk_idx, &index_cross_chunk_imports))
      })
      .collect::<Vec<_>>();
    let index_importee_ranks = index_import_ranks
      .iter()
      .zip(chunk_graph.chunk_table.iter())
      .map(|(ranks, chunk)| {
        ranks
          .as_ref()
          .filter(|_| !is_strict_execution_order || is_empty_entry_facade_with_star(chunk))
      })
      .collect::<Vec<_>>();

    let index_sorted_cross_chunk_imports = index_cross_chunk_imports
      .par_iter_enumerated()
      .map(|(chunk_idx, cross_chunk_imports)| {
        // Include imports from `imports_from_other_chunks` which may have been
        // added during chunk merging optimization (PR #7194).
        // See: https://github.com/rolldown/rolldown/issues/7297
        let mut cross_chunk_imports = cross_chunk_imports
          .iter()
          .copied()
          .chain(chunk_graph.chunk_table[chunk_idx].imports_from_other_chunks.keys().copied())
          .collect::<Vec<_>>();
        sort_chunk_importees(
          chunk_graph,
          &mut cross_chunk_imports,
          index_importee_ranks[chunk_idx.index()],
        );
        cross_chunk_imports
      })
      .collect::<Vec<_>>();

    #[cfg(all(debug_assertions, not(feature = "skip_runtime_host_order_assert")))]
    self.debug_assert_runtime_host_keeps_evaluation_order(
      chunk_graph,
      &index_sorted_cross_chunk_imports,
      &index_importee_ranks,
    );

    let index_sorted_imports_from_other_chunks = index_imports_from_other_chunks
      .into_iter_enumerated()
      .map(|(chunk_idx, mut importee_map)| {
        for (idx, items) in &chunk_graph.chunk_table[chunk_idx].imports_from_other_chunks {
          importee_map.entry(*idx).or_default().extend_from_slice(items);
        }
        let mut importees = importee_map.keys().copied().collect::<Vec<_>>();
        sort_chunk_importees(chunk_graph, &mut importees, index_importee_ranks[chunk_idx.index()]);
        importees
          .into_iter()
          .map(|importee| {
            let items = importee_map.remove(&importee).expect("every key is in the map");
            (importee, items)
          })
          .collect::<FxIndexMap<_, _>>()
      })
      .collect::<Vec<_>>();

    let (index_sorted_imports_from_external_modules, index_static_external_imports): (
      Vec<_>,
      Vec<_>,
    ) = index_chunk_direct_imports_from_external_modules
      .into_iter_enumerated()
      .map(|(chunk_idx, mut imports_from_external_modules)| {
        let entry_level = &chunk_graph.chunk_table[chunk_idx].entry_level_external_module_idx;
        let mut static_imports = imports_from_external_modules
          .keys()
          .copied()
          .chain(
            entry_level
              .iter()
              .copied()
              .filter(|module_idx| !imports_from_external_modules.contains_key(module_idx)),
          )
          .collect_vec();
        sort_importees_by(
          &mut static_imports,
          |module_idx| self.link_output.module_table[module_idx].exec_order(),
          index_import_ranks[chunk_idx.index()].as_ref().map(|ranks| &ranks.externals),
        );
        let sorted_imports = static_imports
          .iter()
          .filter_map(|importee| {
            imports_from_external_modules
              .remove(importee)
              .map(|named_imports| (*importee, named_imports))
          })
          .collect_vec();
        (sorted_imports, static_imports)
      })
      .unzip();

    let index_static_imports = index_static_external_imports
      .into_iter()
      .enumerate()
      .map(|(index, external_imports)| {
        interleave_static_imports(
          &index_sorted_cross_chunk_imports[index],
          &external_imports,
          index_import_ranks[index].as_ref(),
        )
      })
      .collect::<Vec<_>>();

    multizip((
      chunk_graph.chunk_table.iter_mut(),
      index_sorted_imports_from_other_chunks,
      index_sorted_imports_from_external_modules,
      index_static_imports,
      index_sorted_cross_chunk_imports,
      index_cross_chunk_dynamic_imports,
      index_chunk_dynamic_imports_from_external_modules,
      index_chunk_indirect_imports_from_external_modules.iter_mut(),
    ))
    .par_bridge()
    .for_each(
      |(
        chunk,
        sorted_imports_from_other_chunks,
        imports_from_external_modules,
        static_imports,
        cross_chunk_imports,
        cross_chunk_dynamic_imports,
        dynamic_imports_from_external_modules,
        chunk_indirect_imports_from_external_modules,
      )| {
        // deduplicated
        for (module_idx, _) in &imports_from_external_modules {
          chunk_indirect_imports_from_external_modules.shift_remove(module_idx);
        }
        chunk.imports_from_other_chunks = sorted_imports_from_other_chunks;
        chunk.direct_imports_from_external_modules = imports_from_external_modules;
        chunk.static_imports = static_imports;
        chunk.cross_chunk_imports = cross_chunk_imports;
        chunk.cross_chunk_dynamic_imports =
          cross_chunk_dynamic_imports.into_iter().collect::<Vec<_>>();
        chunk.dynamic_imports_from_external_modules =
          dynamic_imports_from_external_modules.into_iter().collect::<Vec<_>>();
        chunk.import_symbol_from_external_modules =
          std::mem::take(chunk_indirect_imports_from_external_modules);
      },
    );

    self.preserve_entry_external_order_for_entry_chunks(
      chunk_graph,
      &index_import_ranks,
      order_state,
    );
    #[cfg(debug_assertions)]
    self.debug_assert_committed_cross_chunk_links(chunk_graph, predicted_static_import_edges);
    self.remove_unreferenced_constant_chunks(chunk_graph, inlined_constant_chunks);
  }

  /// Only the committed imports tell us whether another reader still needs a binding.
  /// A placement dependency can itself be an inlined constant (#12002).
  /// See internal-docs/constant-branches/implementation.md.
  fn remove_unreferenced_constant_chunks(
    &self,
    chunk_graph: &mut ChunkGraph,
    mut candidates: FxHashSet<ChunkIdx>,
  ) {
    if candidates.is_empty() {
      return;
    }
    for &idx in &chunk_graph.sorted_chunk_idx_vec {
      let chunk = &chunk_graph.chunk_table[idx];
      for target in chunk.cross_chunk_imports.iter().chain(&chunk.cross_chunk_dynamic_imports) {
        candidates.remove(target);
      }
      if candidates.is_empty() {
        return;
      }
    }
    // preserveModules also represents ordinary source modules as entry chunks.
    candidates.retain(|&idx| {
      let chunk = &chunk_graph.chunk_table[idx];
      (chunk.entry_module_idx().is_none() || self.options.preserve_modules)
        && !self.link_output.entries.contains_key(&chunk.modules[0])
        && !chunk_graph.chunk_idx_to_reference_ids.contains_key(&idx)
    });
    chunk_graph.sorted_chunk_idx_vec.retain(|idx| !candidates.contains(idx));
    for idx in candidates {
      let chunk = &mut chunk_graph.chunk_table[idx];
      let owner = chunk.modules[0];
      chunk.modules.clear();
      chunk_graph.module_to_chunk[owner] = None;
      chunk_graph.entry_module_to_entry_chunk.remove(&owner);
      chunk_graph
        .post_chunk_optimization_operations
        .insert(idx, PostChunkOptimizationOperation::Removed);
    }
  }

  #[cfg(debug_assertions)]
  fn debug_assert_committed_cross_chunk_links(
    &self,
    chunk_graph: &ChunkGraph,
    predicted_static_import_edges: IndexVec<ChunkIdx, FxHashSet<ChunkIdx>>,
  ) {
    for (chunk_idx, predicted_edges) in predicted_static_import_edges.into_iter_enumerated() {
      let actual_edges =
        chunk_graph.chunk_table[chunk_idx].imports_from_other_chunks.keys().copied().collect();
      debug_assert_eq!(
        predicted_edges, actual_edges,
        "predicted static chunk import edges diverged for chunk {chunk_idx:?}",
      );
    }

    // Empty entry facades (order-wrap trigger facades and dynamic-entry facades) hold zero modules,
    // so they export no symbols and nothing can depend on them across a *static* import — their only
    // inbound edges are dynamic, routed through `entry_module_to_entry_chunk` outside the static SCC
    // graph. The emergent-cycle projector relies on this to soundly omit facade edges from its
    // static chunk-SCC search (`post_lowering_import_edges` doc): a facade can never sit inside a
    // static cycle, so the "entry-facade transitive init imports" edge source is not constructible.
    // Assert it so a future change that gives a facade static indegree trips here instead of silently
    // defeating the projection.
    if self.options.is_strict_execution_order_enabled() {
      let empty_facades = chunk_graph
        .chunk_table
        .iter_enumerated()
        .filter(|(_, chunk)| {
          matches!(chunk.kind, ChunkKind::EntryPoint { .. }) && chunk.modules.is_empty()
        })
        .map(|(idx, _)| idx)
        .collect::<FxHashSet<_>>();
      if !empty_facades.is_empty() {
        for chunk in chunk_graph.chunk_table.iter() {
          for importee in chunk.imports_from_other_chunks.keys() {
            debug_assert!(
              !empty_facades.contains(importee),
              "an empty entry facade gained a static import edge, defeating the projector's \
               zero-static-indegree assumption",
            );
          }
        }
      }
    }
  }

  /// Returns a rank for each other chunk that the code of a chunk reaches. The ranks follow a
  /// depth-first walk of the static imports that tree shaking keeps, in source order. A chunk gets
  /// its rank when the walk first reaches it. The walk stops at a module of another chunk, because
  /// that chunk orders its own imports.
  ///
  /// The walk starts at the module that leads the chunk. For an entry chunk, that is the entry
  /// module. The other modules of the chunk come last, for a module that the entry module does not
  /// reach. For a common chunk, that is the module that runs last. When one module leads a common
  /// chunk, every other module of the chunk runs because the lead module imports it, directly or
  /// indirectly. So the lead module runs last, also when the chunk has an import cycle
  /// (`code_splitting/chunk_import_order_common_chunk_cycle`). This is not the module that
  /// `assign_chunk_exec_orders` keys the chunk `exec_order` on: that is `modules[0]`, the module
  /// that runs first.
  ///
  /// The code of the lead module defines the order of its imports, as in Rollup. `exec_order` comes
  /// from one walk over all entries. Thus a module that an earlier entry imports can sort before a
  /// module that this chunk imports first (`code_splitting/chunk_import_source_order`).
  ///
  /// When the module that runs last does not reach every other module of a common chunk, several
  /// modules lead the chunk. The result is then empty and the chunk keeps the `exec_order` sort. The
  /// code of the lead modules does not say which of their imports comes first. The entries do:
  /// `exec_order` has the order in which the entries first reached those imports
  /// (`code_splitting/chunk_import_order_common_chunk_interleaving`). Rollup sorts the lead modules
  /// by execution order instead, which loses that order.
  ///
  /// The walk also ranks the external modules that it reaches. The chunks and the external modules
  /// take their ranks from one sequence, so that `interleave_static_imports` can write the chunk
  /// imports and the external imports in one order.
  /// See internal-docs/code-splitting/implementation.md#chunk-import-order.
  pub(super) fn chunk_import_ranks(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    imports: &IndexCrossChunkImports,
  ) -> ChunkImportRanks {
    let chunk = &chunk_graph.chunk_table[chunk_idx];
    let module_table = &self.link_output.module_table;
    let runtime_idx = self.link_output.runtime.id();
    let mut ranks = FxHashMap::default();
    let mut external_ranks = FxHashMap::default();
    let mut next_rank = 0u32;
    let mut take_rank = || {
      let rank = next_rank;
      next_rank = next_rank.checked_add(1).expect("Too many importees, u32 overflowed.");
      rank
    };
    // The stack pops the lead module first.
    let mut importees = vec![];
    let mut visited = FxHashSet::default();
    let mut stack = match chunk.kind {
      ChunkKind::EntryPoint { module, .. } => {
        if chunk.modules.is_empty()
          && !chunk.entry_level_external_module_idx.is_empty()
          && let Some(host) = chunk_graph.module_to_chunk[module]
          && host != chunk_idx
        {
          // Empty entry facade with entry-level `export *`: load the entry module's host chunk
          // before any direct re-export shortcut chunk (e.g., `export { v } from "./m2.js"`),
          // so externals imported by the host run before those of re-exported sub-chunks.
          ranks.entry(host).or_insert_with(&mut take_rank);
          visited.insert(module);
          self.push_kept_static_importees(module, &mut importees);
          if let Some(normal) = module_table[module].as_normal() {
            for rec in &normal.import_records {
              if rec.meta.contains(ImportRecordMeta::IsExportStar)
                && let Some(target) = rec.resolved_module
              {
                importees.push(target);
              }
            }
          }
          importees.drain(..).rev().collect::<Vec<_>>()
        } else {
          chunk.modules.iter().rev().copied().chain(std::iter::once(module)).collect::<Vec<_>>()
        }
      }
      ChunkKind::Common => {
        // The runtime module has no import records, so no module of the chunk imports it.
        let Some(lead_module) = chunk
          .modules
          .iter()
          .copied()
          .filter(|&module_idx| module_idx != runtime_idx)
          .max_by_key(|&module_idx| module_table[module_idx].exec_order())
        else {
          return ChunkImportRanks::default();
        };
        vec![lead_module]
      }
    };
    let mut walked = 0;
    while let Some(module_idx) = stack.pop() {
      if !visited.insert(module_idx) {
        continue;
      }
      match chunk_graph.module_to_chunk[module_idx] {
        Some(importee) if importee != chunk_idx => {
          ranks.entry(importee).or_insert_with(&mut take_rank);
        }
        Some(_) => {
          walked += 1;
          // The runtime only imports helper externals such as `node:module`, which keep their
          // `exec_order` position.
          if module_idx != runtime_idx {
            self.push_kept_static_importees(module_idx, &mut importees);
            stack.extend(importees.drain(..).rev());
          }
        }
        None => {
          if module_table[module_idx].is_external() {
            external_ranks.insert(module_idx, take_rank());
          }
        }
      }
    }
    if matches!(chunk.kind, ChunkKind::Common) {
      let module_count =
        chunk.modules.iter().filter(|&&module_idx| module_idx != runtime_idx).count();
      if walked < module_count {
        return ChunkImportRanks::default();
      }
    }
    // Only an unranked direct import can be a shortcut around a kept barrel (#12162).
    let barrel_by_owner = if !self.options.is_strict_execution_order_enabled()
      && ranks.len() + external_ranks.len() > 1
      && imports[chunk_idx].iter().any(|&idx| {
        !ranks.contains_key(&idx) && chunk_graph.chunk_table[idx].modules != [runtime_idx]
      }) {
      self.barrel_owners(chunk_graph, chunk_idx, imports, &ranks)
    } else {
      FxHashMap::default()
    };
    ChunkImportRanks { chunks: ranks, externals: external_ranks, barrel_by_owner }
  }

  /// The earliest barrel for each direct import that the source order walk missed.
  /// See internal-docs/code-splitting/implementation.md#chunk-import-order.
  fn barrel_owners(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    imports: &IndexCrossChunkImports,
    ranks: &FxHashMap<ChunkIdx, u32>,
  ) -> FxHashMap<ChunkIdx, ChunkIdx> {
    let modules = &self.link_output.module_table;
    let chunk_of = |idx: ModuleIdx| chunk_graph.module_to_chunk[idx];
    let loads = |from: ChunkIdx, to: ChunkIdx| {
      imports[from].contains(&to)
        || chunk_graph.chunk_table[from].imports_from_other_chunks.contains_key(&to)
    };
    let mut barrels = FxHashMap::default();
    let mut protected = FxHashSet::default();
    for &idx in &chunk_graph.chunk_table[chunk_idx].modules {
      let Some(module) = modules[idx].as_normal() else { continue };
      for import in module.named_imports.values() {
        let record = &module.import_records[import.record_idx];
        let symbol =
          self.link_output.symbol_db.canonical_ref_resolving_namespace(import.imported_as);
        // An earlier fold can still require another owner after its declaration
        // disappears. See internal-docs/inline-const/design.md.
        if let Some(owners) = self.link_output.inlined_constant_folded_owners.get(&symbol) {
          protected.extend(owners.iter().copied().filter_map(chunk_of));
        }
        let Some(owner) = chunk_of(symbol.owner) else { continue };
        if ranks.contains_key(&owner) || !imports[chunk_idx].contains(&owner) {
          continue;
        }
        let Some(barrel) = record.resolved_module.and_then(chunk_of) else {
          protected.insert(owner);
          continue;
        };
        if !record.kind.is_static()
          || record.is_defer_phase()
          || import.imported.is_star()
          || modules[symbol.owner].namespace_object_ref() == Some(symbol)
          // There is no earlier source import to protect if this barrel comes first.
          || ranks.get(&barrel).is_none_or(|&rank| rank == 0)
          || !loads(chunk_idx, barrel)
        {
          protected.insert(owner);
          continue;
        }
        // Choose before checking the emitted edge. A later barrel that does load the
        // owner cannot stand in for an earlier one that only re-exports its binding.
        barrels
          .entry(owner)
          .and_modify(|earlier| {
            if ranks[&barrel] < ranks[earlier] {
              *earlier = barrel;
            }
          })
          .or_insert(barrel);
      }
    }
    let runtime = self.link_output.runtime.id();
    let mut on_path = FxHashMap::default();
    barrels.retain(|&owner, &mut barrel| {
      !protected.contains(&owner)
        && loads(barrel, owner)
        // A pure module may capture state before an earlier import mutates it.
        && (self.options.treeshake.is_none()
          || chunk_graph.chunk_table[owner].modules.iter().all(|&idx| {
            idx == runtime || modules[idx].side_effects().has_side_effects()
          }))
        && !Self::reaches_static_cycle(chunk_graph, imports, owner, &mut on_path)
    });
    self.remove_hidden_owners(chunk_graph, chunk_idx, imports, ranks, &mut barrels);
    barrels
  }

  /// A retained chunk can lose the load of an owner behind a removed forwarder,
  /// even for a side-effect import. Compare the source and emitted paths up to
  /// each barrel. A path that still loads the owner needs no protection.
  /// See internal-docs/code-splitting/implementation.md#chunk-import-order.
  fn remove_hidden_owners(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    imports: &IndexCrossChunkImports,
    ranks: &FxHashMap<ChunkIdx, u32>,
    barrels: &mut FxHashMap<ChunkIdx, ChunkIdx>,
  ) {
    let Some(last_rank) = barrels.values().map(|barrel| ranks[barrel]).max() else { return };
    let modules = &self.link_output.module_table;
    let mut roots = vec![];
    for &idx in &chunk_graph.chunk_table[chunk_idx].modules {
      let Some(module) = modules[idx].as_normal() else { continue };
      let mut kept = self.kept_importee(idx);
      for record in &module.import_records {
        if !record.kind.is_static() {
          continue;
        }
        let Some(target) = record.resolved_module else { continue };
        let chunk = chunk_graph.module_to_chunk[target];
        // Removed and deferred paths have no reliable rank. Check them first.
        let rank = if record.is_defer_phase() || !kept(target) {
          None
        } else if chunk == Some(chunk_idx) {
          continue;
        } else {
          chunk.and_then(|idx| ranks.get(&idx).copied())
        };
        if rank.is_none_or(|rank| rank < last_rank) {
          roots.push((rank, target));
        }
      }
    }

    // The first visit to a module or chunk is its earliest load. Share both
    // walks across all owners and across roots with common dependencies.
    roots.sort_unstable_by_key(|&(rank, _)| rank);
    let mut loaded = FxHashSet::default();
    let mut pending_chunks = vec![];
    let mut seen = FxHashSet::default();
    let mut pending = vec![];
    for (rank, target) in roots {
      if rank.is_some()
        && let Some(chunk) = chunk_graph.module_to_chunk[target]
      {
        pending_chunks.push(chunk);
      }
      pending.push(target);
      while let Some(idx) = pending.pop() {
        if !seen.insert(idx) {
          continue;
        }
        if let Some(owner) = chunk_graph.module_to_chunk[idx]
          && let Some(barrel) = barrels.get(&owner)
          && rank.is_none_or(|rank| rank < ranks[barrel])
        {
          // Only walk emitted imports when a source path actually reaches an owner.
          while let Some(chunk) = pending_chunks.pop() {
            if loaded.insert(chunk) {
              pending_chunks.extend(imports[chunk].iter().copied());
              pending_chunks
                .extend(chunk_graph.chunk_table[chunk].imports_from_other_chunks.keys().copied());
            }
          }
          if !loaded.contains(&owner) {
            barrels.remove(&owner);
            if barrels.is_empty() {
              return;
            }
          }
        }
        Self::push_static_import_targets(modules, idx, &mut pending);
      }
    }
  }

  // Delaying a direct import can change the entry into any static cycle it reaches.
  // Share completed paths across owners, including imports added by chunk merging.
  // See internal-docs/code-splitting/implementation.md#chunk-import-order.
  fn reaches_static_cycle(
    chunk_graph: &ChunkGraph,
    imports: &IndexCrossChunkImports,
    owner: ChunkIdx,
    on_path: &mut FxHashMap<ChunkIdx, bool>,
  ) -> bool {
    if let Some(&cyclic) = on_path.get(&owner) {
      return cyclic;
    }
    let dependencies = |chunk: ChunkIdx| {
      imports[chunk].iter().chain(chunk_graph.chunk_table[chunk].imports_from_other_chunks.keys())
    };
    if imports[owner].is_empty()
      && chunk_graph.chunk_table[owner].imports_from_other_chunks.is_empty()
    {
      return false;
    }
    let mut stack = vec![(owner, dependencies(owner))];
    on_path.insert(owner, true);
    while let Some((current, importees)) = stack.last_mut() {
      let Some(&next) = importees.next() else {
        on_path.insert(*current, false);
        stack.pop();
        continue;
      };
      match on_path.get(&next) {
        // All chunks still on the stack reach this cycle, so leave them marked.
        Some(true) => return true,
        Some(false) => {}
        None => {
          on_path.insert(next, true);
          stack.push((next, dependencies(next)));
        }
      }
    }
    false
  }

  /// Whether the code of a chunk imports another chunk: a module of the chunk has a static import
  /// that tree shaking keeps, and the import leads to a module of the other chunk.
  pub(super) fn chunk_imports_chunk(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    importee_chunk_idx: ChunkIdx,
  ) -> bool {
    let mut importees = vec![];
    chunk_graph.chunk_table[chunk_idx].modules.iter().any(|&module_idx| {
      self.push_kept_static_importees(module_idx, &mut importees);
      importees
        .drain(..)
        .any(|importee| chunk_graph.module_to_chunk[importee] == Some(importee_chunk_idx))
    })
  }

  /// The modules that declare the constants that the included statements of a module read, by name
  /// or as a namespace member such as `ns.SIZE`, in source order. Each constant is followed by the
  /// kept modules whose constants a later inline pass folded into it.
  fn read_constant_owners(&self, module_idx: ModuleIdx) -> FxIndexSet<ModuleIdx> {
    if self.link_output.global_constant_symbol_map.is_empty() {
      return FxIndexSet::default();
    }
    let meta = &self.link_output.metas[module_idx];
    let mut owners = FxIndexSet::default();
    for (stmt_idx, stmt_info) in self.link_output.stmt_infos[module_idx].iter_enumerated() {
      if !meta.stmt_info_included.has_bit(stmt_idx) {
        continue;
      }
      for reference in &stmt_info.referenced_symbols {
        let symbol_ref = match reference {
          SymbolOrMemberExprRef::Symbol(symbol_ref) => Some(*symbol_ref),
          SymbolOrMemberExprRef::MemberExpr(member_expr) => {
            member_expr.represent_symbol_ref(&meta.resolved_member_expr_refs)
          }
        };
        let Some(symbol_ref) = symbol_ref else { continue };
        let canonical_ref = self.link_output.symbol_db.canonical_ref_for(symbol_ref);
        if self.link_output.global_constant_symbol_map.contains_key(&canonical_ref) {
          owners.insert(canonical_ref.owner);
          // A later inline pass folds constants from further modules into this value. Inclusion
          // records the modules among them that still have to load. See
          // internal-docs/inline-const/design.md.
          if let Some(folded_owners) =
            self.link_output.inlined_constant_folded_owners.get(&canonical_ref)
          {
            owners.extend(folded_owners.iter().copied());
          }
        }
      }
    }
    owners
  }

  /// Whether the output keeps the module that declares an inlined constant, because the module or
  /// one of its dependencies has side effects.
  fn keeps_constant_owner(&self, owner: ModuleIdx) -> bool {
    self.link_output.module_table[owner].side_effects().has_side_effects()
      || self.link_output.metas[owner]
        .has_side_effectful_dependency(&self.link_output.module_table.modules)
  }

  /// Whether an included statement already imports a chunk through a live binding
  /// or an inlined constant whose owner must run.
  pub(super) fn imports_chunk_via_included_reference(
    &self,
    importer: ModuleIdx,
    importee: ChunkIdx,
    chunk_graph: &ChunkGraph,
    used_symbol_refs: UsedSymbolRefsView<'_>,
  ) -> bool {
    let meta = &self.link_output.metas[importer];
    let symbols = &self.link_output.symbol_db;
    let order_live_symbols = FxHashSet::default();
    self.link_output.stmt_infos[importer].iter_enumerated().any(|(stmt_idx, stmt)| {
      meta.stmt_info_included.has_bit(stmt_idx)
        && stmt.referenced_symbols.iter().any(|reference| {
          let symbol = match reference {
            SymbolOrMemberExprRef::Symbol(symbol) => Some(*symbol),
            SymbolOrMemberExprRef::MemberExpr(member) => {
              member.represent_symbol_ref(&meta.resolved_member_expr_refs)
            }
          };
          symbol.is_some_and(|symbol| {
            let symbol = symbols.canonical_ref_resolving_namespace(symbol);
            chunk_graph.module_to_chunk[symbol.owner] == Some(importee)
              && self.cross_chunk_symbol_is_live(used_symbol_refs, &order_live_symbols, symbol)
          })
        })
    }) || self.read_constant_owners(importer).into_iter().any(|module_idx| {
      // Included constant references survive the filter in predicted_static_import_targets.
      chunk_graph.module_to_chunk[module_idx] == Some(importee)
        && meta.load_dependencies.contains(&module_idx)
        && self.keeps_constant_owner(module_idx)
    })
  }

  /// The inlined constants that the included statements of a module read through a namespace
  /// import, such as `ns.SIZE` for `import * as ns from './ui.js'`, each with the record of that
  /// import. Only constants whose module the output keeps count, because the output imports the
  /// chunk of such a module for them. They are sorted by the `exec_order` of their modules, the
  /// order that the chunks have without ranks.
  fn namespace_constant_reads(&self, module: &NormalModule) -> Vec<(ImportRecordIdx, SymbolRef)> {
    if !module.named_imports.values().any(|named_import| named_import.imported.is_star()) {
      return vec![];
    }
    let meta = &self.link_output.metas[module.idx];
    let mut reads = vec![];
    for (stmt_idx, stmt_info) in self.link_output.stmt_infos[module.idx].iter_enumerated() {
      if !meta.stmt_info_included.has_bit(stmt_idx) {
        continue;
      }
      for reference in &stmt_info.referenced_symbols {
        let SymbolOrMemberExprRef::MemberExpr(member_expr) = reference else {
          continue;
        };
        let Some(named_import) = module.named_imports.get(&member_expr.object_ref) else {
          continue;
        };
        if !named_import.imported.is_star() {
          continue;
        }
        let Some(symbol_ref) = member_expr.represent_symbol_ref(&meta.resolved_member_expr_refs)
        else {
          continue;
        };
        let canonical_ref = self.link_output.symbol_db.canonical_ref_for(symbol_ref);
        if self.link_output.global_constant_symbol_map.contains_key(&canonical_ref)
          && self.keeps_constant_owner(canonical_ref.owner)
        {
          reads.push((named_import.record_idx, symbol_ref));
        }
      }
    }
    let symbol_db = &self.link_output.symbol_db;
    reads.sort_by_key(|&(_, symbol_ref)| {
      self.link_output.module_table[symbol_db.canonical_ref_for(symbol_ref).owner].exec_order()
    });
    reads
  }

  /// Returns a predicate for the static dependencies of `module_idx` that the output loads.
  /// `load_dependencies` includes side-effect-free entry edges kept only for chunk placement
  /// (`placement_entries` in `patch_module_dependencies`). With tree shaking enabled, those entries
  /// count only when the module references one of their bindings.
  pub(super) fn kept_importee(&self, module_idx: ModuleIdx) -> impl FnMut(ModuleIdx) -> bool {
    let load_dependencies = &self.link_output.metas[module_idx].load_dependencies;
    let mut symbol_owners = None;
    move |dependency| {
      load_dependencies.contains(&dependency)
        && (self.options.treeshake.is_none()
          || !self.link_output.entries.contains_key(&dependency)
          || self.link_output.module_table[dependency].side_effects().has_side_effects()
          || symbol_owners
            .get_or_insert_with(|| self.referenced_symbol_owners(module_idx))
            .contains(&dependency))
    }
  }

  /// Pushes kept static importees in source order. An import that is not kept can still get bindings
  /// that other modules declare, for example through a re-export module that tree shaking removes.
  /// Such an import leads to the modules that declare those bindings, because the output imports
  /// the bindings from there.
  /// Returns the number of eager (non-defer-phase) static importees pushed at the front of the
  /// newly appended slice.
  pub(super) fn push_kept_static_importees(
    &self,
    module_idx: ModuleIdx,
    importees: &mut Vec<ModuleIdx>,
  ) -> usize {
    let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
      return 0;
    };
    let start_len = importees.len();
    let mut eager_len = 0;
    let mut is_kept = self.kept_importee(module_idx);
    let mut binding_owners = None;
    // Rank eager edges first. Loading a shared chunk for a deferred binding can run unrelated
    // eager modules in that chunk. See internal-docs/import-defer/implementation.md.
    let import_defer = self.options.experimental.is_import_defer_enabled();
    let deferred = import_defer.then(|| {
      module.import_records.iter_enumerated().filter(|(_, record)| record.is_defer_phase())
    });
    let records = module
      .import_records
      .iter_enumerated()
      .filter(move |(_, record)| !import_defer || !record.is_defer_phase())
      .chain(deferred.into_iter().flatten());
    for (record_idx, record) in records {
      if !record.kind.is_static() {
        continue;
      }
      let Some(importee) = record.resolved_module else {
        continue;
      };
      if is_kept(importee) {
        importees.push(importee);
        if !import_defer || !record.is_defer_phase() {
          eager_len = importees.len() - start_len;
        }
        continue;
      }
      // The modules that declare the bindings of each import record, sorted by record: the bindings
      // that it imports by name, and the inlined constants read through it as a namespace whose
      // modules the output keeps, such as `ns.SIZE`. The runtime chunk is not ranked, so that it
      // keeps its position.
      let binding_owners = binding_owners.get_or_insert_with(|| {
        let symbol_db = &self.link_output.symbol_db;
        let runtime_idx = self.link_output.runtime.id();
        let mut owners = module
          .named_imports
          .values()
          .map(|named_import| (named_import.record_idx, named_import.imported_as))
          .chain(self.namespace_constant_reads(module))
          .flat_map(|(record_idx, symbol_ref)| {
            let canonical_ref = symbol_db.canonical_ref_for(symbol_ref);
            let namespace_owner = symbol_db
              .get(canonical_ref)
              .namespace_alias
              .as_ref()
              .map(|ns| ns.namespace_ref.owner);
            std::iter::once(canonical_ref.owner)
              .chain(namespace_owner)
              .map(move |owner| (record_idx, owner))
          })
          .filter(|&(_, owner)| owner != module_idx && owner != runtime_idx)
          .collect::<Vec<_>>();
        owners.sort_by_key(|&(record_idx, _)| record_idx);
        owners
      });
      let start = binding_owners.partition_point(|&(idx, _)| idx < record_idx);
      importees.extend(
        binding_owners[start..]
          .iter()
          .take_while(|&&(idx, _)| idx == record_idx)
          .map(|&(_, owner)| owner)
          .filter(|&owner| is_kept(owner)),
      );
      if !import_defer || !record.is_defer_phase() {
        eager_len = importees.len() - start_len;
      }
    }
    eager_len
  }

  /// Compute provisional links for order analysis. Uses an empty order state and explicitly marks
  /// final-init metadata unavailable, so the edges are the *pre-lowering* baseline topology (value
  /// and side-effect imports, before wrapping adds `init_*` imports). The emergent-cycle fixpoint
  /// layers the plan's `init_*` forwarding edges on top of this baseline
  /// (`post_lowering_import_edges`). Read-only: the symbol ownership this pass derives is dropped
  /// with its table, so no provisional values ever reach the symbol database.
  pub(super) fn predicted_static_import_edges(
    &self,
    chunk_graph: &ChunkGraph,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) -> IndexVec<ChunkIdx, FxHashSet<ChunkIdx>> {
    let empty_order_state = super::order_wrap_state::OrderWrapState::default();
    let state = self.compute_cross_chunk_link_state(
      chunk_graph,
      used_symbol_refs_builder.view(),
      &empty_order_state,
      FinalEsmInitMetadataAvailability::Unavailable,
    );
    Self::static_import_edges_of(chunk_graph, state)
  }

  /// The static chunk->chunk import edges the *final* cross-chunk link pass will compute, asked
  /// before that pass runs.
  ///
  /// Unlike [`Self::predicted_static_import_edges`] this is not a prediction: it drives the same
  /// machinery with the fully lowered [`OrderWrapState`](super::order_wrap_state::OrderWrapState)
  /// and the real final init metadata, so every edge source the final pass registers — value
  /// references, `init_*` forwarding, retained re-export overlays, transitive init obligations —
  /// is present, with no re-derived approximation that could silently miss one.
  ///
  /// The entry-facade decision in `create_order_wrap_entry_facades` needs exactly this: an entry's
  /// inline `init_E()` trigger is only safe while nothing *else* loads the chunk hosting `E`.
  ///
  /// Answering it here is sound because the facade split cannot invalidate the answer. A facade is
  /// an empty chunk that takes over the entry role from the implementation chunk: it adds one
  /// importer of that implementation chunk (itself), and it inherits — never widens — the outgoing
  /// edges the implementation chunk had as an entry chunk. So for every *other* chunk the relation
  /// "some chunk other than me imports me" is unchanged, and all facade decisions can be taken
  /// together from this one pre-facade snapshot.
  ///
  /// The symbol->chunk ownership the pass derives stays in its pass-local [`SymbolChunkTable`] and
  /// is dropped with the state, so this query is read-only by construction and the final pass is
  /// still the only writer of the symbol database.
  pub(super) fn lowered_static_import_edges(
    &self,
    chunk_graph: &ChunkGraph,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
    order_state: &super::order_wrap_state::OrderWrapState,
    final_esm_init_metadata: &Sealed<FinalEsmInitMetadata>,
  ) -> IndexVec<ChunkIdx, FxHashSet<ChunkIdx>> {
    let state = self.compute_cross_chunk_link_state(
      chunk_graph,
      used_symbol_refs_builder.view(),
      order_state,
      FinalEsmInitMetadataAvailability::Sealed(final_esm_init_metadata),
    );
    Self::static_import_edges_of(chunk_graph, state)
  }

  /// Asserts the rule of `runtime_host_keeps_evaluation_order` on the final links. A chunk that
  /// hosts the runtime module has chunk `exec_order` 0, so a chunk that imports the host can list its
  /// imports in a different order than with a standalone runtime. This is harmless only when the
  /// chunks still evaluate in the same order. The host check predicts the import edges before the
  /// merge, and `preserve_strict_entry_signatures` can turn an entry chunk host into a common chunk
  /// after the check. So a change of the evaluation order shows up here in the test suite.
  #[cfg(all(debug_assertions, not(feature = "skip_runtime_host_order_assert")))]
  fn debug_assert_runtime_host_keeps_evaluation_order(
    &self,
    chunk_graph: &ChunkGraph,
    index_sorted_cross_chunk_imports: &[Vec<ChunkIdx>],
    index_importee_ranks: &[Option<&ChunkImportRanks>],
  ) {
    if self.options.is_strict_execution_order_enabled() {
      return;
    }
    let runtime_idx = self.link_output.runtime.id();
    let Some(host) = chunk_graph.module_to_chunk[runtime_idx] else {
      return;
    };
    let host_chunk = &chunk_graph.chunk_table[host];
    if !matches!(host_chunk.kind, ChunkKind::Common) || host_chunk.modules.len() < 2 {
      return;
    }
    // The key of `assign_chunk_exec_orders`, with the host keyed on its first module that is not
    // the runtime module: the order that the host has with a standalone runtime.
    let module_table = &self.link_output.module_table;
    let standalone_key = |chunk_idx: ChunkIdx| {
      let chunk = &chunk_graph.chunk_table[chunk_idx];
      match chunk.kind {
        ChunkKind::EntryPoint { module, .. } => (
          self.entry_chunk_exec_order(&chunk_graph.module_to_chunk, chunk_idx, chunk, module),
          false,
        ),
        ChunkKind::Common => {
          let lead = chunk
            .modules
            .iter()
            .copied()
            .find(|&module_idx| module_idx != runtime_idx)
            .unwrap_or(chunk.modules[0]);
          (module_table[lead].exec_order(), true)
        }
      }
    };
    // The imports of a chunk in the order that they have with a standalone runtime. Only a list
    // with the host can change.
    let standalone_importees = |chunk_idx: ChunkIdx| {
      let mut importees = index_sorted_cross_chunk_imports[chunk_idx.index()].clone();
      if importees.contains(&host) {
        sort_chunk_importees_by(
          &mut importees,
          standalone_key,
          index_importee_ranks[chunk_idx.index()],
        );
      }
      importees
    };
    let hosted_importees =
      |chunk_idx: ChunkIdx| index_sorted_cross_chunk_imports[chunk_idx.index()].clone();
    for (chunk_idx, _) in chunk_graph.chunk_table.iter_enumerated() {
      let sorted = &index_sorted_cross_chunk_imports[chunk_idx.index()];
      if chunk_idx == host
        || sorted.len() < 2
        || !sorted.contains(&host)
        || !chunk_graph.chunk_is_live(chunk_idx)
        || standalone_importees(chunk_idx) == *sorted
      {
        continue;
      }
      let standalone = chunk_evaluation_order(chunk_idx, &standalone_importees);
      let hosted = chunk_evaluation_order(chunk_idx, &hosted_importees);
      debug_assert!(
        standalone == hosted,
        "the runtime host {host:?} changes the evaluation order of chunk {chunk_idx:?}: {hosted:?} instead of {standalone:?}"
      );
    }
  }

  /// Reconciles the module-level prediction (`predicted_static_import_targets` plus
  /// `entry_export_service_targets`) against the static chunk imports this pass just derived.
  /// The already-loaded fold consumed that prediction before chunks existed, with two
  /// obligations: the fold's cycle check must see every emitted edge, and its entry reachability
  /// must not claim a side effect the emitted graph never runs. The contract is therefore
  /// one-and-a-half-sided:
  /// - every edge this pass derives must be predicted (a miss is the cycle-check bug class
  ///   pinned by `optimization/chunk_merging/already_loaded_entry_reexport_service_edge`),
  ///   except edges whose every import item is a runtime-owned symbol: per-chunk runtime-helper
  ///   demands and CJS-format interop request those at emission time and the module-level walk
  ///   does not model them;
  /// - a predicted *entry-export service* edge with a side-effectful target must be emitted.
  ///   Those targets exceed `load_dependencies`, so nothing but their liveness gate keeps entry
  ///   reachability truthful; this direction validates that the gate mirrors emission. The base
  ///   prediction is exempt from this direction: it filters `load_dependencies`, the same edges
  ///   the pre-prediction bits reachability trusted, so its over-predictions are exactly
  ///   main-parity — e.g. constant inlining drops a symbol's import without touching
  ///   `load_dependencies`, and can still orphan an annotated-side-effectful chunk: a
  ///   side-effectful module between a removed barrel and a side-effect-free declaring module ends
  ///   up in a chunk that no entry imports (#10688).
  ///
  /// Service imports hang on the entry (possibly facade) chunk, so entry chunks predict them via
  /// their `entry_module_idx` — hosted or not — plus the facade edge to the chunk hosting a
  /// moved-away entry module.
  ///
  /// Scope: the hard direction covers the edges derived here (`index_imports_from_other_chunks`).
  /// Edges pre-populated on `Chunk::imports_from_other_chunks` by chunk merging postdate the fold
  /// and answer to `would_create_circular_dependency`, not to this prediction; they only join the
  /// union used by the soft direction. This validates the prediction *function* on the final
  /// state — the fold's decision-time snapshot predates the inclusion replays, which is why the
  /// fold's own cycle graph over-approximates liveness instead of trusting it.
  #[cfg(debug_assertions)]
  fn debug_assert_module_level_static_import_prediction(
    &self,
    chunk_graph: &ChunkGraph,
    used_symbol_refs_view: UsedSymbolRefsView<'_>,
    index_imports_from_other_chunks: &IndexImportsFromOtherChunks,
  ) {
    if self.options.is_strict_execution_order_enabled() || self.options.preserve_modules {
      return;
    }
    let runtime_idx = self.link_output.runtime.id();
    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      // A chunk with no modules is either a live entry facade or a husk left behind by facade
      // elimination, runtime-chunk merging, or dynamic-entry absorption; the two are not
      // distinguishable here and a husk gets no emission edges at all. Module-level prediction
      // has nothing to say about either (their only edges are the emission-owned facade and
      // service imports), so they are out of this contract's scope.
      if chunk.modules.is_empty() {
        continue;
      }
      // Predicted edge -> whether a side-effectful target reaches it through the service
      // extension (the only component held to the soft direction).
      let mut predicted: FxHashMap<ChunkIdx, bool> = FxHashMap::default();
      let note_target =
        |target: ModuleIdx, from_service: bool, predicted: &mut FxHashMap<ChunkIdx, bool>| {
          if let Some(target_chunk_idx) = chunk_graph.module_to_chunk[target]
            && target_chunk_idx != chunk_idx
          {
            let side_effectful = from_service
              && self.link_output.module_table[target].side_effects().has_side_effects();
            *predicted.entry(target_chunk_idx).or_insert(false) |= side_effectful;
          }
        };
      for &module_idx in &chunk.modules {
        for target in self.predicted_static_import_targets(module_idx) {
          note_target(target, false, &mut predicted);
        }
      }
      if let ChunkKind::EntryPoint { module: entry_module_idx, .. } = chunk.kind {
        let mut service_targets = vec![];
        self.entry_export_service_targets(
          entry_module_idx,
          used_symbol_refs_view,
          false,
          &mut service_targets,
        );
        for target in service_targets {
          note_target(target, true, &mut predicted);
        }
        if !chunk.modules.contains(&entry_module_idx) {
          // The facade runs its moved-away entry module by importing the chunk hosting it.
          if let Some(host_chunk_idx) = chunk_graph.module_to_chunk[entry_module_idx]
            && host_chunk_idx != chunk_idx
          {
            predicted.entry(host_chunk_idx).or_insert(false);
          }
        }
      }
      for (importee_chunk_idx, items) in &index_imports_from_other_chunks[chunk_idx] {
        let runtime_requested_only =
          !items.is_empty() && items.iter().all(|item| item.import_ref.owner == runtime_idx);
        debug_assert!(
          runtime_requested_only || predicted.contains_key(importee_chunk_idx),
          "emitted static import {chunk_idx:?} -> {importee_chunk_idx:?} was not predicted; the \
           already-loaded cycle check ran without this edge",
        );
      }
      for (importee_chunk_idx, side_effectful_service_target) in predicted {
        debug_assert!(
          !side_effectful_service_target
            || index_imports_from_other_chunks[chunk_idx].contains_key(&importee_chunk_idx)
            || chunk.imports_from_other_chunks.contains_key(&importee_chunk_idx),
          "predicted side-effectful service import {chunk_idx:?} -> {importee_chunk_idx:?} was \
           not emitted; the liveness gate diverged from emission and already-loaded reachability \
           may claim a side effect that never runs",
        );
      }
    }
  }

  fn static_import_edges_of(
    chunk_graph: &ChunkGraph,
    state: CrossChunkLinkState,
  ) -> IndexVec<ChunkIdx, FxHashSet<ChunkIdx>> {
    state
      .index_imports_from_other_chunks
      .into_iter_enumerated()
      .map(|(chunk_idx, importee_map)| {
        importee_map
          .into_keys()
          .chain(chunk_graph.chunk_table[chunk_idx].imports_from_other_chunks.keys().copied())
          .collect()
      })
      .collect()
  }

  pub(super) fn compute_cross_chunk_link_state(
    &self,
    chunk_graph: &ChunkGraph,
    used_symbol_refs_view: UsedSymbolRefsView<'_>,
    order_state: &super::order_wrap_state::OrderWrapState,
    final_esm_init_metadata: FinalEsmInitMetadataAvailability<'_>,
  ) -> CrossChunkLinkState {
    let mut index_chunk_depended_symbols: IndexChunkDependedSymbols =
      index_vec![FxIndexSet::<SymbolRef>::default(); chunk_graph.chunk_table.len()];
    let mut index_chunk_exported_symbols: IndexChunkExportedSymbols =
      index_vec![FxHashMap::<SymbolRef, Vec<CompactStr>>::default(); chunk_graph.chunk_table.len()];
    let mut index_chunk_direct_imports_from_external_modules: IndexChunkImportsFromExternalModules = index_vec![FxHashMap::<ModuleIdx, Vec<(ModuleIdx, NamedImport)>>::default(); chunk_graph.chunk_table.len()];
    // Used for cjs,umd,iife only
    let mut index_chunk_indirect_imports_from_external_modules: IndexChunkAllImportsFromExternalModules =
      index_vec![FxIndexSet::<ModuleIdx>::default(); chunk_graph.chunk_table.len()];

    let mut index_imports_from_other_chunks: IndexImportsFromOtherChunks = index_vec![FxHashMap::<ChunkIdx, Vec<CrossChunkImportItem>>::default(); chunk_graph.chunk_table.len()];
    let mut index_cross_chunk_imports: IndexCrossChunkImports =
      index_vec![FxHashSet::default(); chunk_graph.chunk_table.len()];
    let mut index_cross_chunk_dynamic_imports: IndexCrossChunkDynamicImports =
      index_vec![FxIndexSet::default(); chunk_graph.chunk_table.len()];
    let mut index_chunk_dynamic_imports_from_external_modules:
      IndexChunkDynamicImportsFromExternalModules =
      index_vec![FxIndexSet::default(); chunk_graph.chunk_table.len()];
    let rendered_modules =
      order_state.has_import_overlays().then(|| super::rendered_module_set(chunk_graph));
    let symbols = &self.link_output.symbol_db;
    let runtime = &self.link_output.runtime;
    let order_live_symbols = order_state.live_symbols(
      |symbol_ref| symbols.canonical_ref_resolving_namespace(symbol_ref),
      |helper| {
        let index = helper.bits().trailing_zeros() as usize;
        runtime.resolve_symbol(RUNTIME_HELPER_NAMES[index])
      },
      |importer_idx| {
        rendered_modules
          .as_ref()
          .is_some_and(|rendered_modules| rendered_modules.contains(&importer_idx))
      },
    );

    let (symbol_chunk_table, inlined_constant_chunks) = self.collect_depended_symbols(
      chunk_graph,
      &mut index_chunk_depended_symbols,
      &mut index_chunk_direct_imports_from_external_modules,
      &mut index_cross_chunk_dynamic_imports,
      &mut index_chunk_dynamic_imports_from_external_modules,
      used_symbol_refs_view,
      order_state,
      final_esm_init_metadata,
    );

    self.compute_chunk_imports(
      chunk_graph,
      &index_chunk_depended_symbols,
      &index_chunk_direct_imports_from_external_modules,
      &mut index_chunk_exported_symbols,
      &mut index_cross_chunk_imports,
      &mut index_imports_from_other_chunks,
      &mut index_chunk_indirect_imports_from_external_modules,
      used_symbol_refs_view,
      order_state,
      &order_live_symbols,
      &symbol_chunk_table,
    );

    CrossChunkLinkState {
      index_chunk_exported_symbols,
      index_chunk_direct_imports_from_external_modules,
      index_chunk_indirect_imports_from_external_modules,
      index_imports_from_other_chunks,
      index_cross_chunk_imports,
      index_cross_chunk_dynamic_imports,
      index_chunk_dynamic_imports_from_external_modules,
      order_live_symbols,
      symbol_chunk_table,
      inlined_constant_chunks,
    }
  }

  #[expect(clippy::too_many_arguments)]
  fn collect_external_import(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    importer_idx: ModuleIdx,
    rec_idx: ImportRecordIdx,
    import_record: &ResolvedImportRecord,
    external_module_idx: ModuleIdx,
    imports_from_external_modules: &mut FxHashMap<ModuleIdx, Vec<(ModuleIdx, NamedImport)>>,
    dynamic_imports_from_external_modules: &mut FxIndexSet<ModuleIdx>,
  ) {
    if matches!(import_record.kind, ImportKind::DynamicImport)
      && !import_record.meta.contains(ImportRecordMeta::DeadDynamicImport)
      && !import_record.meta.contains(ImportRecordMeta::DirectWasmSourceDynamicImport)
      && import_record.dynamic_import_expr_info.as_ref().is_none_or(|info| {
        self.link_output.metas[importer_idx].stmt_info_included.has_bit(info.stmt_info_idx)
      })
    {
      dynamic_imports_from_external_modules.insert(external_module_idx);
    }
    // Ensure the external module is imported in case it has side effects. An `export * from`
    // record is imported by its chunk when `external_star_needs_chunk_import` is true (unless a
    // deferred CJS closure loads it lazily). A source phase import never evaluates the external,
    // so its side effects do not count.
    if matches!(import_record.kind, ImportKind::Import)
      && chunk_graph.external_star_needs_chunk_import(
        chunk_idx,
        &self.link_output.metas[importer_idx],
        importer_idx,
        rec_idx,
        import_record.meta,
        external_module_idx,
        self.options.format,
      )
      && !self.is_lazy_external_import(importer_idx, import_record)
      && !import_record.is_source_phase()
    {
      imports_from_external_modules.entry(external_module_idx).or_default();
    }
  }

  /// Whether the importer loads the external itself, in its own code, so that the chunk does not
  /// load it at the top. Only in CommonJS output:
  /// - `import defer * as ns from 'ext'` (`deferred_cjs_import_decl`).
  /// - An import of an external in a module of a deferred closure. The module loads it at the
  ///   position of the import, in its init (`lazy_external_import_stmt`).
  fn is_lazy_external_import(
    &self,
    importer_idx: ModuleIdx,
    import_record: &ResolvedImportRecord,
  ) -> bool {
    matches!(self.options.format, OutputFormat::Cjs)
      && (import_record.is_defer_phase()
        || self.link_output.metas[importer_idx].wrapped_by_import_defer)
  }

  pub(super) fn is_live_dynamic_import(
    &self,
    importer: ModuleIdx,
    record: &ResolvedImportRecord,
    target: ModuleIdx,
  ) -> bool {
    record.kind == ImportKind::DynamicImport
      && self.link_output.metas[target].is_included
      && !record.meta.contains(ImportRecordMeta::DeadDynamicImport)
      && record.dynamic_import_expr_info.as_ref().is_none_or(|info| {
        self.link_output.metas[importer].stmt_info_included.has_bit(info.stmt_info_idx)
      })
  }

  pub(super) fn collect_dynamic_chunk_import(
    &self,
    chunk_graph: &ChunkGraph,
    importer_idx: ModuleIdx,
    import_record: &ResolvedImportRecord,
    importee_module_idx: ModuleIdx,
    cross_chunk_dynamic_imports: &mut FxIndexSet<ChunkIdx>,
  ) {
    if !self.is_live_dynamic_import(importer_idx, import_record, importee_module_idx) {
      return;
    }
    if let Some(host) = chunk_graph.module_to_chunk[importee_module_idx]
      && let Some(&facade) = chunk_graph.deferred_import_facades.get(&host)
      && chunk_graph.dynamic_import_reads_defer_bindings(
        importee_module_idx,
        &self.link_output.metas[importee_module_idx],
        import_record.is_defer_phase(),
      )
    {
      if chunk_graph.module_to_chunk[importer_idx] != Some(host) {
        cross_chunk_dynamic_imports.insert(facade);
      }
      return;
    }
    // The finalizer rewrites `import()` specifiers through `entry_module_to_entry_chunk`, which
    // diverges from the hosting chunk whenever the dynamic entry's facade chunk survives while
    // another chunk hosts its body (order-wrap facade splits, or kept facades when common-chunk
    // merging is off); record the chunk the emitted specifier actually names.
    let importee_chunk = chunk_graph
      .entry_module_to_entry_chunk
      .get(&importee_module_idx)
      .copied()
      .or(chunk_graph.module_to_chunk[importee_module_idx])
      .expect("importee chunk should exist");
    if chunk_graph.module_to_chunk[importer_idx]
      .is_some_and(|importer_chunk| importer_chunk == importee_chunk)
    {
      return;
    }
    cross_chunk_dynamic_imports.insert(importee_chunk);
  }

  /// - Derive each declared symbol's owning chunk, returned as the pass-local
  ///   [`SymbolChunkTable`]
  /// - Collect all referenced symbols and consider them potential imports
  #[expect(clippy::too_many_arguments, clippy::too_many_lines)]
  fn collect_depended_symbols(
    &self,
    chunk_graph: &ChunkGraph,
    index_chunk_depended_symbols: &mut IndexChunkDependedSymbols,
    index_chunk_imports_from_external_modules: &mut IndexChunkImportsFromExternalModules,
    index_cross_chunk_dynamic_imports: &mut IndexCrossChunkDynamicImports,
    index_chunk_dynamic_imports_from_external_modules: &mut IndexChunkDynamicImportsFromExternalModules,
    used_symbol_refs_view: UsedSymbolRefsView<'_>,
    order_state: &super::order_wrap_state::OrderWrapState,
    final_esm_init_metadata: FinalEsmInitMetadataAvailability<'_>,
  ) -> (SymbolChunkTable, FxHashSet<ChunkIdx>) {
    let symbols = &self.link_output.symbol_db;

    // A pure leaf can share a chunk with unrelated effects after placement (#12276).
    // Skip a marked read only when the chunk itself is still a standalone leaf.
    let standalone_constant_chunk = |owner: ModuleIdx| {
      let idx = chunk_graph.module_to_chunk[owner]?;
      let chunk = &chunk_graph.chunk_table[idx];
      (chunk.modules.as_slice() == [owner]
        && chunk.imports_from_other_chunks.is_empty()
        && chunk.depended_runtime_helper.is_empty()
        && !order_state.has_order_wrapper(owner)
        && self.link_output.metas[owner].load_dependencies.iter().all(|&dep| dep == owner))
      .then_some(idx)
    };

    // Identify any module whose symbols are declared by a synthetic statement in another chunk.
    // Other same-chunk references can skip the dependency set. Debug builds check the skipped
    // symbols against the actual declaration sites once all chunks have been processed.
    let mut cross_chunk_synthetic_owners = FxHashSet::default();
    for chunk_id in chunk_graph.chunk_table.indices() {
      for synthetic in order_state.synthetic_statements_for_chunk(chunk_id) {
        for declared in &synthetic.declared_symbols {
          let sym = declared.inner();
          if chunk_graph.module_to_chunk[sym.owner] != Some(chunk_id) {
            cross_chunk_synthetic_owners.insert(sym.owner);
          }
        }
      }
    }
    let has_cross_chunk_synthetics = !cross_chunk_synthetic_owners.is_empty();

    let can_skip_same_chunk = |chunk_id: ChunkIdx, sym: SymbolRef| -> bool {
      chunk_graph.module_to_chunk[sym.owner] == Some(chunk_id)
        && (!has_cross_chunk_synthetics || !cross_chunk_synthetic_owners.contains(&sym.owner))
    };
    #[cfg(debug_assertions)]
    let skipped_by_slice = std::sync::Mutex::new(Vec::new());

    // Parallel slices can skip the same target. Allocate one flag per chunk on the first
    // such read and consume the flags only after the parallel walk has joined.
    let inlined = OnceLock::<IndexVec<ChunkIdx, AtomicBool>>::new();
    let process_module_slice =
      |chunk_id: ChunkIdx,
       modules_slice: &[ModuleIdx],
       depended_symbols: &mut FxIndexSet<SymbolRef>,
       imports_from_external_modules: &mut FxHashMap<ModuleIdx, Vec<(ModuleIdx, NamedImport)>>,
       cross_chunk_dynamic_imports: &mut FxIndexSet<ChunkIdx>,
       dynamic_imports_from_external_modules: &mut FxIndexSet<ModuleIdx>,
       local_declared_sets: &mut Vec<(ModuleIdx, SmallSymbolBitSet)>,
       cross_owner_declared: &mut Vec<(SymbolRef, ChunkIdx)>| {
        #[cfg(debug_assertions)]
        let mut skipped = FxHashSet::default();
        for &module_id in modules_slice {
          let Module::Normal(module) = &self.link_output.module_table[module_id] else {
            continue;
          };
          module
            .import_records
            .iter_enumerated()
            .filter_map(|(rec_idx, rec)| {
              rec.resolved_module.map(|module_idx| (rec_idx, rec, module_idx))
            })
            .for_each(|(rec_idx, rec, module_idx)| {
              match &self.link_output.module_table[module_idx] {
                Module::Normal(_) => self.collect_dynamic_chunk_import(
                  chunk_graph,
                  module.idx,
                  rec,
                  module_idx,
                  cross_chunk_dynamic_imports,
                ),
                Module::External(_) => self.collect_external_import(
                  chunk_graph,
                  chunk_id,
                  module.idx,
                  rec_idx,
                  rec,
                  module_idx,
                  imports_from_external_modules,
                  dynamic_imports_from_external_modules,
                ),
              }
            });

          module
            .named_imports
            .iter()
            .filter_map(|(_, import)| {
              module.import_records[import.record_idx]
                .resolved_module
                .map(|module_idx| (import, module_idx))
            })
            .for_each(|(import, module_idx)| {
              if let Module::External(importee) = &self.link_output.module_table[module_idx]
                && !self
                  .is_lazy_external_import(module.idx, &module.import_records[import.record_idx])
              {
                imports_from_external_modules
                  .entry(importee.idx)
                  .or_default()
                  .push((module.idx, import.clone()));
              }
            });

          for external_idx in namespace_star_external_imports(
            self.options.format,
            &self.link_output.module_table.modules,
            &self.link_output.metas,
            module,
          ) {
            imports_from_external_modules.entry(external_idx).or_default();
          }

          let module_is_in_this_chunk = chunk_graph.module_to_chunk[module.idx] == Some(chunk_id);
          let mut local_declared = SmallSymbolBitSet::default();

          self.link_output.stmt_infos[module.idx].iter_enumerated().for_each(
            |(stmt_info_idx, stmt_info)| {
              let is_order_runtime_stmt =
                order_state.forces_runtime_stmt(&self.link_output.runtime, module.idx, stmt_info);
              if !self.link_output.metas[module.idx].stmt_info_included.has_bit(stmt_info_idx)
                && !is_order_runtime_stmt
              {
                return;
              }
              if stmt_info.import_records.iter().any(|rec_idx| {
                order_state.has_order_cjs_carrier(super::order_wrap_state::OrderCjsCarrierKey {
                  importer: module.idx,
                  record: *rec_idx,
                }) || (order_state.is_consumer_local_reexport_route(module.idx)
                  && module.import_records[*rec_idx].kind == ImportKind::Import)
              }) {
                return;
              }
              for declared in &stmt_info.declared_symbols {
                let sym = declared.inner();
                if module_is_in_this_chunk && sym.owner == module.idx {
                  local_declared.insert(sym.symbol.index());
                } else {
                  cross_owner_declared.push((sym, chunk_id));
                }
              }

              // A module served by its chunk's native namespace never renders
              // `var x_exports = __exportAll(...)`. Its exports are already registered as entry
              // export dependencies, so skip the namespace statement's references (notably
              // `__exportAll`) to avoid spurious runtime chunk imports.
              if stmt_info_idx == StmtInfos::NAMESPACE_STMT_IDX
                && self.link_output.metas[module.idx].native_chunk_namespace
              {
                return;
              }

              stmt_info.referenced_symbols.iter().for_each(|reference_ref| {
                let raw_sym = match reference_ref {
                  rolldown_common::SymbolOrMemberExprRef::Symbol(referenced) => Some(*referenced),
                  rolldown_common::SymbolOrMemberExprRef::MemberExpr(member_expr) => member_expr
                    .represent_symbol_ref(
                      &self.link_output.metas[module.idx].resolved_member_expr_refs,
                    ),
                };
                let Some(raw_sym) = raw_sym else { return };
                let sym = symbols.canonical_ref_resolving_namespace(raw_sym);
                if can_skip_same_chunk(chunk_id, sym) {
                  #[cfg(debug_assertions)]
                  skipped.insert((
                    sym,
                    canonical_ref_resolving_namespace_before_external_merge(
                      symbols,
                      &self.link_output.module_table.modules,
                      raw_sym,
                    ),
                  ));
                  return;
                }
                // Other reads and entry exports independently request their bindings (#12002).
                if let Some(reads) = &self.link_output.metas[module.idx].smart_inlined_reads
                  && match reference_ref {
                    SymbolOrMemberExprRef::Symbol(s) => {
                      reads.symbols.contains(&(stmt_info_idx, *s))
                    }
                    SymbolOrMemberExprRef::MemberExpr(m) => {
                      m.reference_id.is_some_and(|id| reads.members.contains(&id))
                    }
                  }
                  && let Some(target) = standalone_constant_chunk(sym.owner)
                {
                  let flags = inlined.get_or_init(|| {
                    chunk_graph.chunk_table.indices().map(|_| AtomicBool::new(false)).collect()
                  });
                  flags[target].store(true, Ordering::Relaxed);
                  return;
                }
                let init_sym = canonical_ref_resolving_namespace_before_external_merge(
                  symbols,
                  &self.link_output.module_table.modules,
                  raw_sym,
                );
                self.add_depended_symbol_with_wrapped_esm_init(
                  chunk_graph,
                  order_state,
                  depended_symbols,
                  sym,
                  init_sym,
                );
              });
            },
          );

          if !local_declared.0.is_empty() {
            local_declared_sets.push((module.idx, local_declared));
          }

          self.add_module_esm_init_depended_symbols(
            chunk_graph,
            used_symbol_refs_view,
            order_state,
            final_esm_init_metadata,
            depended_symbols,
            module.idx,
          );
        }
        #[cfg(debug_assertions)]
        skipped_by_slice.lock().unwrap().push((chunk_id, skipped));
      };

    let chunks_iter = multizip((
      chunk_graph.chunk_table.iter_enumerated(),
      index_chunk_depended_symbols.iter_mut(),
      index_chunk_imports_from_external_modules.iter_mut(),
      index_cross_chunk_dynamic_imports.iter_mut(),
      index_chunk_dynamic_imports_from_external_modules.iter_mut(),
    ));

    // Chunks arrive in no fixed order; `build_symbol_chunk_table` does not depend on it.
    let chunk_symbols: Vec<_> = chunks_iter
      .par_bridge()
      .map(
        |(
          (chunk_id, chunk),
          depended_symbols,
          imports_from_external_modules,
          cross_chunk_dynamic_imports,
          dynamic_imports_from_external_modules,
        )| {
          let mut local_declared_sets = Vec::new();
          let mut cross_owner_declared = Vec::new();

          if chunk.modules.len() >= 128 {
            let batches: Vec<_> = chunk
              .modules
              .par_chunks(128)
              .map(|slice| {
                let mut b_depended = FxIndexSet::default();
                let mut b_ext_imports: FxHashMap<ModuleIdx, Vec<(ModuleIdx, NamedImport)>> =
                  FxHashMap::default();
                let mut b_dyn_chunks = FxIndexSet::default();
                let mut b_dyn_ext = FxIndexSet::default();
                let mut b_local_declared = Vec::with_capacity(slice.len());
                let mut b_cross_declared = Vec::new();
                process_module_slice(
                  chunk_id,
                  slice,
                  &mut b_depended,
                  &mut b_ext_imports,
                  &mut b_dyn_chunks,
                  &mut b_dyn_ext,
                  &mut b_local_declared,
                  &mut b_cross_declared,
                );
                (
                  b_depended,
                  b_ext_imports,
                  b_dyn_chunks,
                  b_dyn_ext,
                  b_local_declared,
                  b_cross_declared,
                )
              })
              .collect();

            local_declared_sets.reserve(chunk.modules.len());
            for (
              b_depended,
              b_ext_imports,
              b_dyn_chunks,
              b_dyn_ext,
              b_local_declared,
              b_cross_declared,
            ) in batches
            {
              depended_symbols.extend(b_depended);
              for (ext_idx, items) in b_ext_imports {
                imports_from_external_modules.entry(ext_idx).or_default().extend(items);
              }
              cross_chunk_dynamic_imports.extend(b_dyn_chunks);
              dynamic_imports_from_external_modules.extend(b_dyn_ext);
              local_declared_sets.extend(b_local_declared);
              cross_owner_declared.extend(b_cross_declared);
            }
          } else {
            local_declared_sets.reserve(chunk.modules.len());
            process_module_slice(
              chunk_id,
              &chunk.modules,
              depended_symbols,
              imports_from_external_modules,
              cross_chunk_dynamic_imports,
              dynamic_imports_from_external_modules,
              &mut local_declared_sets,
              &mut cross_owner_declared,
            );
          }

          if let Some(entry_id) = &chunk.entry_module_idx() {
            let entry = &self.link_output.module_table[*entry_id].as_normal().unwrap();
            let entry_meta = &self.link_output.metas[entry.idx];

            if self.entry_can_export_bindings(entry.idx) {
              self.register_entry_export_depended_symbols(
                chunk_graph,
                order_state,
                depended_symbols,
                entry.idx,
                entry_meta,
              );
            }

            // An empty dynamic facade can re-export a namespace declared in its implementation
            // chunk. Absorbed entries instead declare their namespace in the host chunk.
            if chunk_graph.entry_facade_forwards_namespace(chunk_id, *entry_id) {
              depended_symbols.insert(entry.namespace_object_ref);
            }

            if matches!(entry_meta.wrap_kind(), WrapKind::Cjs) {
              depended_symbols
                .insert(entry_meta.wrapper_ref.expect("CJS entry should have a wrapper"));
            } else if let Some(targets) = order_state.consumer_local_namespace_targets(entry.idx) {
              for &target in targets {
                self.add_wrapped_esm_init_target_depended_symbol(
                  chunk_graph,
                  order_state,
                  depended_symbols,
                  target,
                );
              }
            } else if let Some(target) = order_state.esm_init_target(entry.idx, entry_meta) {
              depended_symbols.insert(target.wrapper_ref);
            }
            if let Some(final_esm_init_metadata) = final_esm_init_metadata.sealed() {
              self.add_transitive_esm_init_depended_symbols(
                chunk_graph,
                order_state,
                final_esm_init_metadata,
                depended_symbols,
                entry.idx,
              );
            }
          }

          self.add_absorbed_entry_init_deps(chunk_graph, order_state, depended_symbols, chunk_id);

          for synthetic in order_state.synthetic_statements_for_chunk(chunk_id) {
            for declared in &synthetic.declared_symbols {
              cross_owner_declared.push((declared.inner(), chunk_id));
            }
            for referenced in &synthetic.referenced_symbols {
              let sym = symbols.canonical_ref_resolving_namespace(*referenced);
              let init_sym = canonical_ref_resolving_namespace_before_external_merge(
                symbols,
                &self.link_output.module_table.modules,
                *referenced,
              );
              self.add_depended_symbol_with_wrapped_esm_init(
                chunk_graph,
                order_state,
                depended_symbols,
                sym,
                init_sym,
              );
            }
            for helper in synthetic.runtime_helpers {
              let index = helper.bits().trailing_zeros() as usize;
              depended_symbols
                .insert(self.link_output.runtime.resolve_symbol(RUNTIME_HELPER_NAMES[index]));
            }
          }

          // Depending runtime helpers
          for helper in chunk.depended_runtime_helper {
            let index = helper.bits().trailing_zeros() as usize;
            let name = RUNTIME_HELPER_NAMES[index];
            depended_symbols.insert(self.link_output.runtime.resolve_symbol(name));
          }

          (local_declared_sets, cross_owner_declared)
        },
      )
      .collect();
    let table = self.build_symbol_chunk_table(chunk_graph, chunk_symbols);
    #[cfg(debug_assertions)]
    for (chunk_id, skipped) in skipped_by_slice.into_inner().unwrap() {
      let mut dependencies = FxIndexSet::default();
      for (sym, init_sym) in skipped {
        debug_assert!(
          table.chunk_of(sym, symbols).is_none_or(|owner| owner == chunk_id),
          "skipped {sym:?} in {chunk_id:?} but its declaration is in another chunk",
        );
        self.add_depended_symbol_with_wrapped_esm_init(
          chunk_graph,
          order_state,
          &mut dependencies,
          sym,
          init_sym,
        );
      }
      // A wrapper or carrier in another chunk still needs an import. Another dependency may
      // already have registered it for this chunk.
      for dep in dependencies.difference(&index_chunk_depended_symbols[chunk_id]) {
        debug_assert!(
          table.chunk_of(*dep, symbols).is_none_or(|owner| owner == chunk_id),
          "same-chunk skip lost dependency {dep:?} in {chunk_id:?}",
        );
      }
    }
    let inlined_chunks = inlined
      .into_inner()
      .unwrap_or_default()
      .into_iter_enumerated()
      .filter_map(|(idx, flag)| flag.into_inner().then_some(idx))
      .collect();
    (table, inlined_chunks)
  }

  /// Record which chunk owns each declared symbol, so [`Self::compute_chunk_imports`] can resolve a
  /// depended symbol to the chunk it must be imported from.
  #[expect(clippy::type_complexity)]
  fn build_symbol_chunk_table(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_symbols: Vec<(Vec<(ModuleIdx, SmallSymbolBitSet)>, Vec<(SymbolRef, ChunkIdx)>)>,
  ) -> SymbolChunkTable {
    let mut declared_in_owner_chunk =
      index_vec![SmallSymbolBitSet::default(); self.link_output.module_table.modules.len()];
    let mut overrides = FxHashMap::default();
    for (local_sets, cross_list) in chunk_symbols {
      for (module_idx, set) in local_sets {
        declared_in_owner_chunk[module_idx] = set;
      }
      for (declared, chunk_idx) in cross_list {
        let previous = overrides.insert(declared, chunk_idx);
        debug_assert!(
          previous.is_none_or(|previous| previous == chunk_idx),
          "Symbol: {:?}, {:?} in {:?} should only belong to one chunk. Existed {previous:?}, new {chunk_idx:?}",
          declared.name(&self.link_output.symbol_db),
          declared,
          self.link_output.module_table[declared.owner].id().as_str(),
        );
      }
    }
    SymbolChunkTable {
      declared_in_owner_chunk,
      module_to_chunk: chunk_graph.module_to_chunk.clone(),
      overrides,
    }
  }

  /// The single point where derived symbol->chunk ownership enters the shared symbol database.
  fn commit_symbol_chunk_table(&mut self, table: &SymbolChunkTable) {
    self.link_output.symbol_db.inner_mut().par_iter_mut().enumerate().for_each(
      |(raw_idx, local_db)| {
        let module_idx = ModuleIdx::from_usize(raw_idx);
        let Some(local_db) = local_db.as_mut() else { return };
        let Some(chunk_idx) = table.module_to_chunk[module_idx] else { return };
        table.declared_in_owner_chunk[module_idx].for_each_set(|sym_idx| {
          local_db.classic_data[oxc::semantic::SymbolId::from_usize(sym_idx)].chunk_idx =
            Some(chunk_idx);
        });
      },
    );
    let symbols = &mut self.link_output.symbol_db;
    for (&symbol_ref, &chunk_idx) in &table.overrides {
      symbols.get_mut(symbol_ref).chunk_idx = Some(chunk_idx);
    }
  }

  /// IIFE and UMD read the externals of `export *` through wrapper parameters, so each one is a
  /// used import of its chunk.
  fn mark_namespace_star_externals_used(
    &mut self,
    chunk_graph: &ChunkGraph,
    index_chunk_direct_imports_from_external_modules: &mut IndexChunkImportsFromExternalModules,
  ) {
    if !matches!(self.options.format, OutputFormat::Iife | OutputFormat::Umd) {
      return;
    }
    let link_output = &mut *self.link_output;
    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      if !chunk_graph.chunk_is_live(chunk_idx) {
        continue;
      }
      for &external_idx in &chunk.entry_level_external_module_idx {
        index_chunk_direct_imports_from_external_modules[chunk_idx]
          .entry(external_idx)
          .or_default();
        let external =
          link_output.module_table[external_idx].as_external().expect("should be external module");
        link_output.used_external_symbols.insert(external.namespace_ref);
      }
      for &module_idx in &chunk.modules {
        if let Some(module) = link_output.module_table[module_idx].as_normal() {
          for external_idx in namespace_star_external_imports(
            self.options.format,
            &link_output.module_table.modules,
            &link_output.metas,
            module,
          ) {
            let external = link_output.module_table[external_idx]
              .as_external()
              .expect("should be external module");
            link_output.used_external_symbols.insert(external.namespace_ref);
          }
        }
      }
    }
  }

  pub(super) fn entry_can_export_bindings(&self, entry: ModuleIdx) -> bool {
    // With a dropped signature, a CommonJS entry runs its dependencies through its wrapper.
    !matches!(self.link_output.metas[entry].wrap_kind(), WrapKind::Cjs)
      || (self.entry_preserves_signature(entry)
        && !self.link_output.entries.get(&entry).is_some_and(|entry_points| {
          entry_points.iter().any(|ep| self.cjs_entry_returns_module_exports(ep.kind, entry))
        }))
  }

  pub(super) fn entry_exports_requiring_bindings(
    &self,
    entry: ModuleIdx,
  ) -> impl Iterator<Item = (&CompactStr, &ResolvedExport)> {
    let meta = &self.link_output.metas[entry];
    if !matches!(meta.wrap_kind(), WrapKind::Cjs) {
      return itertools::Either::Left(
        meta.resolved_exports.iter().filter(|(_, export)| !export.came_from_commonjs),
      );
    }
    let full_signature =
      self.options.preserve_modules || self.link_output.user_defined_entry_modules.contains(&entry);
    let kind =
      if full_signature { EntryPointKind::UserDefined } else { EntryPointKind::DynamicImport };
    let usage = &self.link_output.dynamic_import_exports_usage_map;
    let exports = meta.referenced_canonical_exports_symbols(entry, kind, usage, false);
    // Outside ESM, importing an external's binding here would `require` the external without the
    // interop the chunk's own imports decide, so those names stay unregistered.
    let symbols = &self.link_output.symbol_db;
    itertools::Either::Right(exports.filter(move |(name, export)| {
      let owner = symbols.canonical_ref_resolving_namespace(export.symbol_ref).owner;
      name.as_str() != "default"
        && (self.options.format.is_esm() || !self.link_output.module_table[owner].is_external())
    }))
  }

  /// Register what the entry's export signature makes the chunk depend on: the canonical
  /// symbol of every re-exported binding, plus — off-strict, for unwrapped entries — the `init_*`
  /// wrapper of every ESM-wrapped module backing one. The wrappers come from the same walk emission
  /// consumes (`collect_entry_reexported_wrapper_inits`), so everything the entry chunk may call
  /// is imported by construction; `None` for the names because registration runs before chunk
  /// names exist — it is what makes a wrapper reachable. The entry's own wrapper is not part of
  /// the walk; the caller registers it separately. `entry_export_needs_service` drops
  /// the owners that an entry without a preserved signature does not need to run.
  fn register_entry_export_depended_symbols(
    &self,
    chunk_graph: &ChunkGraph,
    order_state: &super::order_wrap_state::OrderWrapState,
    depended_symbols: &mut FxIndexSet<SymbolRef>,
    entry_idx: ModuleIdx,
    entry_meta: &crate::types::linking_metadata::LinkingMetadata,
  ) {
    let symbols = &self.link_output.symbol_db;
    let mut verdicts = FxHashMap::default();
    let sorted_export_refs = self
      .entry_exports_requiring_bindings(entry_idx)
      .sorted_unstable_by_key(|(name, _)| *name)
      .map(|(_, export)| export)
      .filter(|export| {
        self.entry_export_needs_service(
          entry_idx,
          canonical_ref_resolving_namespace_before_external_merge(
            symbols,
            &self.link_output.module_table.modules,
            export.symbol_ref,
          )
          .owner,
          &mut verdicts,
        )
      });
    if self.options.is_strict_execution_order_enabled() {
      for export_ref in sorted_export_refs {
        let sym = symbols.canonical_ref_resolving_namespace(export_ref.symbol_ref);
        let init_sym = canonical_ref_resolving_namespace_before_external_merge(
          symbols,
          &self.link_output.module_table.modules,
          export_ref.symbol_ref,
        );
        self.add_depended_symbol_with_wrapped_esm_init(
          chunk_graph,
          order_state,
          depended_symbols,
          sym,
          init_sym,
        );
      }
    } else {
      for export_ref in sorted_export_refs {
        depended_symbols.insert(symbols.canonical_ref_resolving_namespace(export_ref.symbol_ref));
      }
      for init in collect_entry_reexported_wrapper_inits(
        entry_idx,
        entry_meta,
        &self.link_output.metas,
        &self.link_output.module_table.modules,
        symbols,
        None,
      ) {
        if self.entry_export_needs_service(entry_idx, init.owner, &mut verdicts) {
          depended_symbols.insert(init.wrapper_ref);
        }
      }
    }
  }

  fn add_depended_symbol_with_wrapped_esm_init(
    &self,
    chunk_graph: &ChunkGraph,
    order_state: &super::order_wrap_state::OrderWrapState,
    depended_symbols: &mut FxIndexSet<SymbolRef>,
    symbol_ref: SymbolRef,
    init_ref: SymbolRef,
  ) {
    let meta = &self.link_output.metas[symbol_ref.owner];
    if order_state.is_consumer_local_reexport_route(symbol_ref.owner)
      && order_state
        .esm_init_target(symbol_ref.owner, meta)
        .is_some_and(|target| target.wrapper_ref == symbol_ref)
    {
      return;
    }
    let init_meta = &self.link_output.metas[init_ref.owner];
    if !self.options.is_strict_execution_order_enabled() {
      // Off-strict keeps main's exact shape: lowering never mutates the chunk graph, so the
      // liveness guards below can never fire.
      depended_symbols.insert(symbol_ref);
      if matches!(init_meta.wrap_kind(), WrapKind::Esm)
        && let Some(wrapper_ref) = init_meta.wrapper_ref
        && wrapper_ref != init_ref
      {
        depended_symbols.insert(wrapper_ref);
      }
      return;
    }

    // A carrier namespace is declared beside its CJS importee, even though the synthetic symbol
    // is owned by the forwarding barrel. Register that exact per-record carrier as an additional
    // init companion before the ordinary owner-based path below considers the barrel wrapper.
    if let Some(key) = order_state.order_cjs_carrier_key_for_namespace(symbol_ref) {
      self.add_wrapped_esm_init_target_depended_symbol(
        chunk_graph,
        order_state,
        depended_symbols,
        WrappedEsmInitTarget::CjsCarrier(key),
      );
    }

    if matches!(self.link_output.module_table[symbol_ref.owner], Module::Normal(_))
      && !chunk_graph.module_is_in_live_chunk(symbol_ref.owner)
    {
      return;
    }

    if let Some(target) = order_state.esm_init_target(symbol_ref.owner, meta)
      && target.wrapper_ref == symbol_ref
      && !order_state.init_target_included_in_live_chunk(
        &target,
        meta,
        symbol_ref.owner,
        chunk_graph,
      )
    {
      return;
    }

    depended_symbols.insert(symbol_ref);

    if let Some(target) = order_state.esm_init_target(init_ref.owner, init_meta)
      && target.wrapper_ref != init_ref
      && order_state.init_target_included_in_live_chunk(
        &target,
        init_meta,
        init_ref.owner,
        chunk_graph,
      )
    {
      depended_symbols.insert(target.wrapper_ref);
    }
  }

  /// All ESM `init_*` wrappers a module's chunk must reach: its excluded re-export forwards
  /// (`transitive_init_targets`), its *included* static-import forwards (a wrapped module evaluates
  /// every module it imports, even cross-chunk), and its order-import overlays.
  fn add_module_esm_init_depended_symbols(
    &self,
    chunk_graph: &ChunkGraph,
    used_symbol_refs_view: UsedSymbolRefsView<'_>,
    order_state: &super::order_wrap_state::OrderWrapState,
    final_esm_init_metadata: FinalEsmInitMetadataAvailability<'_>,
    depended_symbols: &mut FxIndexSet<SymbolRef>,
    module_idx: ModuleIdx,
  ) {
    if let Some(final_esm_init_metadata) = final_esm_init_metadata.sealed() {
      self.add_transitive_esm_init_depended_symbols(
        chunk_graph,
        order_state,
        final_esm_init_metadata,
        depended_symbols,
        module_idx,
      );
    }
    self.add_included_import_esm_init_depended_symbols(
      chunk_graph,
      used_symbol_refs_view,
      order_state,
      depended_symbols,
      module_idx,
    );
    self.add_order_import_overlay_depended_symbols(
      chunk_graph,
      order_state,
      depended_symbols,
      module_idx,
    );
  }

  fn add_transitive_esm_init_depended_symbols(
    &self,
    chunk_graph: &ChunkGraph,
    order_state: &super::order_wrap_state::OrderWrapState,
    final_esm_init_metadata: &Sealed<FinalEsmInitMetadata>,
    depended_symbols: &mut FxIndexSet<SymbolRef>,
    module_idx: ModuleIdx,
  ) {
    let Some(targets_by_stmt) = final_esm_init_metadata.transitive_init_targets(module_idx) else {
      return;
    };
    // Iterate the targets in a deterministic, cross-target-stable order. The map is an
    // `FxHashMap<StmtInfoIdx, _>`, and its iteration order follows FxHash bucket layout. FxHash is
    // unseeded but hashes differently on 32-bit vs 64-bit, so iteration visits buckets in a
    // different order on native (64-bit) than on wasm32/WASI. That order flows straight into
    // `depended_symbols` (an `FxIndexSet`), whose insertion order drives the chunk's imported-symbol
    // rename order (the `$1`/`$2` suffixes) in `deconflict_chunk_symbols` — so a hash-ordered walk
    // here makes native and WASI builds resolve rename collisions differently. Sorting by the owning
    // `StmtInfoIdx` pins one order for every target.
    for (_, targets) in
      targets_by_stmt.iter().sorted_unstable_by_key(|(stmt_info_idx, _)| **stmt_info_idx)
    {
      for &target in targets {
        self.add_wrapped_esm_init_target_depended_symbol(
          chunk_graph,
          order_state,
          depended_symbols,
          target,
        );
      }
    }
  }

  fn add_wrapped_esm_init_target_depended_symbol(
    &self,
    chunk_graph: &ChunkGraph,
    order_state: &super::order_wrap_state::OrderWrapState,
    depended_symbols: &mut FxIndexSet<SymbolRef>,
    target: WrappedEsmInitTarget,
  ) {
    match target {
      WrappedEsmInitTarget::Module(target_idx) => {
        let meta = &self.link_output.metas[target_idx];
        if let Some(target) = order_state.esm_init_target(target_idx, meta)
          && order_state.init_target_included_in_live_chunk(&target, meta, target_idx, chunk_graph)
        {
          depended_symbols.insert(target.wrapper_ref);
        }
      }
      WrappedEsmInitTarget::CjsCarrier(key) => {
        if order_state.order_cjs_carrier_included_in_live_chunk(key, chunk_graph)
          && let Some(carrier) = order_state.order_cjs_carrier(key)
        {
          depended_symbols.insert(carrier.wrapper_ref);
        }
      }
      WrappedEsmInitTarget::SharedDeferredEagerInit(target_idx) => {
        if let Some(eager_init) = &self.link_output.metas[target_idx].shared_deferred_eager_init
          && chunk_graph.module_is_in_live_chunk(target_idx)
        {
          depended_symbols.insert(eager_init.symbol);
        }
      }
    }
  }

  /// A collapsed dynamic-entry facade runs its initialization at each `import()` call site.
  /// Consumer-local barrels replace the entry's shared wrapper with the complete namespace target
  /// list, which can contain leaf wrappers and CJS carriers hosted by other chunks. Register those
  /// targets as dependencies of the absorbed entry's host chunk so both the same-chunk direct calls
  /// and the cross-chunk re-exports have real backing imports.
  fn add_absorbed_entry_init_deps(
    &self,
    chunk_graph: &ChunkGraph,
    order_state: &super::order_wrap_state::OrderWrapState,
    depended_symbols: &mut FxIndexSet<SymbolRef>,
    chunk_idx: ChunkIdx,
  ) {
    let Some(dynamic_entries) =
      chunk_graph.common_chunk_exported_facade_chunk_namespace.get(&chunk_idx)
    else {
      return;
    };
    for dynamic_entry in dynamic_entries {
      if !chunk_graph.entry_facade_forwards_namespace(chunk_idx, *dynamic_entry)
        && let Some(targets) = order_state.consumer_local_namespace_targets(*dynamic_entry)
      {
        for &target in targets {
          self.add_wrapped_esm_init_target_depended_symbol(
            chunk_graph,
            order_state,
            depended_symbols,
            target,
          );
        }
      }
    }
  }

  /// A wrapped module's `init_*` forwards to the `init_*` of every module it statically imports
  /// through an *included* import statement (ESM evaluates an imported module when the importer is
  /// evaluated). The finalizer only emits those `init_*()` calls when the target wrapper is
  /// reachable in the importer's chunk, so a cross-chunk target — e.g. a package barrel that
  /// plain-imports and re-exports a side-effect-free component whose value the app consumes directly
  /// from the component's own chunk — must be registered here or its `init_*` would never be
  /// imported, leaving it with zero call sites. This mirrors the finalizer's own target resolution
  /// (`collect_wrapped_esm_init_targets_for_import_record`) so registration and emission stay in
  /// lockstep; a same-chunk or genuinely-eager target is filtered out by
  /// `init_target_included_in_live_chunk`.
  fn add_included_import_esm_init_depended_symbols(
    &self,
    chunk_graph: &ChunkGraph,
    used_symbol_refs_view: UsedSymbolRefsView<'_>,
    order_state: &super::order_wrap_state::OrderWrapState,
    depended_symbols: &mut FxIndexSet<SymbolRef>,
    module_idx: ModuleIdx,
  ) {
    if !self.options.is_strict_execution_order_enabled() {
      return;
    }
    let meta = &self.link_output.metas[module_idx];
    let owns_esm_init = order_state.esm_init_target(module_idx, meta).is_some();
    let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
      return;
    };
    let Some(chunk_idx) = chunk_graph.module_to_chunk[module_idx] else {
      return;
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
      order_wrap_state: order_state,
      strict_execution_order: self.options.is_strict_execution_order_enabled(),
    };
    // Enumerate this importer's obligation records through the shared purpose-gated enumerator
    // (Register contract: included statements, nested records skipped — emission's own gate), then
    // resolve the targets exactly as the finalizer will, but pretend every wrapper is reachable:
    // we are registering precisely so it becomes reachable.
    for_each_init_obligation_record(
      ObligationPurpose::Register,
      module,
      meta,
      &self.link_output.stmt_infos,
      order_state,
      |rec_idx| {
        if !owns_esm_init
          && !module.import_records[rec_idx].resolved_module.is_some_and(|importee_idx| {
            order_state.is_consumer_local_reexport_route(importee_idx)
              || order_state.has_consumer_local_reexport_records(importee_idx)
          })
        {
          return;
        }
        let targets = collect_wrapped_esm_init_targets_for_import_record(
          &ctx,
          rec_idx,
          |symbol_ref| used_symbol_refs_view.contains(&symbol_ref),
          |_| true,
          |forwarding_module_idx| {
            chunk_graph.module_to_chunk[forwarding_module_idx] == Some(chunk_idx)
          },
        );
        for target in targets {
          self.add_wrapped_esm_init_target_depended_symbol(
            chunk_graph,
            order_state,
            depended_symbols,
            target,
          );
        }
      },
    );
  }

  fn add_order_import_overlay_depended_symbols(
    &self,
    chunk_graph: &ChunkGraph,
    order_state: &super::order_wrap_state::OrderWrapState,
    depended_symbols: &mut FxIndexSet<SymbolRef>,
    importer_idx: ModuleIdx,
  ) {
    for (_, overlay) in order_state.import_overlays_for_importer(importer_idx) {
      debug_assert!(
        !overlay.reexports_dynamic_exports
          || (overlay.runtime_helpers.contains(RuntimeHelper::ReExport)
            && overlay.requires_importer_namespace
            && overlay.requires_importee_namespace)
      );
      for referenced in &overlay.referenced_symbols {
        let sym = self.link_output.symbol_db.canonical_ref_resolving_namespace(*referenced);
        let init_sym = canonical_ref_resolving_namespace_before_external_merge(
          &self.link_output.symbol_db,
          &self.link_output.module_table.modules,
          *referenced,
        );
        self.add_depended_symbol_with_wrapped_esm_init(
          chunk_graph,
          order_state,
          depended_symbols,
          sym,
          init_sym,
        );
      }
      for helper in overlay.runtime_helpers {
        let index = helper.bits().trailing_zeros() as usize;
        depended_symbols
          .insert(self.link_output.runtime.resolve_symbol(RUNTIME_HELPER_NAMES[index]));
      }
    }
  }

  /// - Filter out depended symbols to come from other chunks
  /// - Mark exports of importee chunks
  #[expect(clippy::too_many_arguments, clippy::too_many_lines)]
  fn compute_chunk_imports(
    &self,
    chunk_graph: &ChunkGraph,
    index_chunk_depended_symbols: &IndexChunkDependedSymbols,
    index_chunk_direct_imports_from_external_modules: &IndexChunkImportsFromExternalModules,
    index_chunk_exported_symbols: &mut IndexChunkExportedSymbols,
    index_cross_chunk_imports: &mut IndexCrossChunkImports,
    index_imports_from_other_chunks: &mut IndexImportsFromOtherChunks,
    index_chunk_indirect_imports_from_external_modules: &mut IndexChunkAllImportsFromExternalModules,
    used_symbol_refs_view: UsedSymbolRefsView<'_>,
    order_state: &super::order_wrap_state::OrderWrapState,
    order_live_symbols: &FxHashSet<SymbolRef>,
    symbol_chunk_table: &SymbolChunkTable,
  ) {
    // The loop below reads these once per module, and only with more than one chunk. They depend
    // only on the link output.
    let constant_owners: IndexVec<ModuleIdx, FxIndexSet<ModuleIdx>> =
      if chunk_graph.chunk_table.len() > 1 {
        chunk_graph
          .module_to_chunk
          .par_iter_enumerated()
          .map(|(module_idx, chunk)| {
            if chunk.is_some() {
              self.read_constant_owners(module_idx)
            } else {
              FxIndexSet::default()
            }
          })
          .collect::<Vec<_>>()
          .into()
      } else {
        IndexVec::new()
      };
    // For each module that has been absorbed as a facade namespace, we need to know
    // which other modules dynamically import it so we can tell whether the absorbed
    // namespace must be published cross-chunk. `EntryPoint::related_stmt_infos` only
    // covers `DynamicImport`-kind entries; emitted entries that are also dynamically
    // imported (e.g. via `this.emitFile` + `import()` in the same build) wouldn't be
    // found that way. Walking import_records directly catches both.
    // `import()` and `import.defer()` of an `import.defer()` target, and `import()` of a module
    // whose chunk does not evaluate it at load (`ChunkGraph::lazy_dynamic_defer_host`), read
    // `init_x`, `x_exports` and `x_deferred` from the chunk that holds the module, when the
    // importer is in another chunk. Key: that chunk.
    let dynamic_defer_target_exports: FxHashMap<ChunkIdx, Vec<ModuleIdx>> = {
      let mut map: FxHashMap<ChunkIdx, Vec<ModuleIdx>> = FxHashMap::default();
      if self.options.experimental.is_import_defer_enabled() {
        for (importer_idx, module) in self.link_output.module_table.iter_enumerated() {
          let Some(module) = module.as_normal() else { continue };
          let Some(importer_chunk) = chunk_graph.module_to_chunk[importer_idx] else { continue };
          for rec in &module.import_records {
            if rec.kind != ImportKind::DynamicImport {
              continue;
            }
            let Some(target) = rec.resolved_module else { continue };
            let meta = &self.link_output.metas[target];
            if !meta.dynamic_defer_target
              && chunk_graph.lazy_dynamic_defer_host(target, meta).is_none()
            {
              continue;
            }
            let Some(host) = chunk_graph.module_to_chunk[target] else { continue };
            if host != importer_chunk {
              let targets = map.entry(host).or_default();
              if !targets.contains(&target) {
                targets.push(target);
              }
            }
          }
        }
      }
      map
    };

    let dynamic_importers_by_target: FxHashMap<ModuleIdx, FxHashSet<ModuleIdx>> = {
      let mut map: FxHashMap<ModuleIdx, FxHashSet<ModuleIdx>> = FxHashMap::default();
      let absorbed_targets: FxHashSet<ModuleIdx> = chunk_graph
        .common_chunk_exported_facade_chunk_namespace
        .values()
        .flatten()
        .copied()
        .collect();
      if !absorbed_targets.is_empty() {
        for (importer_idx, module) in self.link_output.module_table.iter_enumerated() {
          let Some(module) = module.as_normal() else { continue };
          for rec in &module.import_records {
            if rec.kind == ImportKind::DynamicImport
              && let Some(resolved) = rec.resolved_module
              && absorbed_targets.contains(&resolved)
              && self.is_live_dynamic_import(importer_idx, rec, resolved)
            {
              map.entry(resolved).or_default().insert(importer_idx);
            }
          }
        }
      }
      map
    };

    chunk_graph
      .chunk_table
      .iter_enumerated()
      // Skip chunks that are purely removed (merged into other chunks without preserving exports).
      // Chunks with PreserveExports flag (e.g., emitted chunks merged into common chunks) are kept
      // because their exports still need to be computed.
      .filter(|(chunk_id, _)| {
        !chunk_graph
          .post_chunk_optimization_operations
          .get(chunk_id)
          .map(|flag| *flag == PostChunkOptimizationOperation::Removed)
          .unwrap_or(false)
      })
      .for_each(|(chunk_id, chunk)| {
        if let ChunkKind::EntryPoint { module: module_idx, meta, .. } = chunk.kind {
          let is_dynamic_imported = meta.contains(ChunkMeta::DynamicImported);
          let is_user_defined =
            meta.intersects(ChunkMeta::UserDefinedEntry | ChunkMeta::EmittedChunk);

          let normalized_entry_signatures = normalize_preserve_entry_signature(
            &self.link_output.overrode_preserve_entry_signature_map,
            self.options,
            module_idx,
          );
          // Under `preserveModules`, every module is emitted as its own file that must mirror its
          // full declared export interface, so always emit the entry signature — the
          // `is_user_defined` / `is_dynamic_imported` / `preserveEntrySignatures` narrowing does not
          // apply (see the "preserve_entry_signatures has no effect" contract in
          // `code_splitting.rs`). The synthetic runtime module is the one exception: it is an
          // internal implementation detail, not a user file imported by path, so its helpers stay
          // demand-driven (exported only when another chunk imports them), exactly as before.
          let is_preserved_user_module =
            self.options.preserve_modules && module_idx != self.link_output.runtime.id();
          let needs_export_entry_signatures = if self.options.preserve_modules {
            is_preserved_user_module || is_dynamic_imported
          } else {
            is_dynamic_imported
              || !matches!(normalized_entry_signatures, PreserveEntrySignatures::False)
          };
          if needs_export_entry_signatures {
            // If the entry point is external, we don't need to compute exports.
            let meta = &self.link_output.metas[module_idx];
            // `preserveModules` emits the complete interface (`UserDefined` kind bypasses the
            // dynamic-import partial-export trimming); otherwise honor the entry's actual kind.
            let entry_point_kind = if is_preserved_user_module || is_user_defined {
              EntryPointKind::UserDefined
            } else {
              EntryPointKind::DynamicImport
            };
            for (name, symbol) in meta
              .referenced_canonical_exports_symbols(
                module_idx,
                entry_point_kind,
                &self.link_output.dynamic_import_exports_usage_map,
                false,
              )
              .map(|(name, export)| (name, export.symbol_ref))
            {
              // `preserveModules` emits a module's complete declared interface (#9934). A JSON
              // key that the finalizer folds into the default-export object has no `var`, so
              // `export { key }` would throw `SyntaxError: Export 'x' is not defined in module`
              // (#10020). An unused export of a dynamic entry can also have no binding.
              let canonical_ref = self.link_output.symbol_db.canonical_ref_for(symbol);
              if self.is_inlined_json_key(canonical_ref)
                || !self.cross_chunk_symbol_is_live(
                  used_symbol_refs_view,
                  order_live_symbols,
                  symbol,
                )
              {
                continue;
              }
              index_chunk_exported_symbols[chunk_id]
                .entry(canonical_ref)
                .or_default()
                .push(name.clone());
            }
            if let Some(default_ref) = meta.preserved_cjs_default_ref {
              index_chunk_exported_symbols[chunk_id]
                .entry(default_ref)
                .or_default()
                .push(CompactStr::new_const("default"));
            }
          }
        }

        // Publish the namespace or wrapper needed by a rewritten `import()`. The export
        // can come from a host that absorbed the dynamic entry or from a retained facade
        // forwarding the implementation chunk's namespace object.
        //
        // We only publish the export when at least one dynamic importer lives in
        // a different chunk. Same-chunk dynamic imports take the
        // `Promise.resolve().then(() => (init_xxx(), namespace))` path in
        // `rewrite_dynamic_import_for_merged_entry` and never read from the
        // surrounding chunk's exports, so the export would otherwise be dead.
        if let Some(set) = chunk_graph.common_chunk_exported_facade_chunk_namespace.get(&chunk_id) {
          for dynamic_entry_module in set {
            let has_external_dynamic_importer =
              dynamic_importers_by_target.get(dynamic_entry_module).is_some_and(|importers| {
                importers.iter().any(|importer_idx| {
                  chunk_graph.module_to_chunk[*importer_idx]
                    .is_some_and(|importer_chunk_idx| importer_chunk_idx != chunk_id)
                })
              });
            if !has_external_dynamic_importer {
              continue;
            }
            let meta = &self.link_output.metas[*dynamic_entry_module];
            let forwards_namespace =
              chunk_graph.entry_facade_forwards_namespace(chunk_id, *dynamic_entry_module);
            if matches!(meta.wrap_kind(), WrapKind::Cjs) {
              // For CJS modules, export only wrapper_ref (require_xxx)
              // Generated code: `import('./chunk.js').then((n) => __toESM(n.require_xxx()))`
              if let Some(wrapper_ref) = meta.wrapper_ref {
                index_chunk_exported_symbols[chunk_id].entry(wrapper_ref).or_default();
              }
            } else if let Some(targets) = order_state
              .consumer_local_namespace_targets(*dynamic_entry_module)
              .filter(|_| !forwards_namespace)
            {
              // A consumer-local namespace is activated by its complete leaf/carrier target list,
              // never by the intentionally empty shared barrel wrapper.
              for &target in targets {
                let wrapper_ref = match target {
                  WrappedEsmInitTarget::Module(module_idx) => {
                    order_state
                      .esm_init_target(module_idx, &self.link_output.metas[module_idx])
                      .expect("dynamic-entry module target should have a wrapper")
                      .wrapper_ref
                  }
                  WrappedEsmInitTarget::CjsCarrier(key) => {
                    order_state
                      .order_cjs_carrier(key)
                      .expect("dynamic-entry CJS carrier should have a wrapper")
                      .wrapper_ref
                  }
                  WrappedEsmInitTarget::SharedDeferredEagerInit(module_idx) => {
                    self.link_output.metas[module_idx]
                      .shared_deferred_eager_init
                      .as_ref()
                      .expect("shared deferred eager init target should have metadata")
                      .symbol
                  }
                };
                index_chunk_exported_symbols[chunk_id].entry(wrapper_ref).or_default();
              }
              let ns_ref = self.link_output.module_table[*dynamic_entry_module]
                .namespace_object_ref()
                .expect("dynamic entry should be normal module");
              index_chunk_exported_symbols[chunk_id].entry(ns_ref).or_default();
            } else if let Some(target) = order_state
              .esm_init_target(*dynamic_entry_module, meta)
              .filter(|_| !forwards_namespace)
            {
              // For ESM modules, export both wrapper_ref (init_xxx) and namespace
              // Generated code: `import('./chunk.js').then((n) => (n.init_xxx(), n.namespace))`
              index_chunk_exported_symbols[chunk_id].entry(target.wrapper_ref).or_default();
              let ns_ref = self.link_output.module_table[*dynamic_entry_module]
                .namespace_object_ref()
                .expect("dynamic entry should be normal module");
              index_chunk_exported_symbols[chunk_id].entry(ns_ref).or_default();
            } else {
              // For non-wrapped modules, export only namespace
              // Generated code: `import('./chunk.js').then((n) => n.namespace)`
              let ns_ref = self.link_output.module_table[*dynamic_entry_module]
                .namespace_object_ref()
                .expect("dynamic entry should be normal module");
              index_chunk_exported_symbols[chunk_id].entry(ns_ref).or_default();
            }
          }
        }

        if let Some(targets) = dynamic_defer_target_exports.get(&chunk_id) {
          for &target in targets {
            let meta = &self.link_output.metas[target];
            // Only an `import.defer()` target keeps its deferred namespace object as an entry
            // export (`init_entry_point_stmt_info`).
            let deferred_ref = meta.deferred_namespace_ref.filter(|_| meta.dynamic_defer_target);
            // The interop wrapper, or the execution-order wrapper of a JSON module
            // (`strictExecutionOrder`).
            let wrapper_ref = order_state.esm_init_target(target, meta).map(|t| t.wrapper_ref);
            for symbol_ref in [
              wrapper_ref,
              self.link_output.module_table[target].namespace_object_ref(),
              deferred_ref,
            ]
            .into_iter()
            .flatten()
            {
              index_chunk_exported_symbols[chunk_id].entry(symbol_ref).or_default();
            }
          }
        }

        let chunk_meta_imports = &index_chunk_depended_symbols[chunk_id];
        for import_ref in chunk_meta_imports.iter().copied() {
          // Depended symbols are over-collected; drop refs that are not live. A normal
          // module's namespace ref answers to the namespace decision; everything else to
          // the inclusion fixpoint (whose dead refs here are constants that got inlined —
          // constants kept as bindings, e.g. entry exports, stay live — and over-collected
          // refs).
          if !self.cross_chunk_symbol_is_live(used_symbol_refs_view, order_live_symbols, import_ref)
          {
            continue;
          }
          // If the symbol from external module and the format is commonjs, we might need to insert runtime
          // symbol ref `__toESM` if it's being used (for namespace or default imports)
          // related to https://github.com/rolldown/rolldown/blob/c100a53c6cfc67b4f92e230da072eef8494862ef/crates/rolldown/src/ecmascript/format/cjs.rs?plain=1#L120-L124
          let import_ref = if self.link_output.module_table[import_ref.owner].is_external() {
            index_chunk_indirect_imports_from_external_modules[chunk_id].insert(import_ref.owner);
            if matches!(self.options.format, OutputFormat::Esm) {
              continue;
            }

            if !index_chunk_direct_imports_from_external_modules[chunk_id]
              .get(&import_ref.owner)
              .is_some_and(|imports| external_import_needs_interop(imports))
            {
              continue;
            }

            // Note: `__toESM` might have been referenced during `collect_depended_symbols` for
            // namespace or default imports from external modules. Named-only imports render as
            // direct `require()` bindings and must not inherit another chunk's `__toESM`.
            let to_esm_ref = self.link_output.runtime.resolve_symbol("__toESM");
            if symbol_chunk_table.chunk_of(to_esm_ref, &self.link_output.symbol_db).is_some() {
              // __toESM is in a chunk, so it's being used
              to_esm_ref
            } else {
              // __toESM is not being used, so skip this import
              // This happens when the interop helper was optimized away.
              continue;
            }
          } else {
            import_ref
          };
          let importee_chunk_idx = symbol_chunk_table
            .chunk_of(import_ref, &self.link_output.symbol_db)
            .unwrap_or_else(|| {
              let symbol_owner = &self.link_output.module_table[import_ref.owner];
              let symbol_name = import_ref.name(&self.link_output.symbol_db);
              panic!(
                "Symbol `{}` in `{}` should belong to a chunk",
                symbol_name,
                symbol_owner.id().as_str()
              )
            });
          // Check if the import is from another chunk
          if chunk_id != importee_chunk_idx {
            let import_chunk_namespace = self.link_output.metas[import_ref.owner]
              .is_native_namespace(&self.link_output.module_table[import_ref.owner], import_ref);
            index_cross_chunk_imports[chunk_id].insert(importee_chunk_idx);
            let imports_from_other_chunks = &mut index_imports_from_other_chunks[chunk_id];
            imports_from_other_chunks
              .entry(importee_chunk_idx)
              .or_default()
              .push(CrossChunkImportItem { import_ref, import_chunk_namespace });
            if !import_chunk_namespace {
              index_chunk_exported_symbols[importee_chunk_idx].entry(import_ref).or_default();
            }
          }
        }

        if let ChunkKind::EntryPoint { module: entry_module_idx, .. } = &chunk.kind {
          // If the entry module is in a different chunk (facade entry), ensure that chunk
          // is imported. Without this, the facade would be empty and the entry module's
          // code would never execute.
          if let Some(entry_chunk_idx) = chunk_graph.module_to_chunk[*entry_module_idx] {
            if entry_chunk_idx != chunk_id {
              index_cross_chunk_imports[chunk_id].insert(entry_chunk_idx);
              let imports_from_other_chunks = &mut index_imports_from_other_chunks[chunk_id];
              imports_from_other_chunks.entry(entry_chunk_idx).or_default();
            }
          }

          if self.options.preserve_modules {
            let entry_module =
              chunk.entry_module(&self.link_output.module_table).expect("Should have entry module");
            entry_module
              .import_records
              .iter()
              .filter(|rec| rec.kind != ImportKind::DynamicImport)
              .filter_map(|r| r.resolved_module)
              .for_each(|module_idx| {
                if !self.link_output.module_table[module_idx].side_effects().has_side_effects() {
                  return;
                }
                let Some(importee_chunk_idx) = chunk_graph.module_to_chunk[module_idx] else {
                  return;
                };
                index_cross_chunk_imports[chunk_id].insert(importee_chunk_idx);
                let imports_from_other_chunks = &mut index_imports_from_other_chunks[chunk_id];
                imports_from_other_chunks.entry(importee_chunk_idx).or_default();
              });
          }
        }

        // Add bare imports for side-effectful dependencies in other chunks. Under strict execution
        // order, only wrapped ESM importees are initialized by `init_*()` calls; unwrapped importees
        // still need the normal bare chunk import.
        let mut add_side_effect_imports_for_module = |module_idx: ModuleIdx| {
          let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
            return;
          };

          // From import records.
          // This adds side-effectful imports as bare imports if necessary.
          for rec in &module.import_records {
            if rec.kind != ImportKind::Import {
              continue;
            }
            let Some(importee_module_idx) = rec.resolved_module else {
              continue;
            };
            if self.options.is_strict_execution_order_enabled()
              && order_state
                .esm_init_target(importee_module_idx, &self.link_output.metas[importee_module_idx])
                .is_some()
            {
              continue;
            }
            if !self.link_output.module_table[importee_module_idx].side_effects().has_side_effects()
            {
              continue;
            }
            let Some(importee_chunk_idx) = chunk_graph.module_to_chunk[importee_module_idx] else {
              continue;
            };
            if importee_chunk_idx == chunk_id {
              continue;
            }
            index_cross_chunk_imports[chunk_id].insert(importee_chunk_idx);
            let imports_from_other_chunks = &mut index_imports_from_other_chunks[chunk_id];
            imports_from_other_chunks.entry(importee_chunk_idx).or_default();
          }

          // Constant inlining drops the import of a constant, whether it is imported directly,
          // through a barrel, or read as a namespace member; the module that declares it still has
          // to be loaded when it or a dependency has side effects.
          let mut predicted_targets = None;
          for &owner in &constant_owners[module_idx] {
            // A module behind an order wrapper runs when its init is called, so a bare import of
            // its chunk would only load that chunk earlier.
            if self.options.is_strict_execution_order_enabled()
              && order_state.esm_init_target(owner, &self.link_output.metas[owner]).is_some()
            {
              continue;
            }
            if !self.keeps_constant_owner(owner) {
              continue;
            }
            let Some(owner_chunk_idx) = chunk_graph.module_to_chunk[owner] else {
              continue;
            };
            if owner_chunk_idx == chunk_id {
              continue;
            }
            // The already-loaded cycle check sees only predicted edges.
            if !predicted_targets
              .get_or_insert_with(|| {
                self
                  .predicted_static_import_targets(module_idx)
                  .into_iter()
                  .collect::<FxHashSet<_>>()
              })
              .contains(&owner)
            {
              continue;
            }
            index_cross_chunk_imports[chunk_id].insert(owner_chunk_idx);
            index_imports_from_other_chunks[chunk_id].entry(owner_chunk_idx).or_default();
          }

          // Runtime module may have side effects (e.g. dev/HMR mode) without an import record.
          if self.link_output.metas[module_idx].has_side_effectful_runtime_dep {
            let runtime_idx = self.link_output.runtime.id();
            if let Some(runtime_chunk_idx) = chunk_graph.module_to_chunk[runtime_idx] {
              if runtime_chunk_idx != chunk_id {
                index_cross_chunk_imports[chunk_id].insert(runtime_chunk_idx);
                let imports_from_other_chunks = &mut index_imports_from_other_chunks[chunk_id];
                imports_from_other_chunks.entry(runtime_chunk_idx).or_default();
              }
            }
          }
        };

        if chunk_graph.chunk_table.len() > 1 {
          for &module_idx in &chunk.modules {
            add_side_effect_imports_for_module(module_idx);
          }

          // An order-wrap entry facade hosts no modules, but its prologue init call must still
          // run after the entry's side-effectful dependencies. Strict-gated to keep the flag-off
          // facade output identical to main.
          if self.options.is_strict_execution_order_enabled()
            && let ChunkKind::EntryPoint { module: entry_module_idx, .. } = &chunk.kind
            && !chunk.modules.contains(entry_module_idx)
          {
            add_side_effect_imports_for_module(*entry_module_idx);
          }
        }
      });
  }

  /// Names the exports of every chunk. Public names come first, because users rely on them. Then
  /// each symbol that only other chunks import gets a name that is still free.
  fn deconflict_exported_names(
    &self,
    chunk_graph: &mut ChunkGraph,
    mut index_chunk_exported_symbols: IndexChunkExportedSymbols,
    used_symbol_refs: &UsedSymbolRefs,
    order_live_symbols: &FxHashSet<SymbolRef>,
  ) {
    let module_table = &self.link_output.module_table;
    let symbol_db = &self.link_output.symbol_db;
    let minify_internal_exports =
      !self.options.preserve_modules && self.options.minify_internal_exports;

    for exports in &mut index_chunk_exported_symbols {
      exports.retain(|symbol_ref, names| {
        !names.is_empty()
          || self.cross_chunk_symbol_is_live(
            used_symbol_refs.view(),
            order_live_symbols,
            *symbol_ref,
          )
      });
    }
    for (module_idx, host) in chunk_graph
      .merged_emitted_entries()
      .sorted_unstable_by_key(|(module_idx, _)| module_table[*module_idx].exec_order())
    {
      let exports = &mut index_chunk_exported_symbols[host];
      for (name, export) in self.link_output.metas[module_idx].canonical_exports(false) {
        // The host can only export a value that it has.
        if !exports.contains_key(&symbol_db.canonical_ref_resolving_namespace(export.symbol_ref)) {
          continue;
        }
        let names = exports.entry(symbol_db.canonical_ref_for(export.symbol_ref)).or_default();
        if !names.contains(name) {
          names.push(name.clone());
        }
      }
    }

    for (chunk_idx, mut exports) in index_chunk_exported_symbols.into_iter_enumerated() {
      let mut resolver = ConflictResolver::with_capacity(exports.len());
      resolver.reserve(CompactStr::new_const(THENABLE_HAZARD_EXPORT_NAME));
      for name in exports.values().flatten() {
        resolver.reserve(name.clone());
      }

      let internal_exports =
        exports.iter_mut().filter(|(_, names)| names.is_empty()).collect::<Vec<_>>();
      if minify_internal_exports && self.options.experimental.uses_stable_export_names() {
        self.assign_stable_export_names(internal_exports, &mut resolver);
      } else {
        // Reference: https://github.com/rollup/rollup/blob/f76339428586620ff3e4c32fce48f923e7be7b05/src/utils/exportNames.ts#L5
        let mut minified_index = 0;
        for (symbol_ref, names) in
          internal_exports.into_iter().sorted_unstable_by_key(|(symbol_ref, _)| {
            // Canonical naming order — see `deconflict_order_key`.
            deconflict_order_key(**symbol_ref, module_table, symbol_db)
          })
        {
          names.push(if minify_internal_exports {
            loop {
              minified_index += 1;
              let name = generate_minified_names(minified_index);
              if !resolver.contains(&name) {
                break name;
              }
            }
          } else {
            resolver.resolve(CompactStr::new(symbol_ref.name(symbol_db)), |_, _| true)
          });
        }
      }

      chunk_graph.chunk_table[chunk_idx].exports_to_other_chunks = exports;
    }
  }

  /// Names every export after a hash of the export itself, so that a change to one export of a chunk
  /// does not rename the others. See internal-docs/chunk-hash/implementation.md ("Stable Export Names").
  fn assign_stable_export_names(
    &self,
    internal_exports: Vec<(&SymbolRef, &mut Vec<CompactStr>)>,
    resolver: &mut ConflictResolver,
  ) {
    let module_table = &self.link_output.module_table;
    let symbol_db = &self.link_output.symbol_db;

    let mut public_names: FxHashMap<SymbolRef, &str> = FxHashMap::default();
    for owner in internal_exports.iter().map(|(symbol_ref, _)| symbol_ref.owner).unique() {
      let Some(module) = module_table[owner].as_normal() else { continue };
      for (name, export) in &module.named_exports {
        let symbol_ref = symbol_db.canonical_ref_for(export.referenced);
        if symbol_ref.owner == owner {
          let public_name = public_names.entry(symbol_ref).or_insert(name);
          *public_name = (*public_name).min(name);
        }
      }
    }

    let sorted_exports = internal_exports
      .into_iter()
      .map(|(symbol_ref, names)| {
        let module_id = module_table[symbol_ref.owner].stable_id();
        // Wrappers and namespace objects are not exports of their module.
        let name =
          public_names.get(symbol_ref).copied().unwrap_or_else(|| symbol_ref.name(symbol_db));
        (module_id.without_install_path(), name, module_id.as_str(), symbol_ref.symbol, names)
      })
      .sorted_unstable_by_key(|&(path, name, module_id, symbol, _)| {
        (path, name, module_id, symbol)
      });
    for (path, name, _, _, names) in sorted_exports {
      let export_name = stable_export_name(path, name, |candidate| !resolver.contains(candidate));
      resolver.reserve(export_name.clone());
      names.push(export_name);
    }
  }

  pub(super) fn cross_chunk_symbol_is_live(
    &self,
    used_symbol_refs: UsedSymbolRefsView<'_>,
    order_live_symbols: &FxHashSet<SymbolRef>,
    symbol_ref: SymbolRef,
  ) -> bool {
    if let Some(module) = self.link_output.module_table[symbol_ref.owner].as_normal()
      && module.namespace_object_ref == symbol_ref
    {
      self.link_output.metas[symbol_ref.owner].namespace_included
    } else {
      // An inlined JSON key stays in the inclusion fixpoint, but it has no binding to import.
      // A dynamic-entry facade depends on every export of its entry (#11392).
      (used_symbol_refs.contains(&symbol_ref) || order_live_symbols.contains(&symbol_ref))
        && !self.is_inlined_json_key(symbol_ref)
    }
  }

  /// Decide which preserved modules can expose their own chunk's native module namespace
  /// (`import * as ns from './module.js'` or `require('./module.cjs')`) instead of synthesizing
  /// and exporting a `var module_exports = __exportAll(...)` object.
  ///
  /// Native namespace imports are sound only when the preserved chunk's emitted exports match
  /// the module's exact static namespace interface:
  /// - **Completeness**: every canonical export of the module is live and emitted on the chunk
  ///   (no exports lost to constant inlining, JSON key inlining, or dynamic star re-exports).
  /// - **Exactness**: the chunk emits no extra internal bindings (such as wrapper `init_*`,
  ///   deferred namespace refs, or cross-chunk `import_cjs` helpers) and the module does not
  ///   reference its own namespace object locally (which would require a local binding and risk
  ///   breaking namespace object identity).
  #[expect(clippy::too_many_lines)]
  pub(super) fn finalize_native_chunk_namespaces(
    &mut self,
    chunk_graph: &ChunkGraph,
    used_symbol_refs: UsedSymbolRefsView<'_>,
    order_state: &super::order_wrap_state::OrderWrapState,
    cyclic_modules: &FxHashSet<ModuleIdx>,
  ) {
    for meta in &mut self.link_output.metas {
      meta.native_chunk_namespace = false;
    }
    if !self.options.preserve_modules
      || !matches!(self.options.format, OutputFormat::Esm | OutputFormat::Cjs)
      || (matches!(self.options.format, OutputFormat::Cjs)
        && matches!(self.options.preserve_entry_signatures, PreserveEntrySignatures::False))
      || self.options.is_dev_mode_enabled()
    {
      return;
    }

    let runtime_idx = self.link_output.runtime.id();
    let symbols = &self.link_output.symbol_db;
    let rendered_modules =
      order_state.has_import_overlays().then(|| super::rendered_module_set(chunk_graph));
    let order_live_symbols = order_state.live_symbols(
      |symbol_ref| symbols.canonical_ref_resolving_namespace(symbol_ref),
      |helper| {
        let index = helper.bits().trailing_zeros() as usize;
        self.link_output.runtime.resolve_symbol(RUNTIME_HELPER_NAMES[index])
      },
      |importer_idx| {
        rendered_modules
          .as_ref()
          .is_some_and(|rendered_modules| rendered_modules.contains(&importer_idx))
      },
    );

    let resolve_stmt_ref =
      |reference: &SymbolOrMemberExprRef,
       meta: &crate::types::linking_metadata::LinkingMetadata| {
        match reference {
          SymbolOrMemberExprRef::Symbol(referenced) => {
            Some(symbols.canonical_ref_resolving_namespace(*referenced))
          }
          SymbolOrMemberExprRef::MemberExpr(member_expr) => member_expr
            .represent_symbol_ref(&meta.resolved_member_expr_refs)
            .map(|sym_ref| symbols.canonical_ref_resolving_namespace(sym_ref)),
        }
      };

    let mut candidates: FxHashSet<ModuleIdx> = FxHashSet::default();
    for (module_idx, module) in self.link_output.module_table.iter_enumerated() {
      let Some(module) = module.as_normal() else { continue };
      let meta = &self.link_output.metas[module_idx];
      if module_idx == runtime_idx
        || !meta.is_included
        || !meta.namespace_included
        || module.exports_kind != ExportsKind::Esm
        || meta.wrap_kind() != WrapKind::None
        || meta.has_dynamic_exports
        || meta.wrapped_by_import_defer
        || meta.dynamic_defer_target
        || meta
          .module_namespace_included_reason
          .contains(ModuleNamespaceIncludedReason::SimulateFacadeChunk)
        || meta
          .deferred_namespace_stmt_info
          .is_some_and(|stmt_idx| meta.stmt_info_included.has_bit(stmt_idx))
        || chunk_graph.lazy_dynamic_defer_host(module_idx, meta).is_some()
        || order_state.has_order_wrapper(module_idx)
        || order_state.esm_init_target(module_idx, meta).is_some()
        || order_state.consumer_local_namespace_targets(module_idx).is_some()
        || order_state.requires_namespace(module.namespace_object_ref, |importer_idx| {
          chunk_graph.module_is_in_live_chunk(importer_idx)
        })
      {
        continue;
      }
      let Some(chunk_idx) = chunk_graph.module_to_chunk[module_idx] else {
        continue;
      };
      let chunk = &chunk_graph.chunk_table[chunk_idx];
      if chunk.modules.as_slice() != [module_idx]
        || !matches!(chunk.kind, ChunkKind::EntryPoint { module, .. } if module == module_idx)
        || chunk_graph.common_chunk_exported_facade_chunk_namespace.contains_key(&chunk_idx)
        || order_state.synthetic_statements_for_chunk(chunk_idx).next().is_some()
      {
        continue;
      }
      if matches!(self.options.format, OutputFormat::Cjs) {
        let export_names = || meta.canonical_exports(false).map(|(name, _)| name.as_str());
        match classify_export_mode(self.options.exports, export_names()) {
          OutputExports::Named => {}
          // Importers build the namespace from the `require()` result, which on a cycle can be the
          // `exports` object that `module.exports = value` replaces later.
          OutputExports::Default
            if export_names().eq(["default"]) && !cyclic_modules.contains(&module_idx) => {}
          _ => continue,
        }
      }
      // Every canonical export must be live and emitted by this chunk, and must not reference
      // this module's own namespace object locally.
      let all_exports_live = meta.canonical_exports(false).all(|(_, export)| {
        let canonical = symbols.canonical_ref_for(export.symbol_ref);
        let resolved = symbols.canonical_ref_resolving_namespace(export.symbol_ref);
        resolved != module.namespace_object_ref
          && !self.is_inlined_json_key(canonical)
          && self.cross_chunk_symbol_is_live(
            used_symbol_refs,
            &order_live_symbols,
            export.symbol_ref,
          )
      });
      if !all_exports_live {
        continue;
      }
      // If the module references its own namespace object in its body, keep `var x_exports` so
      // local and cross-chunk references observe the same namespace object identity.
      let self_references_ns =
        self.link_output.stmt_infos[module_idx].iter_enumerated().any(|(stmt_idx, stmt_info)| {
          stmt_idx != StmtInfos::NAMESPACE_STMT_IDX
            && meta.stmt_info_included.has_bit(stmt_idx)
            && stmt_info.referenced_symbols.iter().any(|reference| {
              resolve_stmt_ref(reference, meta) == Some(module.namespace_object_ref)
            })
        });
      if self_references_ns {
        continue;
      }
      candidates.insert(module_idx);
    }

    if candidates.is_empty() {
      return;
    }

    // Exact export symbol keys inserted into `index_chunk_exported_symbols` for each candidate's
    // public exports. Any cross-chunk import of another live symbol owned by the candidate would
    // force the chunk to emit an extra internal export and pollute its native namespace.
    let candidate_public_exports: FxHashMap<ModuleIdx, FxHashSet<SymbolRef>> = candidates
      .iter()
      .map(|&module_idx| {
        let set = self.link_output.metas[module_idx]
          .canonical_exports(false)
          .map(|(_, export)| export.symbol_ref)
          .collect();
        (module_idx, set)
      })
      .collect();

    let disqualify_if_internal =
      |candidates: &mut FxHashSet<ModuleIdx>, importer_idx: Option<ModuleIdx>, sym: SymbolRef| {
        let owner = sym.owner;
        if importer_idx == Some(owner) || !candidates.contains(&owner) {
          return;
        }
        let owner_module = self.link_output.module_table[owner].as_normal().unwrap();
        if sym == owner_module.namespace_object_ref {
          return;
        }
        if candidate_public_exports[&owner].contains(&sym) {
          return;
        }
        if self.cross_chunk_symbol_is_live(used_symbol_refs, &order_live_symbols, sym) {
          candidates.remove(&owner);
        }
      };

    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      if chunk_graph
        .post_chunk_optimization_operations
        .get(&chunk_idx)
        .is_some_and(|flag| *flag == PostChunkOptimizationOperation::Removed)
      {
        continue;
      }
      for &module_idx in &chunk.modules {
        let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
          continue;
        };
        let meta = &self.link_output.metas[module_idx];
        for (stmt_idx, stmt_info) in self.link_output.stmt_infos[module_idx].iter_enumerated() {
          let is_order_runtime_stmt =
            order_state.forces_runtime_stmt(&self.link_output.runtime, module_idx, stmt_info);
          if !meta.stmt_info_included.has_bit(stmt_idx) && !is_order_runtime_stmt {
            continue;
          }
          if stmt_info.import_records.iter().any(|rec_idx| {
            order_state.has_order_cjs_carrier(super::order_wrap_state::OrderCjsCarrierKey {
              importer: module_idx,
              record: *rec_idx,
            }) || (order_state.is_consumer_local_reexport_route(module_idx)
              && module.import_records[*rec_idx].kind == ImportKind::Import)
          }) {
            continue;
          }
          for reference in &stmt_info.referenced_symbols {
            if let Some(sym) = resolve_stmt_ref(reference, meta) {
              disqualify_if_internal(&mut candidates, Some(module_idx), sym);
            }
          }
        }
        for (_, overlay) in order_state.import_overlays_for_importer(module_idx) {
          for referenced in &overlay.referenced_symbols {
            disqualify_if_internal(
              &mut candidates,
              Some(module_idx),
              symbols.canonical_ref_resolving_namespace(*referenced),
            );
          }
        }
      }
      if let Some(entry_id) = chunk.entry_module_idx()
        && self.entry_can_export_bindings(entry_id)
      {
        for (_, export) in self.entry_exports_requiring_bindings(entry_id) {
          disqualify_if_internal(
            &mut candidates,
            Some(entry_id),
            symbols.canonical_ref_resolving_namespace(export.symbol_ref),
          );
        }
      }
      for synthetic in order_state.synthetic_statements_for_chunk(chunk_idx) {
        for referenced in &synthetic.referenced_symbols {
          disqualify_if_internal(
            &mut candidates,
            None,
            symbols.canonical_ref_resolving_namespace(*referenced),
          );
        }
      }
      if candidates.is_empty() {
        return;
      }
    }

    for module_idx in candidates {
      self.link_output.metas[module_idx].native_chunk_namespace = true;
    }
  }

  #[cfg(debug_assertions)]
  fn debug_assert_native_chunk_namespaces(&self, chunk_graph: &ChunkGraph) {
    if !self.options.preserve_modules
      || !matches!(self.options.format, OutputFormat::Esm | OutputFormat::Cjs)
    {
      return;
    }
    for chunk in chunk_graph.chunk_table.iter() {
      let ChunkKind::EntryPoint { module: module_idx, .. } = chunk.kind else {
        continue;
      };
      let meta = &self.link_output.metas[module_idx];
      if !meta.native_chunk_namespace {
        continue;
      }
      let expected: FxHashSet<&str> =
        meta.canonical_exports(false).map(|(name, _)| name.as_str()).collect();
      let actual: FxHashSet<&str> =
        chunk.exports_to_other_chunks.values().flatten().map(CompactStr::as_str).collect();
      debug_assert_eq!(
        actual,
        expected,
        "preserved module `{}` using native chunk namespace must export its exact canonical interface",
        self.link_output.module_table[module_idx].id().as_str(),
      );
    }
  }

  /// When a non-entry chunk hosts a module whose `export * from '<external>'` record was flattened
  /// by an entry chunk, emitting no bare import on the non-entry chunk can still reverse external
  /// evaluation order if a later statically reachable dependency now emits a live bare star-export
  /// external import in that chunk or a chunk it imports. Add the bare import on the non-entry
  /// chunk in that case so the externals evaluate in source order (unless CJS hoisting would run
  /// `require(external)` ahead of an earlier bundled/wrapped module in this chunk or any
  /// flattening entry).
  fn preserve_entry_external_order_for_common_chunks(
    &self,
    chunk_graph: &mut ChunkGraph,
    index_chunk_direct_imports_from_external_modules: &mut IndexVec<
      ChunkIdx,
      ChunkDirectExternalImports,
    >,
    index_cross_chunk_imports: &IndexVec<ChunkIdx, FxHashSet<ChunkIdx>>,
    order_state: &super::order_wrap_state::OrderWrapState,
  ) {
    if chunk_graph.entry_level_star_records.is_empty() {
      return;
    }
    let format = self.options.format;
    let is_cjs = matches!(format, OutputFormat::Cjs);
    let mut candidates: Vec<(ChunkIdx, ModuleIdx, ImportRecordIdx, ModuleIdx)> = vec![];
    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      if !matches!(chunk.kind, ChunkKind::Common) || !chunk_graph.chunk_is_live(chunk_idx) {
        continue;
      }
      for &module_idx in &chunk.modules {
        let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
          continue;
        };
        let meta = &self.link_output.metas[module_idx];
        for (rec_idx, rec) in module.import_records.iter_enumerated() {
          if rec.kind != ImportKind::Import || !rec.meta.contains(ImportRecordMeta::IsExportStar) {
            continue;
          }
          let Some(external_idx) = rec.resolved_module else {
            continue;
          };
          let Some(ext) = self.link_output.module_table[external_idx].as_external() else {
            continue;
          };
          if !ext.side_effects.has_side_effects()
            || !chunk_graph.is_entry_level_star_record(module_idx, rec_idx)
            || chunk_graph
              .entry_level_star_records_needing_chunk_import
              .contains(&(module_idx, rec_idx))
            || chunk_graph
              .namespace_renders_external_star(meta, module_idx, rec_idx, rec.meta, format)
            || self.is_lazy_external_import(module_idx, rec)
          {
            continue;
          }
          if is_cjs
            && (self.chunk_has_earlier_body_module(
              chunk_graph,
              chunk_idx,
              module_idx,
              external_idx,
              order_state,
            ) || chunk_graph.chunk_table.iter_enumerated().any(
              |(entry_chunk_idx, entry_chunk)| {
                let ChunkKind::EntryPoint { module: entry_mod, .. } = entry_chunk.kind else {
                  return false;
                };
                chunk_graph.chunk_is_live(entry_chunk_idx)
                  && entry_chunk.is_entry_level_external(external_idx)
                  && self.chunk_has_earlier_body_module(
                    chunk_graph,
                    entry_chunk_idx,
                    entry_mod,
                    external_idx,
                    order_state,
                  )
              },
            ))
          {
            continue;
          }
          candidates.push((chunk_idx, module_idx, rec_idx, external_idx));
        }
      }
    }
    if candidates.is_empty() {
      return;
    }
    // Precompute, for each candidate `(module_idx, rec_idx)`, the externals and normal modules
    // reachable strictly after `rec_idx` in `module_idx`'s static/require import graph.
    let after_reach: Vec<(Vec<ModuleIdx>, Vec<ModuleIdx>)> = candidates
      .iter()
      .map(|&(_, module_idx, rec_idx, _)| {
        let mut later_direct_exts = vec![];
        let mut reachable_mods = vec![];
        let mut visited = FxHashSet::default();
        visited.insert(module_idx);
        let mut stack = vec![];
        if let Some(module) = self.link_output.module_table[module_idx].as_normal() {
          for (idx, rec) in module.import_records.iter_enumerated() {
            if idx <= rec_idx || !matches!(rec.kind, ImportKind::Import | ImportKind::Require) {
              continue;
            }
            let Some(target) = rec.resolved_module else {
              continue;
            };
            if self.link_output.module_table[target].is_external() {
              later_direct_exts.push(target);
            } else if self.link_output.metas[target].is_included {
              stack.push(target);
            }
          }
        }
        while let Some(curr) = stack.pop() {
          if !visited.insert(curr) {
            continue;
          }
          reachable_mods.push(curr);
          let Some(module) = self.link_output.module_table[curr].as_normal() else {
            continue;
          };
          for rec in &module.import_records {
            if !matches!(rec.kind, ImportKind::Import | ImportKind::Require) {
              continue;
            }
            let Some(target) = rec.resolved_module else {
              continue;
            };
            if self.link_output.module_table[target].is_normal()
              && self.link_output.metas[target].is_included
            {
              stack.push(target);
            }
          }
        }
        (later_direct_exts, reachable_mods)
      })
      .collect();
    let mut reachable_chunks_cache: FxHashMap<ChunkIdx, FxHashSet<ChunkIdx>> = FxHashMap::default();
    let body_triggers = self.compute_common_chunk_body_triggers(
      chunk_graph,
      index_cross_chunk_imports,
      &candidates,
      &after_reach,
      format,
      order_state,
      &mut reachable_chunks_cache,
    );
    loop {
      let mut changed = false;
      for (idx, &(chunk_idx, module_idx, rec_idx, external_idx)) in candidates.iter().enumerate() {
        if chunk_graph
          .entry_level_star_records_needing_chunk_import
          .contains(&(module_idx, rec_idx))
        {
          continue;
        }
        let (later_direct_exts, reachable_mods) = &after_reach[idx];
        let mut loads_later_external = body_triggers[idx];
        let chunk_emits_star_ext = |c: ChunkIdx, ext: ModuleIdx| {
          index_chunk_direct_imports_from_external_modules[c].contains_key(&ext)
            && self.chunk_star_added_external(chunk_graph, c, ext)
        };
        if !loads_later_external {
          loads_later_external = later_direct_exts
            .iter()
            .any(|&ext| ext != external_idx && chunk_emits_star_ext(chunk_idx, ext));
        }
        if !loads_later_external && !reachable_mods.is_empty() {
          let reachable_chunks = reachable_chunks_cache.entry(chunk_idx).or_insert_with(|| {
            Self::collect_reachable_chunks(chunk_graph, index_cross_chunk_imports, chunk_idx)
          });
          'mods: for &target_mod in reachable_mods {
            let Some(target_chunk) = chunk_graph.module_to_chunk[target_mod] else {
              continue;
            };
            if !reachable_chunks.contains(&target_chunk) {
              continue;
            }
            let Some(target_normal) = self.link_output.module_table[target_mod].as_normal() else {
              continue;
            };
            for rec in &target_normal.import_records {
              if !matches!(rec.kind, ImportKind::Import | ImportKind::Require) {
                continue;
              }
              let Some(ext) = rec.resolved_module else {
                continue;
              };
              if ext != external_idx
                && self.link_output.module_table[ext].is_external()
                && chunk_emits_star_ext(target_chunk, ext)
              {
                loads_later_external = true;
                break 'mods;
              }
            }
          }
        }
        if loads_later_external {
          chunk_graph.entry_level_star_records_needing_chunk_import.insert((module_idx, rec_idx));
          index_chunk_direct_imports_from_external_modules[chunk_idx]
            .entry(external_idx)
            .or_default();
          changed = true;
        }
      }
      if !changed {
        break;
      }
    }
  }

  fn collect_reachable_chunks(
    chunk_graph: &ChunkGraph,
    index_cross_chunk_imports: &IndexVec<ChunkIdx, FxHashSet<ChunkIdx>>,
    start_chunk: ChunkIdx,
  ) -> FxHashSet<ChunkIdx> {
    let mut reachable_chunks = FxHashSet::default();
    let mut stack = vec![start_chunk];
    while let Some(curr) = stack.pop() {
      if !reachable_chunks.insert(curr) {
        continue;
      }
      stack.extend(
        index_cross_chunk_imports[curr]
          .iter()
          .copied()
          .chain(chunk_graph.chunk_table[curr].imports_from_other_chunks.keys().copied()),
      );
    }
    reachable_chunks
  }

  #[expect(clippy::too_many_arguments)]
  fn compute_common_chunk_body_triggers(
    &self,
    chunk_graph: &ChunkGraph,
    index_cross_chunk_imports: &IndexVec<ChunkIdx, FxHashSet<ChunkIdx>>,
    candidates: &[(ChunkIdx, ModuleIdx, ImportRecordIdx, ModuleIdx)],
    after_reach: &[(Vec<ModuleIdx>, Vec<ModuleIdx>)],
    format: OutputFormat,
    order_state: &super::order_wrap_state::OrderWrapState,
    reachable_chunks_cache: &mut FxHashMap<ChunkIdx, FxHashSet<ChunkIdx>>,
  ) -> Vec<bool> {
    let mut eager_side_effect_cache: IndexVec<ModuleIdx, Option<bool>> =
      index_vec![None; self.link_output.module_table.len()];
    let CommonChunkEarlierState { module_state: module_earlier_state, chunk_inline_stars } = self
      .collect_common_chunk_earlier_state(
        chunk_graph,
        candidates,
        format,
        order_state,
        &mut eager_side_effect_cache,
      );
    let mut externals_before_module_cache: FxHashMap<ModuleIdx, FxHashSet<ModuleIdx>> =
      FxHashMap::default();
    candidates
      .iter()
      .enumerate()
      .map(|(idx, &(chunk_idx, module_idx, rec_idx, external_idx))| {
        let (has_earlier_side_effect, earlier_inline_star) = module_earlier_state[&module_idx];
        if has_earlier_side_effect || earlier_inline_star.has_other(external_idx) {
          return false;
        }
        if let Some(chunk_stars) = chunk_inline_stars.get(&chunk_idx)
          && chunk_stars.iter().any(|&ext| ext != external_idx)
        {
          let has_earlier_in_self =
            self.link_output.module_table[module_idx].as_normal().is_some_and(|normal| {
              normal.import_records.iter_enumerated().take_while(|&(r_idx, _)| r_idx < rec_idx).any(
                |(_, rec)| {
                  rec
                    .resolved_module
                    .is_some_and(|ext| ext != external_idx && chunk_stars.contains(&ext))
                },
              )
            });
          if has_earlier_in_self {
            return false;
          }
          let reached_before = externals_before_module_cache
            .entry(module_idx)
            .or_insert_with(|| self.externals_reached_before_module(module_idx));
          if chunk_stars.iter().any(|&ext| ext != external_idx && reached_before.contains(&ext)) {
            return false;
          }
        }
        if self.cached_module_has_eager_side_effect_body(
          module_idx,
          order_state,
          &mut eager_side_effect_cache,
        ) {
          return true;
        }
        let (_, reachable_mods) = &after_reach[idx];
        if reachable_mods.is_empty() {
          return false;
        }
        let reachable_chunks = reachable_chunks_cache.entry(chunk_idx).or_insert_with(|| {
          Self::collect_reachable_chunks(chunk_graph, index_cross_chunk_imports, chunk_idx)
        });
        reachable_mods.iter().any(|&target_mod| {
          chunk_graph.module_to_chunk[target_mod]
            .is_some_and(|target_chunk| reachable_chunks.contains(&target_chunk))
            && self.cached_module_has_eager_side_effect_body(
              target_mod,
              order_state,
              &mut eager_side_effect_cache,
            )
        })
      })
      .collect()
  }

  fn cached_module_has_eager_side_effect_body(
    &self,
    module_idx: ModuleIdx,
    order_state: &super::order_wrap_state::OrderWrapState,
    cache: &mut IndexVec<ModuleIdx, Option<bool>>,
  ) -> bool {
    *cache[module_idx]
      .get_or_insert_with(|| self.module_has_eager_side_effect_body(module_idx, order_state))
  }

  fn collect_common_chunk_earlier_state(
    &self,
    chunk_graph: &ChunkGraph,
    candidates: &[(ChunkIdx, ModuleIdx, ImportRecordIdx, ModuleIdx)],
    format: OutputFormat,
    order_state: &super::order_wrap_state::OrderWrapState,
    eager_side_effect_cache: &mut IndexVec<ModuleIdx, Option<bool>>,
  ) -> CommonChunkEarlierState {
    let runtime_idx = self.link_output.runtime.id();
    let mut visited_chunks = FxHashSet::default();
    let mut module_earlier_state = FxHashMap::default();
    let mut chunk_inline_stars: FxHashMap<ChunkIdx, FxHashSet<ModuleIdx>> = FxHashMap::default();
    for &(chunk_idx, _, _, _) in candidates {
      if !visited_chunks.insert(chunk_idx) {
        continue;
      }
      let mut has_earlier_side_effect = false;
      let mut earlier_inline_star = EarlierInlineExternalStar::None;
      for &m_idx in &chunk_graph.chunk_table[chunk_idx].modules {
        module_earlier_state.insert(m_idx, (has_earlier_side_effect, earlier_inline_star));
        if m_idx == runtime_idx {
          continue;
        }
        let Some(normal) = self.link_output.module_table[m_idx].as_normal() else {
          continue;
        };
        if !has_earlier_side_effect
          && (normal.side_effects.has_side_effects()
            || self.cached_module_has_eager_side_effect_body(
              m_idx,
              order_state,
              eager_side_effect_cache,
            ))
        {
          has_earlier_side_effect = true;
        }
        let meta = &self.link_output.metas[m_idx];
        if meta.namespace_included {
          for (r_idx, rec) in normal.import_records.iter_enumerated() {
            if rec.kind == ImportKind::Import
              && rec.meta.contains(ImportRecordMeta::IsExportStar)
              && let Some(ext) = rec.resolved_module
              && self.link_output.module_table[ext].is_external()
              && chunk_graph.namespace_renders_external_star(meta, m_idx, r_idx, rec.meta, format)
            {
              earlier_inline_star.record(ext);
              chunk_inline_stars.entry(chunk_idx).or_default().insert(ext);
            }
          }
        }
      }
    }
    CommonChunkEarlierState { module_state: module_earlier_state, chunk_inline_stars }
  }

  fn externals_reached_before_module(&self, target_mod: ModuleIdx) -> FxHashSet<ModuleIdx> {
    let mut earlier_externals = FxHashSet::default();
    for &entry_mod in self.link_output.entries.keys() {
      if entry_mod == target_mod || !self.link_output.metas[entry_mod].is_included {
        continue;
      }
      let mut visited = FxHashSet::default();
      let mut seen_externals = vec![];
      let mut stack = vec![entry_mod];
      let mut reached = false;
      while let Some(curr) = stack.pop() {
        if curr == target_mod {
          reached = true;
          break;
        }
        if !visited.insert(curr) {
          continue;
        }
        if self.link_output.module_table[curr].is_external() {
          seen_externals.push(curr);
          continue;
        }
        let Some(module) = self.link_output.module_table[curr].as_normal() else {
          continue;
        };
        for rec in module.import_records.iter().rev() {
          if !matches!(rec.kind, ImportKind::Import | ImportKind::Require) {
            continue;
          }
          let Some(target) = rec.resolved_module else {
            continue;
          };
          if self.link_output.module_table[target].is_external()
            || self.link_output.metas[target].is_included
          {
            stack.push(target);
          }
        }
      }
      if reached {
        earlier_externals.extend(seen_externals);
      }
    }
    earlier_externals
  }

  fn module_has_eager_side_effect_body(
    &self,
    module_idx: ModuleIdx,
    order_state: &super::order_wrap_state::OrderWrapState,
  ) -> bool {
    let Some(normal) = self.link_output.module_table[module_idx].as_normal() else {
      return false;
    };
    let meta = &self.link_output.metas[module_idx];
    if !meta.wrap_kind().is_none() || order_state.has_order_wrapper(module_idx) {
      return false;
    }
    self.link_output.stmt_infos[module_idx].iter_enumerated_without_namespace_stmt().any(
      |(stmt_idx, stmt_info)| {
        meta.stmt_info_included.has_bit(stmt_idx)
          && stmt_info.eval_flags.has_side_effect_for_tree_shaking()
          && !stmt_info
            .import_records
            .iter()
            .any(|&r| normal.import_records[r].kind == ImportKind::Import)
      },
    )
  }

  /// Marks entry-level external re-exports on ESM/CJS entry chunks that precede a side-effectful
  /// bare star-export external load (directly or in a later imported chunk) so the format printer
  /// emits them at their `static_imports` position instead of after that star-added load.
  ///
  /// Three guards prevent regressions:
  /// 1. Only side-effectful externals (`side_effects.has_side_effects()`) can trigger hoisting, so
  ///    a pure external read by another entry never moves a `require()` ahead of local setup code.
  /// 2. In CJS, an entry-level external is not hoisted ahead of an earlier bundled module
  ///    (`!= entry_mod`) that appears before it in `entry_mod`'s own static import order and
  ///    executes after the CJS import header (either hosted in this chunk or wrapped in an
  ///    initializer such as `strictExecutionOrder` / `WrapKind::Esm` / `WrapKind::Cjs`) while
  ///    emitting executable body code (side-effectful or containing included runtime statements).
  /// 3. On a statically imported entry chunk, a later star-added external is ignored as a hoist
  ///    trigger if it lies on a chunk cycle back to this chunk or if another entry reaches that
  ///    external strictly before reaching this entry module (or this chunk) in source DFS order.
  fn preserve_entry_external_order_for_entry_chunks(
    &self,
    chunk_graph: &mut ChunkGraph,
    index_import_ranks: &[Option<ChunkImportRanks>],
    order_state: &super::order_wrap_state::OrderWrapState,
  ) {
    chunk_graph.hoisted_entry_external_imports.clear();
    let format = self.options.format;
    if !matches!(format, OutputFormat::Esm | OutputFormat::Cjs)
      || chunk_graph.entry_level_star_records.is_empty()
    {
      return;
    }
    let is_cjs = matches!(format, OutputFormat::Cjs);
    let statically_imported_chunks: FxHashSet<ChunkIdx> = chunk_graph
      .chunk_table
      .iter_enumerated()
      .filter(|&(idx, _)| chunk_graph.chunk_is_live(idx))
      .flat_map(|(_, chunk)| chunk.imports_from_other_chunks.keys().copied())
      .collect();
    let mut hoisted = vec![];
    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      let ChunkKind::EntryPoint { module: entry_mod, .. } = chunk.kind else {
        continue;
      };
      if !chunk_graph.chunk_is_live(chunk_idx)
        || chunk.entry_level_external_module_idx.is_empty()
        || !chunk
          .entry_module(&self.link_output.module_table)
          .is_some_and(|m| matches!(m.exports_kind, rolldown_common::ExportsKind::Esm))
      {
        continue;
      }
      let Some(ranks) = index_import_ranks[chunk_idx.index()].as_ref() else {
        continue;
      };
      let conflicting_externals = if statically_imported_chunks.contains(&chunk_idx) {
        self.externals_reached_before_entry(chunk_graph, chunk_idx, entry_mod)
      } else {
        FxHashSet::default()
      };
      let direct_star_added: FxHashSet<ModuleIdx> = chunk
        .direct_imports_from_external_modules
        .iter()
        .filter(|(ext_idx, _)| {
          !conflicting_externals.contains(ext_idx)
            && self.chunk_star_added_external(chunk_graph, chunk_idx, *ext_idx)
        })
        .map(|&(ext_idx, _)| ext_idx)
        .collect();
      let mut later_star_externals: FxHashSet<ModuleIdx> = FxHashSet::default();
      for &static_import in chunk.static_imports.iter().rev() {
        match static_import {
          StaticImport::Chunk(dep_chunk) => {
            let mut visited = FxHashSet::default();
            let mut stack = vec![dep_chunk];
            let mut reaches_self = false;
            let mut dep_externals = vec![];
            while let Some(curr) = stack.pop() {
              if curr == chunk_idx {
                reaches_self = true;
                continue;
              }
              if !visited.insert(curr) {
                continue;
              }
              let curr_chunk = &chunk_graph.chunk_table[curr];
              for &(ext_idx, _) in &curr_chunk.direct_imports_from_external_modules {
                if !conflicting_externals.contains(&ext_idx)
                  && self.chunk_star_added_external(chunk_graph, curr, ext_idx)
                {
                  dep_externals.push(ext_idx);
                }
              }
              stack.extend(curr_chunk.imports_from_other_chunks.keys().copied());
            }
            if !reaches_self {
              later_star_externals.extend(dep_externals);
            }
          }
          StaticImport::External(ext_idx) => {
            if direct_star_added.contains(&ext_idx) {
              later_star_externals.insert(ext_idx);
            } else if chunk.is_entry_level_external(ext_idx)
              && self.link_output.module_table[ext_idx].side_effects().has_side_effects()
              && !chunk.direct_imports_from_external_modules.iter().any(|&(id, _)| id == ext_idx)
              && ranks.externals.contains_key(&ext_idx)
              && later_star_externals.iter().any(|&other| other != ext_idx)
              && !(is_cjs
                && self.chunk_has_earlier_body_module(
                  chunk_graph,
                  chunk_idx,
                  entry_mod,
                  ext_idx,
                  order_state,
                ))
            {
              hoisted.push((chunk_idx, ext_idx));
              later_star_externals.insert(ext_idx);
            }
          }
        }
      }
    }
    chunk_graph.hoisted_entry_external_imports.extend(hoisted);
  }

  /// True iff `entry_mod`'s own static import order reaches a bundled normal module (`!= entry_mod`)
  /// before `ext_idx` that executes after the CJS import header — either because it lives in
  /// `chunk_idx` or because it is wrapped (`WrapKind::Esm` / `WrapKind::Cjs`, e.g. under
  /// `strictExecutionOrder` or shared CJS modules, where `require("./dep.cjs")` only defines the
  /// initializer and the entry invokes it later) — and emits executable body code (either
  /// side-effectful or containing included runtime statements such as reading a mutable cross-chunk
  /// binding), so hoisting `require(ext_idx)` to the CJS import header would run `ext_idx` ahead of
  /// that setup/capture code.
  fn chunk_has_earlier_body_module(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    entry_mod: ModuleIdx,
    ext_idx: ModuleIdx,
    order_state: &super::order_wrap_state::OrderWrapState,
  ) -> bool {
    let runtime_idx = self.link_output.runtime.id();
    let mut visited = FxHashSet::default();
    let mut importees = vec![];
    let mut stack = vec![entry_mod];
    while let Some(module_idx) = stack.pop() {
      if module_idx == ext_idx {
        return false;
      }
      if !visited.insert(module_idx) {
        continue;
      }
      if module_idx != entry_mod
        && module_idx != runtime_idx
        && let Some(normal) = self.link_output.module_table[module_idx].as_normal()
      {
        let meta = &self.link_output.metas[module_idx];
        let runs_after_cjs_header = chunk_graph.module_to_chunk[module_idx] == Some(chunk_idx)
          || !meta.wrap_kind().is_none()
          || order_state.has_order_wrapper(module_idx);
        if runs_after_cjs_header {
          let has_included_body = self.link_output.stmt_infos[module_idx]
            .iter_enumerated()
            .skip(1)
            .any(|(stmt_idx, _)| meta.stmt_info_included.has_bit(stmt_idx));
          if normal.side_effects.has_side_effects() || has_included_body {
            return true;
          }
        }
      }
      if module_idx != runtime_idx {
        self.push_kept_static_importees(module_idx, &mut importees);
        stack.extend(importees.drain(..).rev());
      }
    }
    false
  }

  /// Collects externals encountered strictly before `entry_mod` (or before first entering
  /// `chunk_idx` when `other_entry` lives outside `chunk_idx` and never reaches `entry_mod`) in
  /// the source-order static/require DFS of any other included entry. Hoisting an entry-level
  /// external on `entry_mod`'s chunk ahead of any such external can invert that sibling entry's
  /// dependency order; externals only reached after `entry_mod` do not conflict.
  fn externals_reached_before_entry(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    entry_mod: ModuleIdx,
  ) -> FxHashSet<ModuleIdx> {
    let mut conflicting = FxHashSet::default();
    for &other_entry in self.link_output.entries.keys() {
      if other_entry == entry_mod || !self.link_output.metas[other_entry].is_included {
        continue;
      }
      let other_in_chunk = chunk_graph.module_to_chunk[other_entry] == Some(chunk_idx);
      let mut visited = FxHashSet::default();
      let mut seen_externals = vec![];
      let mut stack = vec![other_entry];
      let mut reached_entry = false;
      let mut first_chunk_hit_externals_len = None;
      while let Some(curr) = stack.pop() {
        if curr == entry_mod {
          reached_entry = true;
          break;
        }
        if !visited.insert(curr) {
          continue;
        }
        if !other_in_chunk
          && first_chunk_hit_externals_len.is_none()
          && chunk_graph.module_to_chunk[curr] == Some(chunk_idx)
        {
          first_chunk_hit_externals_len = Some(seen_externals.len());
        }
        if self.link_output.module_table[curr].is_external() {
          seen_externals.push(curr);
          continue;
        }
        let Some(module) = self.link_output.module_table[curr].as_normal() else {
          continue;
        };
        for rec in module.import_records.iter().rev() {
          if !matches!(rec.kind, ImportKind::Import | ImportKind::Require) {
            continue;
          }
          let Some(target) = rec.resolved_module else {
            continue;
          };
          if self.link_output.module_table[target].is_external()
            || self.link_output.metas[target].is_included
          {
            stack.push(target);
          }
        }
      }
      if reached_entry {
        conflicting.extend(seen_externals);
      } else if let Some(len) = first_chunk_hit_externals_len {
        conflicting.extend(seen_externals.into_iter().take(len));
      }
    }
    conflicting
  }

  /// True iff `chunk_idx` emits an eager, side-effectful bare import for `external_idx` solely
  /// because of an `export * from '<external>'` record (not because of an ordinary static
  /// import). Pure externals (`!side_effects.has_side_effects()`) have no observable evaluation
  /// effect and never trigger order-preserving hoists.
  fn chunk_star_added_external(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    external_idx: ModuleIdx,
  ) -> bool {
    let Some(importee) = self.link_output.module_table[external_idx].as_external() else {
      return false;
    };
    if !importee.side_effects.has_side_effects() {
      return false;
    }
    let format = self.options.format;
    let import_defer = self.options.experimental.is_import_defer_enabled();
    let mut has_star_import = false;
    for &module_idx in &chunk_graph.chunk_table[chunk_idx].modules {
      let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
        continue;
      };
      let meta = &self.link_output.metas[module_idx];
      for (rec_idx, rec) in module.import_records.iter_enumerated() {
        if import_defer && rec.is_defer_phase() {
          continue;
        }
        if rec.kind != ImportKind::Import || rec.resolved_module != Some(external_idx) {
          continue;
        }
        if !rec.meta.contains(ImportRecordMeta::IsExportStar) {
          return false;
        }
        if chunk_graph.external_star_needs_chunk_import(
          chunk_idx,
          meta,
          module_idx,
          rec_idx,
          rec.meta,
          external_idx,
          format,
        ) && !self.is_lazy_external_import(module_idx, rec)
        {
          has_star_import = true;
        }
      }
    }
    has_star_import
  }

  /// [`LinkingMetadata::is_inlined_json_key`](crate::types::linking_metadata::LinkingMetadata::is_inlined_json_key)
  /// for the module that owns `symbol_ref`.
  fn is_inlined_json_key(&self, symbol_ref: SymbolRef) -> bool {
    self.link_output.module_table[symbol_ref.owner].as_normal().is_some_and(|module| {
      self.link_output.metas[symbol_ref.owner].is_inlined_json_key(
        module,
        &self.link_output.symbol_db,
        symbol_ref,
      )
    })
  }
}

type ChunkDirectExternalImports = FxHashMap<ModuleIdx, Vec<(ModuleIdx, NamedImport)>>;

fn is_empty_entry_facade_with_star(chunk: &rolldown_common::Chunk) -> bool {
  matches!(chunk.kind, ChunkKind::EntryPoint { .. })
    && chunk.modules.is_empty()
    && !chunk.entry_level_external_module_idx.is_empty()
}

/// Sorts the importees of a chunk by `exec_order`. Then the importees that `ranks` contains get
/// rank order in their original slots. Finally, move eligible owners toward their barrels
/// without crossing stationary unranked imports.
/// See internal-docs/code-splitting/implementation.md#chunk-import-order.
fn sort_chunk_importees(
  chunk_graph: &ChunkGraph,
  importees: &mut [ChunkIdx],
  ranks: Option<&ChunkImportRanks>,
) {
  sort_chunk_importees_by(
    importees,
    |chunk_idx| chunk_graph.chunk_table[chunk_idx].exec_order,
    ranks,
  );
}

/// The sort of `sort_chunk_importees` with any order key in the place of `exec_order`. The runtime
/// host check `runtime_host_keeps_evaluation_order` sorts with the key that a host would get.
pub(super) fn sort_chunk_importees_by<K: Ord>(
  importees: &mut [ChunkIdx],
  key: impl Fn(ChunkIdx) -> K,
  ranks: Option<&ChunkImportRanks>,
) {
  sort_importees_by(importees, key, ranks.map(|ranks| &ranks.chunks));
  if let Some(ranks) = ranks
    && !ranks.barrel_by_owner.is_empty()
  {
    move_barrel_owners(importees, ranks);
  }
}

/// Move each redundant import towards its barrel without crossing a stationary
/// unranked chunk. Even a side-effect-free leaf can throw before the owner runs.
/// A backward scan finds both the barrel and the nearest barrier in one pass.
/// See internal-docs/code-splitting/implementation.md#chunk-import-order.
fn move_barrel_owners(importees: &mut [ChunkIdx], ranks: &ChunkImportRanks) {
  let mut positions = FxHashMap::default();
  let mut barrier = importees.len();
  let mut moved = vec![false; importees.len()];
  let mut after = FxHashMap::<usize, Vec<ChunkIdx>>::default();
  for (i, &chunk) in importees.iter().enumerate().rev() {
    if ranks.chunks.contains_key(&chunk) {
      positions.insert(chunk, i);
    } else if let Some(&target) =
      ranks.barrel_by_owner.get(&chunk).and_then(|barrel| positions.get(barrel))
    {
      // Stop immediately before a barrier, or just after the barrel if it comes first.
      moved[i] = true;
      after.entry(target.min(barrier - 1)).or_default().push(chunk);
    } else {
      barrier = i;
    }
  }
  if after.is_empty() {
    return;
  }
  let mut sorted = Vec::with_capacity(importees.len());
  for (i, &chunk) in importees.iter().enumerate() {
    if !moved[i] {
      sorted.push(chunk);
    }
    if let Some(owners) = after.remove(&i) {
      sorted.extend(owners.into_iter().rev());
    }
  }
  importees.copy_from_slice(&sorted);
}

fn sort_importees_by<T: Copy + Eq + Hash, K: Ord>(
  importees: &mut [T],
  key: impl Fn(T) -> K,
  ranks: Option<&FxHashMap<T, u32>>,
) {
  importees.sort_unstable_by_key(|importee| key(*importee));
  let Some(ranks) = ranks else {
    return;
  };
  let mut ranked =
    importees.iter().copied().filter(|importee| ranks.contains_key(importee)).collect::<Vec<_>>();
  if ranked.len() < 2 {
    return;
  }
  ranked.sort_unstable_by_key(|importee| ranks[importee]);
  for (slot, importee) in
    importees.iter_mut().filter(|importee| ranks.contains_key(*importee)).zip(ranked)
  {
    *slot = importee;
  }
}

/// Writes the chunk imports and the external imports of a chunk as one list. Each group keeps its
/// own order, and `ranks` place the importees among each other: an importee goes before the
/// importees of the other group with a later rank. An importee without a rank goes right after the
/// importee before it in its group, or first when it starts its group. Between equal ranks a chunk
/// import goes first, so the runtime chunk, which keeps its first place among the chunk imports
/// without a rank, stays first. An importee that a list has twice is written once, at its first
/// place.
/// See internal-docs/code-splitting/implementation.md#chunk-import-order.
pub(super) fn interleave_static_imports(
  chunk_imports: &[ChunkIdx],
  external_imports: &[ModuleIdx],
  ranks: Option<&ChunkImportRanks>,
) -> Vec<StaticImport> {
  let chunk_key = |chunk_idx| ranks.and_then(|ranks| ranks.chunks.get(&chunk_idx).copied());
  let external_key = |module_idx| ranks.and_then(|ranks| ranks.externals.get(&module_idx).copied());
  let mut static_imports = Vec::with_capacity(chunk_imports.len() + external_imports.len());
  let (mut chunk_imports, mut external_imports) = (
    chunk_imports.iter().copied().unique().peekable(),
    external_imports.iter().copied().unique().peekable(),
  );
  // The key of the importee last written of each group, for an importee without a key.
  let (mut last_chunk_key, mut last_external_key) = (None, None);
  loop {
    let next_chunk = chunk_imports.peek().map(|&chunk_idx| chunk_key(chunk_idx).or(last_chunk_key));
    let next_external =
      external_imports.peek().map(|&module_idx| external_key(module_idx).or(last_external_key));
    let take_chunk = match (next_chunk, next_external) {
      (None, None) => break,
      (Some(_), None) => true,
      (None, Some(_)) => false,
      (Some(chunk_key), Some(external_key)) => chunk_key <= external_key,
    };
    if take_chunk {
      last_chunk_key = next_chunk.flatten();
      static_imports.push(StaticImport::Chunk(chunk_imports.next().expect("peeked above")));
    } else {
      last_external_key = next_external.flatten();
      static_imports.push(StaticImport::External(external_imports.next().expect("peeked above")));
    }
  }
  static_imports
}

/// The chunks in the order in which they evaluate when `root` loads and no other chunk has run: a
/// depth-first walk that follows the importees of each chunk in the order that `importees` gives
/// and lists a chunk after its importees. A chunk that the walk reaches again, also through a
/// cycle, keeps its first position. The runtime host check compares this order with the runtime
/// in its own chunk and in the host, with the external modules in the walk.
pub(super) fn chunk_evaluation_order<T: Copy + Eq + Hash>(
  root: T,
  mut importees: impl FnMut(T) -> Vec<T>,
) -> Vec<T> {
  let mut order = vec![];
  let mut visited = FxHashSet::default();
  visited.insert(root);
  // Each entry has a chunk and the importees that the walk did not enter yet, in reverse order.
  let mut root_importees = importees(root);
  root_importees.reverse();
  let mut stack = vec![(root, root_importees)];
  while let Some((chunk_idx, pending)) = stack.last_mut() {
    if let Some(importee) = pending.pop() {
      if visited.insert(importee) {
        let mut next = importees(importee);
        next.reverse();
        stack.push((importee, next));
      }
    } else {
      order.push(*chunk_idx);
      stack.pop();
    }
  }
  order
}

// The same implementation with https://github.com/oxc-project/oxc/blob/crates_v0.86.0/crates/oxc_mangler/src/base54.rs#L30-L31
const FIRST_BASE: u32 = 54;
const REST_BASE: u32 = 64;
const FREQUENT_CHARS: &[u8; REST_BASE as usize] =
  b"etnriaoscludfpmhg_vybxSCwTEDOkAjMNPFILRzBVHUWGKqJYXZQ$1024368579";

// Intentionally NOT routed through `ConflictResolver`. This is a generative base54 namer, not
// a `$N`-suffix one. Its call site shares `deconflict_order_key` with the resolver path, but
// not the conflict loop (#9831).
fn generate_minified_names(mut value: u32) -> CompactStr {
  // `u32::MAX` needs 6 bytes: one base-54 head plus five base-64 digits, because
  // `u32::MAX / FIRST_BASE` lands between `REST_BASE.pow(4)` and `REST_BASE.pow(5)`.
  let mut buffer = [0u8; 6];
  let mut len = 0;

  // Base 54 at first because these are the usable first characters in JavaScript identifiers
  buffer[len] = FREQUENT_CHARS[(value % FIRST_BASE) as usize];
  len += 1;
  value /= FIRST_BASE;

  while value > 0 {
    buffer[len] = FREQUENT_CHARS[(value % REST_BASE) as usize];
    len += 1;
    value /= REST_BASE;
  }
  // SAFETY: every byte written comes from `FREQUENT_CHARS`, which is ASCII.
  CompactStr::new(unsafe { std::str::from_utf8_unchecked(&buffer[..len]) })
}

/// Hashes an export to a name of up to three characters. When the name is taken, only this export
/// hashes again, into a larger set of names.
fn stable_export_name(module_path: &str, name: &str, is_free: impl Fn(&str) -> bool) -> CompactStr {
  // `generate_minified_names` takes a `u32`, which holds all names of up to five characters.
  const MAX_SPACE: u32 = FIRST_BASE * REST_BASE.pow(4);
  let mut space = FIRST_BASE * REST_BASE.pow(2);
  let mut seed = 0;
  loop {
    let mut hasher = Xxh3::with_seed(seed);
    (module_path, name).hash(&mut hasher);
    let slot = u32::try_from(hasher.digest() % u64::from(space)).expect("`space` is a `u32`");
    let candidate = generate_minified_names(slot);
    if is_free(&candidate) {
      return candidate;
    }
    space = space.saturating_mul(REST_BASE).min(MAX_SPACE);
    seed += 1;
  }
}

/// External modules referenced by `__reExport(x_exports, <binding>)` in `module`'s namespace
/// declaration for formats (IIFE, UMD) that pass external dependencies as wrapper parameters
/// instead of calling `require()`.
pub fn namespace_star_external_imports<'a>(
  format: OutputFormat,
  modules: &'a rolldown_common::IndexModules,
  metas: &'a crate::types::linking_metadata::LinkingMetadataVec,
  module: &'a NormalModule,
) -> impl Iterator<Item = ModuleIdx> + 'a {
  let meta = &metas[module.idx];
  (matches!(format, OutputFormat::Iife | OutputFormat::Umd)
    && meta.namespace_included
    && !meta.native_chunk_namespace)
    .then_some(meta.star_exports_from_external_modules.as_slice())
    .into_iter()
    .flatten()
    .filter_map(|&rec_idx| {
      let importee_idx = module.import_records[rec_idx].resolved_module?;
      modules[importee_idx].is_external().then_some(importee_idx)
    })
}

struct CommonChunkEarlierState {
  module_state: FxHashMap<ModuleIdx, (bool, EarlierInlineExternalStar)>,
  chunk_inline_stars: FxHashMap<ChunkIdx, FxHashSet<ModuleIdx>>,
}

#[derive(Clone, Copy)]
enum EarlierInlineExternalStar {
  None,
  One(ModuleIdx),
  Multiple,
}

impl EarlierInlineExternalStar {
  fn record(&mut self, ext: ModuleIdx) {
    *self = match *self {
      Self::None => Self::One(ext),
      Self::One(prev) if prev == ext => Self::One(prev),
      Self::One(_) | Self::Multiple => Self::Multiple,
    };
  }

  fn has_other(self, ext: ModuleIdx) -> bool {
    match self {
      Self::None => false,
      Self::One(prev) => prev != ext,
      Self::Multiple => true,
    }
  }
}
