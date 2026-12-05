use super::{FinalEsmInitMetadata, GenerateStage, Sealed};
use crate::chunk_graph::ChunkGraph;
use crate::esm_init_obligations::{
  ObligationPurpose, WrappedEsmInitTarget, WrappedEsmInitTargetContext,
  collect_entry_reexported_wrapper_inits, collect_wrapped_esm_init_targets_for_import_record,
  for_each_init_obligation_record,
};
use crate::utils::chunk::conflict_resolver::{ConflictResolver, deconflict_order_key};
use crate::utils::chunk::normalize_preserve_entry_signature;
use crate::utils::external_import_interop::external_import_needs_interop;
use itertools::{Itertools, multizip};
use oxc_index::{IndexVec, index_vec};
use oxc_str::CompactStr;
use rolldown_common::{
  ChunkIdx, ChunkKind, ChunkMeta, CrossChunkImportItem, EcmaViewMeta, EntryPointKind, ImportKind,
  ImportRecordIdx, ImportRecordMeta, Module, ModuleIdx, NamedImport, NormalModule, OutputFormat,
  PostChunkOptimizationOperation, PreserveEntrySignatures, RUNTIME_HELPER_NAMES, ResolvedExport,
  ResolvedImportRecord, RuntimeHelper, StaticImport, SymbolOrMemberExprRef, SymbolRef, SymbolRefDb,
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
use std::hash::Hash;

type IndexChunkDependedSymbols = IndexVec<ChunkIdx, FxIndexSet<SymbolRef>>;
type IndexChunkImportsFromExternalModules =
  IndexVec<ChunkIdx, FxHashMap<ModuleIdx, Vec<(ModuleIdx, NamedImport)>>>;
type SortedExternalImports = Vec<(ModuleIdx, Vec<(ModuleIdx, NamedImport)>)>;
type CjsDeferredExternalRequires = FxHashMap<ChunkIdx, FxHashMap<ModuleIdx, Vec<ModuleIdx>>>;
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
struct ChunkImportRanks {
  chunks: FxHashMap<ChunkIdx, u32>,
  externals: FxHashMap<ModuleIdx, u32>,
}

struct EntrySlotActualOrder {
  externals: FxHashMap<ModuleIdx, (usize, usize)>,
  body_modules: Vec<(usize, usize, ModuleIdx)>,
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
  /// two halves apart because `experimentalInlineCommonChunks` decides on the derived state and
  /// registers runtime demand in between; see internal-docs/inline-common-chunks/implementation.md.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn commit_cross_chunk_links(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    state: CrossChunkLinkState,
    used_symbol_refs: &UsedSymbolRefs,
  ) {
    #[cfg(debug_assertions)]
    let predicted_static_import_edges = state.static_importee_table(chunk_graph);
    let CrossChunkLinkState {
      index_chunk_exported_symbols,
      index_chunk_direct_imports_from_external_modules,
      mut index_chunk_indirect_imports_from_external_modules,
      index_imports_from_other_chunks,
      index_cross_chunk_imports,
      index_cross_chunk_dynamic_imports,
      index_chunk_dynamic_imports_from_external_modules,
      order_live_symbols,
      symbol_chunk_table,
    } = state;
    // The single flush of symbol->chunk ownership into the shared symbol database. Everything
    // downstream that reads `chunk_idx` — the module finalizer and the chunk-export generator
    // rendering CJS cross-chunk references — sees exactly this pass's derivation; the what-if
    // passes (prediction, the entry-facade edge query) never write at all.
    self.commit_symbol_chunk_table(&symbol_chunk_table);

    #[cfg(debug_assertions)]
    self.debug_assert_module_level_static_import_prediction(
      chunk_graph,
      used_symbol_refs.view(),
      &index_imports_from_other_chunks,
    );

    self.deconflict_exported_names(
      chunk_graph,
      &index_chunk_exported_symbols,
      used_symbol_refs,
      &order_live_symbols,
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
          + index_chunk_direct_imports_from_external_modules[chunk_idx].len();
        (import_count > 1).then(|| {
          self.chunk_import_ranks(
            chunk_graph,
            chunk_idx,
            Some(&index_cross_chunk_imports[chunk_idx]),
          )
        })
      })
      .collect::<Vec<_>>();
    let index_importee_ranks = index_import_ranks
      .iter()
      .map(|ranks| ranks.as_ref().filter(|_| !is_strict_execution_order).map(|ranks| &ranks.chunks))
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

    #[cfg(debug_assertions)]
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

    let (mut index_sorted_imports_from_external_modules, index_static_external_imports): (
      Vec<_>,
      Vec<_>,
    ) = index_chunk_direct_imports_from_external_modules
      .into_iter_enumerated()
      .map(|(chunk_idx, mut imports_from_external_modules)| {
        let mut static_imports = imports_from_external_modules.keys().copied().collect_vec();
        sort_chunk_importees_by(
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

    let mut index_static_imports = index_static_external_imports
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

    if matches!(self.options.format, OutputFormat::Esm | OutputFormat::Cjs)
      && !self.options.preserve_modules
    {
      self.preserve_entry_external_order(
        chunk_graph,
        &mut index_sorted_imports_from_external_modules,
        &mut index_static_imports,
      );
    }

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

    #[cfg(debug_assertions)]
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
    #[cfg(debug_assertions)]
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
  /// See internal-docs/code-splitting/implementation.md#chunk-import-order.
  pub(super) fn chunk_importee_ranks(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
  ) -> FxHashMap<ChunkIdx, u32> {
    self.chunk_import_ranks(chunk_graph, chunk_idx, None).chunks
  }

  /// The ranks of `chunk_importee_ranks`, plus ranks for the external modules that the walk
  /// reaches. The chunks and the external modules take their ranks from one sequence, so that
  /// `interleave_static_imports` can write the chunk imports and the external imports in one order.
  /// See internal-docs/code-splitting/implementation.md#chunk-import-order.
  fn chunk_import_ranks(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    direct_chunk_imports: Option<&FxHashSet<ChunkIdx>>,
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
    let mut importees = vec![];
    let mut visited = FxHashSet::default();
    // An empty entry facade hosts its entry module in another chunk (`facade_host`). Expand the
    // entry module's own imports in source order so direct externals (such as `export * from`) and
    // directly imported chunks keep their relative order before `facade_host`.
    let facade_host = match chunk.kind {
      ChunkKind::EntryPoint { module, .. } if chunk.modules.is_empty() => {
        chunk_graph.module_to_chunk[module].filter(|&host| host != chunk_idx)
      }
      _ => None,
    };
    let include_export_star = !chunk.entry_level_external_module_idx.is_empty()
      || (self.options.format.is_esm()
        && chunk
          .modules
          .iter()
          .any(|&m| !self.link_output.metas[m].star_exports_from_external_modules.is_empty()));
    // The stack pops the lead module first.
    let mut stack = match chunk.kind {
      ChunkKind::EntryPoint { module, .. } => {
        if facade_host.is_some() {
          visited.insert(module);
          self.push_kept_static_importees_inner(
            module,
            &mut importees,
            include_export_star,
            true,
            false,
          );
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
          let ranked_chunk = if let Some(host) = facade_host
            && let Some(direct) = direct_chunk_imports
            && !direct.contains(&importee)
            && !chunk.imports_from_other_chunks.contains_key(&importee)
          {
            // The facade does not import `importee` directly; its host chunk loads `importee`.
            host
          } else {
            importee
          };
          ranks.entry(ranked_chunk).or_insert_with(&mut take_rank);
          if !chunk.entry_level_external_module_idx.is_empty() {
            // The chunk walk stops at `importee`, so rank any entry-level external that this
            // chunk re-exports through `module_idx`'s `export *` chain right after `ranked_chunk`.
            // Otherwise it stays unranked and `interleave_static_imports` would place it ahead of
            // earlier ranked chunk imports.
            let mut star_stack = vec![module_idx];
            let mut star_visited = FxHashSet::default();
            while let Some(star_mod) = star_stack.pop() {
              if !star_visited.insert(star_mod) {
                continue;
              }
              match &module_table[star_mod] {
                Module::Normal(normal) => {
                  for rec in normal.import_records.iter().rev() {
                    if rec.meta.contains(ImportRecordMeta::IsExportStar)
                      && let Some(target) = rec.resolved_module
                    {
                      star_stack.push(target);
                    }
                  }
                }
                Module::External(_) => {
                  if chunk.is_entry_level_external(star_mod) {
                    external_ranks.entry(star_mod).or_insert_with(&mut take_rank);
                  }
                }
              }
            }
          }
        }
        Some(_) => {
          walked += 1;
          // The runtime only imports helper externals such as `node:module`, which keep their
          // `exec_order` position.
          if module_idx != runtime_idx {
            self.push_kept_static_importees_inner(
              module_idx,
              &mut importees,
              include_export_star,
              true,
              false,
            );
            stack.extend(importees.drain(..).rev());
          }
        }
        None => {
          if module_table[module_idx].is_external() {
            external_ranks.entry(module_idx).or_insert_with(&mut take_rank);
          }
        }
      }
    }
    if let Some(host) = facade_host {
      ranks.entry(host).or_insert_with(&mut take_rank);
    }
    if matches!(chunk.kind, ChunkKind::Common) {
      let module_count =
        chunk.modules.iter().filter(|&&module_idx| module_idx != runtime_idx).count();
      if walked < module_count {
        return ChunkImportRanks::default();
      }
    }
    ChunkImportRanks { chunks: ranks, externals: external_ranks }
  }

  /// Returns `(external_idx, owner_module_idx, pos_in_chunk_modules)` for eager side-effectful
  /// CJS namespace-star merges rendered inside `chunk_idx`'s body.
  fn cjs_body_ns_star_externals(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
  ) -> Vec<(ModuleIdx, ModuleIdx, usize)> {
    if !matches!(self.options.format, OutputFormat::Cjs) {
      return vec![];
    }
    let import_defer = self.options.experimental.is_import_defer_enabled();
    let module_table = &self.link_output.module_table;
    let mut out = vec![];
    for (mod_pos, &module_idx) in chunk_graph.chunk_table[chunk_idx].modules.iter().enumerate() {
      let meta = &self.link_output.metas[module_idx];
      if !meta.namespace_included || (import_defer && meta.wrapped_by_import_defer) {
        continue;
      }
      let Some(module) = module_table[module_idx].as_normal() else {
        continue;
      };
      for &rec_idx in &meta.star_exports_from_external_modules {
        let rec = &module.import_records[rec_idx];
        if !chunk_graph.namespace_renders_external_star(
          meta,
          module_idx,
          rec_idx,
          rec.meta,
          self.options.format,
        ) {
          continue;
        }
        if let Some(ext_idx) = rec.resolved_module
          && module_table[ext_idx].side_effects().has_side_effects()
          && !self.is_lazy_external_import(module_idx, rec)
        {
          out.push((ext_idx, module_idx, mod_pos));
        }
      }
    }
    out
  }

  fn chunk_eagerly_evaluates_external(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    ext_idx: ModuleIdx,
    hoisted: &FxHashSet<(ChunkIdx, ModuleIdx)>,
  ) -> bool {
    let module_table = &self.link_output.module_table;
    let import_defer = self.options.experimental.is_import_defer_enabled();
    module_table[ext_idx].side_effects().has_side_effects()
      && (!import_defer
        || chunk_graph.chunk_table[chunk_idx].is_entry_level_external(ext_idx)
        || hoisted.contains(&(chunk_idx, ext_idx))
        || chunk_graph.chunk_table[chunk_idx].modules.iter().any(|&module_idx| {
          module_table[module_idx].as_normal().is_some_and(|module| {
            module.import_records.iter().any(|rec| {
              rec.kind == ImportKind::Import
                && rec.resolved_module == Some(ext_idx)
                && !rec.is_defer_phase()
            })
          })
        }))
  }

  /// Whether `module_idx` acts as an execution-order barrier that a promoted external load must
  /// not jump ahead of. Reuses `order_sensitive_modules` (`fold_execution_order.rs`, covering own
  /// side effects, reads of imported mutable bindings, and wrapper-calling importers) together
  /// with `EcmaViewMeta::ExecutionOrderSensitive` (covering top-level import reads, global reads,
  /// and `/* @__PURE__ */` initializers whose result can observe earlier mutations).
  fn module_is_order_barrier(
    &self,
    module_idx: ModuleIdx,
    order_sensitive: &IndexVec<ModuleIdx, bool>,
  ) -> bool {
    if module_idx == self.link_output.runtime.id() {
      return false;
    }
    if order_sensitive[module_idx] {
      return true;
    }
    let meta = &self.link_output.metas[module_idx];
    if !meta.is_included
      || meta.wrap_kind() != WrapKind::None
      || (self.options.experimental.is_import_defer_enabled() && meta.wrapped_by_import_defer)
    {
      return false;
    }
    self.link_output.module_table[module_idx].as_normal().is_some_and(|module| {
      module.meta.contains(EcmaViewMeta::ExecutionOrderSensitive)
        && self.link_output.stmt_infos[module_idx]
          .iter_enumerated_without_namespace_stmt()
          .any(|(stmt_idx, _)| meta.stmt_info_included.has_bit(stmt_idx))
    })
  }

  /// CommonJS helper: defer entry-chunk top-level externals that natively follow a same-chunk
  /// body `__reExport(ns, require(...))` merge right after that anchor module so earlier bundled
  /// setup modules stay ahead of both externals.
  fn defer_cjs_entry_externals_after_ns_stars(
    &self,
    chunk_graph: &ChunkGraph,
    entry_chunks: &[(ChunkIdx, ModuleIdx)],
    index_sorted_imports_from_external_modules: &[SortedExternalImports],
    index_static_imports: &[Vec<StaticImport>],
    hoisted: &FxHashSet<(ChunkIdx, ModuleIdx)>,
  ) -> (CjsDeferredExternalRequires, FxHashMap<ChunkIdx, FxHashSet<ModuleIdx>>) {
    let mut deferred_cjs: FxHashMap<ChunkIdx, FxHashMap<ModuleIdx, Vec<ModuleIdx>>> =
      FxHashMap::default();
    let mut deferred_cjs_set: FxHashMap<ChunkIdx, FxHashSet<ModuleIdx>> = FxHashMap::default();
    if !matches!(self.options.format, OutputFormat::Cjs) {
      return (deferred_cjs, deferred_cjs_set);
    }

    let module_table = &self.link_output.module_table;
    let mut importees = vec![];
    for &(chunk_idx, entry_mod) in entry_chunks {
      let body_stars = self.cjs_body_ns_star_externals(chunk_graph, chunk_idx);
      if body_stars.is_empty() {
        continue;
      }
      let top_externals: Vec<ModuleIdx> = index_static_imports[chunk_idx.index()]
        .iter()
        .filter_map(|imp| match *imp {
          StaticImport::External(ext_idx)
            if self.chunk_eagerly_evaluates_external(chunk_graph, chunk_idx, ext_idx, hoisted) =>
          {
            Some(ext_idx)
          }
          _ => None,
        })
        .collect();
      if top_externals.is_empty() {
        continue;
      }

      // Externals evaluated by chunks statically imported by this entry run before the chunk
      // body; do not defer an external that natively precedes any of them.
      let mut imported_chunk_externals = FxHashSet::default();
      let mut visited_chunks = FxHashSet::default();
      visited_chunks.insert(chunk_idx);
      let mut c_stack: Vec<ChunkIdx> = index_static_imports[chunk_idx.index()]
        .iter()
        .filter_map(|imp| match *imp {
          StaticImport::Chunk(dep) if visited_chunks.insert(dep) => Some(dep),
          _ => None,
        })
        .collect();
      while let Some(c_idx) = c_stack.pop() {
        for &imp in &index_static_imports[c_idx.index()] {
          match imp {
            StaticImport::Chunk(dep) => {
              if visited_chunks.insert(dep) {
                c_stack.push(dep);
              }
            }
            StaticImport::External(ext_idx) => {
              if self.chunk_eagerly_evaluates_external(chunk_graph, c_idx, ext_idx, hoisted) {
                imported_chunk_externals.insert(ext_idx);
              }
            }
          }
        }
        for (ext_idx, _, _) in self.cjs_body_ns_star_externals(chunk_graph, c_idx) {
          imported_chunk_externals.insert(ext_idx);
        }
      }

      let mut relevant = imported_chunk_externals.clone();
      relevant.extend(top_externals.iter().copied());
      relevant.extend(body_stars.iter().map(|&(ext, _, _)| ext));

      let mut desired_rank: FxHashMap<ModuleIdx, usize> = FxHashMap::default();
      let mut visited_mods = FxHashSet::default();
      let mut mod_stack = vec![entry_mod];
      while let Some(mod_idx) = mod_stack.pop() {
        if !visited_mods.insert(mod_idx) {
          continue;
        }
        match &module_table[mod_idx] {
          Module::External(_) => {
            if relevant.contains(&mod_idx) {
              let rank = desired_rank.len();
              desired_rank.entry(mod_idx).or_insert(rank);
            }
          }
          Module::Normal(_) => {
            self.push_kept_static_importees_inner(mod_idx, &mut importees, true, false, true);
            mod_stack.extend(importees.drain(..).rev());
          }
        }
      }

      let max_chunk_ext_rank =
        imported_chunk_externals.iter().filter_map(|ext| desired_rank.get(ext).copied()).max();
      let chunk_modules = &chunk_graph.chunk_table[chunk_idx].modules;
      let direct_externals_map: FxHashMap<ModuleIdx, &[(ModuleIdx, NamedImport)]> =
        index_sorted_imports_from_external_modules[chunk_idx.index()]
          .iter()
          .map(|(ext, items)| (*ext, items.as_slice()))
          .collect();

      let import_defer = self.options.experimental.is_import_defer_enabled();
      let mut candidates: Vec<(ModuleIdx, usize, Option<usize>)> =
        Vec::with_capacity(top_externals.len());
      for ext_idx in top_externals {
        let Some(&rank) = desired_rank.get(&ext_idx) else {
          continue;
        };
        let mut anchor_pos = if max_chunk_ext_rank.is_some_and(|max_r| rank < max_r) {
          None
        } else {
          body_stars
            .iter()
            .filter(|&&(body_ext, _, _)| {
              body_ext != ext_idx
                && desired_rank.get(&body_ext).is_some_and(|&body_rank| body_rank < rank)
            })
            .map(|&(_, _, pos)| pos)
            .max()
        };
        if let Some(pos) = anchor_pos {
          // Only eager static imports (and their named-import bindings) require `ext_idx` to be
          // bound before `chunk_modules[..=pos]`; lazy `import()` / deferred records do not.
          let used_at_or_before_anchor = chunk_modules[..=pos].iter().any(|&m_idx| {
            module_table[m_idx].as_normal().is_some_and(|m| {
              m.import_records.iter().any(|r| {
                r.kind == ImportKind::Import
                  && !(import_defer && r.is_defer_phase())
                  && r.resolved_module == Some(ext_idx)
              })
            })
          }) || direct_externals_map.get(&ext_idx).is_some_and(
            |items| items.iter().any(|(importer, _)| chunk_modules[..=pos].contains(importer)),
          );
          if used_at_or_before_anchor {
            anchor_pos = None;
          }
        }
        candidates.push((ext_idx, rank, anchor_pos));
      }

      // Preserve order between deferred and remaining eager top-level externals: an external cannot
      // be deferred behind any remaining eager external with a larger `desired_rank`.
      let max_eager_rank =
        candidates.iter().filter_map(|&(_, rank, anchor)| anchor.is_none().then_some(rank)).max();
      candidates.sort_by_key(|&(_, rank, _)| rank);
      for (ext_idx, rank, anchor_pos) in candidates {
        let Some(anchor_pos) = anchor_pos else {
          continue;
        };
        if max_eager_rank.is_some_and(|max_r| rank < max_r) {
          continue;
        }
        let anchor_mod = chunk_modules[anchor_pos];
        deferred_cjs.entry(chunk_idx).or_default().entry(anchor_mod).or_default().push(ext_idx);
        deferred_cjs_set.entry(chunk_idx).or_default().insert(ext_idx);
      }
    }

    (deferred_cjs, deferred_cjs_set)
  }

  /// Walks `index_static_imports[chunk_idx]` in runtime DFS order and returns:
  /// - each eager side-effectful external's `(root_slot, actual_pos)`, and
  /// - `(root_slot, externals_seen_before, module_idx)` for each bundled module evaluated inside
  ///   an imported chunk slot (`m_pos <= orig_pos` iff `module_idx` ran before that external's
  ///   first evaluation).
  fn collect_entry_slot_actual_order(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    index_static_imports: &[Vec<StaticImport>],
    hoisted: &FxHashSet<(ChunkIdx, ModuleIdx)>,
    deferred_cjs: &CjsDeferredExternalRequires,
    deferred_cjs_set: &FxHashMap<ChunkIdx, FxHashSet<ModuleIdx>>,
  ) -> EntrySlotActualOrder {
    let is_cjs = matches!(self.options.format, OutputFormat::Cjs);
    let mut actual_info: FxHashMap<ModuleIdx, (usize, usize)> = FxHashMap::default();
    let mut body_modules: Vec<(usize, usize, ModuleIdx)> = vec![];
    let mut actual_pos = 0usize;
    let mut visited_chunks = FxHashSet::default();
    visited_chunks.insert(chunk_idx);

    for (root_slot, &root_imp) in index_static_imports[chunk_idx.index()].iter().enumerate() {
      match root_imp {
        StaticImport::External(ext_idx) => {
          if deferred_cjs_set.get(&chunk_idx).is_some_and(|set| set.contains(&ext_idx)) {
            continue;
          }
          if self.chunk_eagerly_evaluates_external(chunk_graph, chunk_idx, ext_idx, hoisted) {
            actual_info.entry(ext_idx).or_insert_with(|| {
              let pos = actual_pos;
              actual_pos += 1;
              (root_slot, pos)
            });
          }
        }
        StaticImport::Chunk(dep_chunk) => {
          if !visited_chunks.insert(dep_chunk) {
            continue;
          }
          let mut chunk_stack = vec![(dep_chunk, 0usize)];
          while let Some((c_idx, next_i)) = chunk_stack.last_mut() {
            let c_idx = *c_idx;
            let imports = &index_static_imports[c_idx.index()];
            if *next_i >= imports.len() {
              chunk_stack.pop();
              if is_cjs {
                let body_stars = self.cjs_body_ns_star_externals(chunk_graph, c_idx);
                let c_deferred = deferred_cjs.get(&c_idx);
                let mut star_by_mod: FxHashMap<ModuleIdx, Vec<ModuleIdx>> = FxHashMap::default();
                for (ext_idx, owner, _) in body_stars {
                  star_by_mod.entry(owner).or_default().push(ext_idx);
                }
                for &m_idx in &chunk_graph.chunk_table[c_idx].modules {
                  for &ext_idx in star_by_mod.get(&m_idx).into_iter().flatten() {
                    actual_info.entry(ext_idx).or_insert_with(|| {
                      let pos = actual_pos;
                      actual_pos += 1;
                      (root_slot, pos)
                    });
                  }
                  body_modules.push((root_slot, actual_pos, m_idx));
                  for &ext_idx in c_deferred.and_then(|map| map.get(&m_idx)).into_iter().flatten() {
                    actual_info.entry(ext_idx).or_insert_with(|| {
                      let pos = actual_pos;
                      actual_pos += 1;
                      (root_slot, pos)
                    });
                  }
                }
              } else {
                for &m_idx in &chunk_graph.chunk_table[c_idx].modules {
                  body_modules.push((root_slot, actual_pos, m_idx));
                }
              }
              continue;
            }
            let imp = imports[*next_i];
            *next_i += 1;
            match imp {
              StaticImport::Chunk(next_dep) => {
                if visited_chunks.insert(next_dep) {
                  chunk_stack.push((next_dep, 0));
                }
              }
              StaticImport::External(ext_idx) => {
                if deferred_cjs_set.get(&c_idx).is_some_and(|set| set.contains(&ext_idx)) {
                  continue;
                }
                if self.chunk_eagerly_evaluates_external(chunk_graph, c_idx, ext_idx, hoisted) {
                  actual_info.entry(ext_idx).or_insert_with(|| {
                    let pos = actual_pos;
                    actual_pos += 1;
                    (root_slot, pos)
                  });
                }
              }
            }
          }
        }
      }
    }

    EntrySlotActualOrder { externals: actual_info, body_modules }
  }

  /// Preserves each live entry chunk's native external evaluation order when an imported chunk
  /// (such as another entry, a shared/manual chunk, or a split facade host) or a CJS body-level
  /// namespace merge evaluates those externals in a different order.
  ///
  /// - In CommonJS, when an entry chunk has top-level externals that natively follow a same-chunk
  ///   body `__reExport(ns, require(...))` merge (and are not needed before an earlier module or
  ///   imported chunk), those `require()` statements are deferred right after that anchor module so
  ///   earlier bundled setup code stays ahead of both externals.
  /// - For cross-chunk inversions in ESM and CJS, each out-of-order external is inserted right
  ///   before the earliest conflicting top-level import slot, keeping earlier non-conflicting setup
  ///   chunks ahead of it and skipping promotion when it would jump ahead of a bundled body side
  ///   effect that natively precedes that external.
  ///
  /// See internal-docs/external-star-exports/implementation.md.
  fn preserve_entry_external_order(
    &self,
    chunk_graph: &mut ChunkGraph,
    index_sorted_imports_from_external_modules: &mut [SortedExternalImports],
    index_static_imports: &mut [Vec<StaticImport>],
  ) {
    let module_table = &self.link_output.module_table;
    let import_defer = self.options.experimental.is_import_defer_enabled();
    let mut hoisted: FxHashSet<(ChunkIdx, ModuleIdx)> = FxHashSet::default();

    let entry_chunks: Vec<(ChunkIdx, ModuleIdx)> = chunk_graph
      .chunk_table
      .iter_enumerated()
      .filter_map(|(chunk_idx, chunk)| {
        let ChunkKind::EntryPoint { module: entry_mod, .. } = chunk.kind else {
          return None;
        };
        if !chunk_graph.chunk_is_live(chunk_idx)
          || (import_defer && self.link_output.metas[entry_mod].wrapped_by_import_defer)
        {
          return None;
        }
        Some((chunk_idx, entry_mod))
      })
      .collect();
    if entry_chunks.is_empty() {
      chunk_graph.hoisted_entry_external_imports.clear();
      chunk_graph.cjs_deferred_external_requires.clear();
      return;
    }

    let (deferred_cjs, deferred_cjs_set) = self.defer_cjs_entry_externals_after_ns_stars(
      chunk_graph,
      &entry_chunks,
      index_sorted_imports_from_external_modules,
      index_static_imports,
      &hoisted,
    );

    // Slot-aware cross-chunk hoisting over live entry chunks so each entry preserves its native
    // external order without jumping ahead of earlier setup or order-sensitive initializers.
    let max_passes = entry_chunks.len().clamp(1, 8);
    let mut importees = vec![];
    let mut order_sensitive: Option<IndexVec<ModuleIdx, bool>> = None;
    for _ in 0..max_passes {
      let mut changed = false;
      for &(chunk_idx, entry_mod) in &entry_chunks {
        let has_chunk_import = index_static_imports[chunk_idx.index()]
          .iter()
          .any(|imp| matches!(imp, StaticImport::Chunk(_)));
        if !has_chunk_import {
          continue;
        }

        let EntrySlotActualOrder { externals: actual_info, body_modules } = self
          .collect_entry_slot_actual_order(
            chunk_graph,
            chunk_idx,
            index_static_imports,
            &hoisted,
            &deferred_cjs,
            &deferred_cjs_set,
          );
        if actual_info.len() < 2 {
          continue;
        }

        // Compute the native post-order DFS evaluation rank of modules starting at `entry_mod`
        // along with the native order of `actual_info` externals.
        let mut desired_externals = vec![];
        let mut native_rank: FxHashMap<ModuleIdx, usize> = FxHashMap::default();
        let mut visited_mods = FxHashSet::default();
        let mut mod_stack = vec![(entry_mod, false)];
        while let Some((mod_idx, exiting)) = mod_stack.pop() {
          if exiting {
            let rank = native_rank.len();
            native_rank.insert(mod_idx, rank);
            continue;
          }
          if !visited_mods.insert(mod_idx) {
            continue;
          }
          match &module_table[mod_idx] {
            Module::External(_) => {
              let rank = native_rank.len();
              native_rank.insert(mod_idx, rank);
              if actual_info.contains_key(&mod_idx) {
                desired_externals.push(mod_idx);
              }
            }
            Module::Normal(_) => {
              mod_stack.push((mod_idx, true));
              self.push_kept_static_importees_inner(mod_idx, &mut importees, true, false, true);
              mod_stack.extend(importees.drain(..).rev().map(|m| (m, false)));
            }
          }
        }

        // Scan right-to-left: whenever `desired_externals[i]` currently evaluates after an
        // external that should follow it, insert `desired_externals[i]` right before the earliest
        // conflicting top-level slot (`min_eff.0`), unless doing so would jump ahead of an
        // order-sensitive bundled module initializer (side effect, changing-binding read, or
        // `ExecutionOrderSensitive` read) that natively runs before `desired_externals[i]`. Tuples
        // `(slot, 0, i)` represent hoisted slots strictly before `(slot, 1, pos)`.
        let mut min_eff = (usize::MAX, 1u8, usize::MAX);
        let mut insert_before: FxHashMap<usize, Vec<ModuleIdx>> = FxHashMap::default();
        let mut moved: FxHashSet<ModuleIdx> = FxHashSet::default();
        for (i, &ext_idx) in desired_externals.iter().enumerate().rev() {
          let (orig_slot, orig_pos) = actual_info[&ext_idx];
          let eff = (orig_slot, 1u8, orig_pos);
          if eff > min_eff {
            let target_slot = min_eff.0;
            let ext_rank = native_rank[&ext_idx];
            let order_sensitive =
              order_sensitive.get_or_insert_with(|| self.order_sensitive_modules());
            let crosses_earlier_barrier = body_modules.iter().any(|&(m_slot, m_pos, m_idx)| {
              m_slot >= target_slot
                && m_pos <= orig_pos
                && native_rank.get(&m_idx).is_some_and(|&m_rank| m_rank < ext_rank)
                && self.module_is_order_barrier(m_idx, order_sensitive)
            });
            if !crosses_earlier_barrier {
              insert_before.entry(target_slot).or_default().push(ext_idx);
              moved.insert(ext_idx);
              hoisted.insert((chunk_idx, ext_idx));
              min_eff = (target_slot, 0u8, i);
            }
          } else {
            min_eff = eff;
          }
        }
        if moved.is_empty() {
          continue;
        }
        changed = true;

        let static_imports = &mut index_static_imports[chunk_idx.index()];
        let mut reordered = Vec::with_capacity(static_imports.len() + moved.len());
        for (slot, imp) in static_imports.drain(..).enumerate() {
          if let Some(exts) = insert_before.remove(&slot) {
            for ext_idx in exts.into_iter().rev() {
              reordered.push(StaticImport::External(ext_idx));
            }
          }
          if !matches!(imp, StaticImport::External(e) if moved.contains(&e)) {
            reordered.push(imp);
          }
        }
        *static_imports = reordered;

        let direct_externals = &mut index_sorted_imports_from_external_modules[chunk_idx.index()];
        let mut existing: FxHashMap<ModuleIdx, Vec<(ModuleIdx, NamedImport)>> =
          direct_externals.drain(..).collect();
        let mut new_direct = Vec::with_capacity(existing.len() + moved.len());
        for imp in static_imports.iter() {
          if let StaticImport::External(ext_idx) = *imp {
            let items = existing.remove(&ext_idx).unwrap_or_default();
            new_direct.push((ext_idx, items));
          }
        }
        new_direct.extend(existing);
        *direct_externals = new_direct;
      }
      if !changed {
        break;
      }
    }

    chunk_graph.hoisted_entry_external_imports = hoisted;
    chunk_graph.cjs_deferred_external_requires = deferred_cjs;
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
  pub(super) fn push_kept_static_importees(
    &self,
    module_idx: ModuleIdx,
    importees: &mut Vec<ModuleIdx>,
  ) {
    self.push_kept_static_importees_inner(module_idx, importees, false, true, false);
  }

  fn push_kept_static_importees_inner(
    &self,
    module_idx: ModuleIdx,
    importees: &mut Vec<ModuleIdx>,
    include_export_star: bool,
    include_deferred: bool,
    include_included_normal: bool,
  ) {
    let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
      return;
    };
    let mut is_kept = self.kept_importee(module_idx);
    let mut binding_owners = None;
    // Rank eager edges first. Loading a shared chunk for a deferred binding can run unrelated
    // eager modules in that chunk. See internal-docs/import-defer/implementation.md.
    let import_defer = self.options.experimental.is_import_defer_enabled();
    let deferred = (import_defer && include_deferred).then(|| {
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
      if is_kept(importee)
        || (include_export_star && record.meta.contains(ImportRecordMeta::IsExportStar))
        || (include_included_normal
          && self.link_output.module_table[importee].is_normal()
          && self.link_output.metas[importee].is_included)
      {
        importees.push(importee);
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
    }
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
  #[cfg(debug_assertions)]
  fn debug_assert_runtime_host_keeps_evaluation_order(
    &self,
    chunk_graph: &ChunkGraph,
    index_sorted_cross_chunk_imports: &[Vec<ChunkIdx>],
    index_importee_ranks: &[Option<&FxHashMap<ChunkIdx, u32>>],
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

    let symbol_chunk_table = self.collect_depended_symbols(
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
    }
  }

  #[expect(clippy::too_many_arguments)]
  fn collect_external_import(
    &self,
    chunk_graph: &ChunkGraph,
    importer_idx: ModuleIdx,
    rec_idx: ImportRecordIdx,
    import_record: &ResolvedImportRecord,
    external_module_idx: ModuleIdx,
    imports_from_external_modules: &mut FxHashMap<ModuleIdx, Vec<(ModuleIdx, NamedImport)>>,
    dynamic_imports_from_external_modules: &mut FxIndexSet<ModuleIdx>,
  ) {
    if matches!(import_record.kind, ImportKind::DynamicImport)
      && import_record.dynamic_import_expr_info.as_ref().is_none_or(|info| {
        self.link_output.metas[importer_idx].stmt_info_included.has_bit(info.stmt_info_idx)
      })
    {
      dynamic_imports_from_external_modules.insert(external_module_idx);
    }
    // Ensure the external module is imported in case it has side effects. In ESM, also include
    // namespace-rendered `export * from '<external>'` records so `render_esm_chunk_imports` hoists
    // `import * as` into `static_imports` source order.
    let ns_renders_star = self.options.format.is_esm()
      && chunk_graph.namespace_renders_external_star(
        &self.link_output.metas[importer_idx],
        importer_idx,
        rec_idx,
        import_record.meta,
        self.options.format,
      );
    if matches!(import_record.kind, ImportKind::Import)
      && (!import_record.meta.contains(ImportRecordMeta::IsExportStar) || ns_renders_star)
      && !self.is_lazy_external_import(importer_idx, import_record)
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
  ) -> SymbolChunkTable {
    let symbols = &self.link_output.symbol_db;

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

              stmt_info.referenced_symbols.iter().for_each(|reference_ref| {
                let resolved = match reference_ref {
                  rolldown_common::SymbolOrMemberExprRef::Symbol(referenced) => {
                    Some(symbols.canonical_ref_resolving_namespace(*referenced))
                  }
                  rolldown_common::SymbolOrMemberExprRef::MemberExpr(member_expr) => member_expr
                    .represent_symbol_ref(
                      &self.link_output.metas[module.idx].resolved_member_expr_refs,
                    )
                    .map(|sym_ref| symbols.canonical_ref_resolving_namespace(sym_ref)),
                };
                let Some(sym) = resolved else { return };
                if can_skip_same_chunk(chunk_id, sym) {
                  #[cfg(debug_assertions)]
                  skipped.insert(sym);
                  return;
                }
                self.add_depended_symbol_with_wrapped_esm_init(
                  chunk_graph,
                  order_state,
                  depended_symbols,
                  sym,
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

          // An entry-level external is an import of this chunk that the printers upgrade to a
          // re-export, so it keeps its place among the chunk's imports.
          for &external_idx in &chunk.entry_level_external_module_idx {
            imports_from_external_modules.entry(external_idx).or_default();
          }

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
              self.add_depended_symbol_with_wrapped_esm_init(
                chunk_graph,
                order_state,
                depended_symbols,
                symbols.canonical_ref_resolving_namespace(*referenced),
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
      for sym in skipped {
        debug_assert!(
          table.chunk_of(sym, symbols).is_none_or(|owner| owner == chunk_id),
          "skipped {sym:?} in {chunk_id:?} but its declaration is in another chunk",
        );
        self.add_depended_symbol_with_wrapped_esm_init(
          chunk_graph,
          order_state,
          &mut dependencies,
          sym,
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
    table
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

  pub(super) fn entry_can_export_bindings(&self, entry: ModuleIdx) -> bool {
    // With a dropped signature, a CommonJS entry runs its dependencies through its wrapper.
    !matches!(self.link_output.metas[entry].wrap_kind(), WrapKind::Cjs)
      || (matches!(self.options.format, OutputFormat::Esm) && self.entry_preserves_signature(entry))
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
    itertools::Either::Right(exports.filter(|(name, _)| name.as_str() != "default"))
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
          symbols.canonical_ref_resolving_namespace(export.symbol_ref).owner,
          &mut verdicts,
        )
      });
    if self.options.is_strict_execution_order_enabled() {
      for export_ref in sorted_export_refs {
        self.add_depended_symbol_with_wrapped_esm_init(
          chunk_graph,
          order_state,
          depended_symbols,
          symbols.canonical_ref_resolving_namespace(export_ref.symbol_ref),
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
  ) {
    let meta = &self.link_output.metas[symbol_ref.owner];
    if order_state.is_consumer_local_reexport_route(symbol_ref.owner)
      && order_state
        .esm_init_target(symbol_ref.owner, meta)
        .is_some_and(|target| target.wrapper_ref == symbol_ref)
    {
      return;
    }
    if !self.options.is_strict_execution_order_enabled() {
      // Off-strict keeps main's exact shape: lowering never mutates the chunk graph, so the
      // liveness guards below can never fire.
      depended_symbols.insert(symbol_ref);
      if matches!(meta.wrap_kind(), WrapKind::Esm)
        && let Some(wrapper_ref) = meta.wrapper_ref
        && wrapper_ref != symbol_ref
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

    if let Some(target) = order_state.esm_init_target(symbol_ref.owner, meta) {
      let target_is_live = order_state.init_target_included_in_live_chunk(
        &target,
        meta,
        symbol_ref.owner,
        chunk_graph,
      );
      if target.wrapper_ref == symbol_ref && !target_is_live {
        return;
      }
      depended_symbols.insert(symbol_ref);
      if target.wrapper_ref != symbol_ref && target_is_live {
        depended_symbols.insert(target.wrapper_ref);
      }
      return;
    }

    depended_symbols.insert(symbol_ref);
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
      if let Some(targets) = order_state.consumer_local_namespace_targets(*dynamic_entry) {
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
        self.add_depended_symbol_with_wrapped_esm_init(
          chunk_graph,
          order_state,
          depended_symbols,
          self.link_output.symbol_db.canonical_ref_resolving_namespace(*referenced),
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
              // (#10020).
              if self.is_inlined_json_key(self.link_output.symbol_db.canonical_ref_for(symbol)) {
                continue;
              }
              index_chunk_exported_symbols[chunk_id].entry(symbol).or_default().push(name.clone());
            }
          }
        }

        // A chunk that absorbed a dynamic-entry facade must publish that absorbed
        // entry's namespace/wrapper so the importer's rewritten dynamic import can
        // extract it via `.then(n => n.<ns>)`. Applies regardless of chunk kind:
        // a `DynamicEntryMergedIntoUserDefinedEntry` elimination puts the entry
        // into a `ChunkKind::EntryPoint`, while a `DynamicEntryMergedIntoCommonChunk`
        // elimination puts it into a `ChunkKind::Common`.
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
            if matches!(meta.wrap_kind(), WrapKind::Cjs) {
              // For CJS modules, export only wrapper_ref (require_xxx)
              // Generated code: `import('./chunk.js').then((n) => __toESM(n.require_xxx()))`
              if let Some(wrapper_ref) = meta.wrapper_ref {
                index_chunk_exported_symbols[chunk_id].entry(wrapper_ref).or_default();
              }
            } else if let Some(targets) =
              order_state.consumer_local_namespace_targets(*dynamic_entry_module)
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
                };
                index_chunk_exported_symbols[chunk_id].entry(wrapper_ref).or_default();
              }
              let ns_ref = self.link_output.module_table[*dynamic_entry_module]
                .namespace_object_ref()
                .expect("dynamic entry should be normal module");
              index_chunk_exported_symbols[chunk_id].entry(ns_ref).or_default();
            } else if let Some(target) = order_state.esm_init_target(*dynamic_entry_module, meta) {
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
            index_cross_chunk_imports[chunk_id].insert(importee_chunk_idx);
            let imports_from_other_chunks = &mut index_imports_from_other_chunks[chunk_id];
            imports_from_other_chunks
              .entry(importee_chunk_idx)
              .or_default()
              .push(CrossChunkImportItem { import_ref });
            index_chunk_exported_symbols[importee_chunk_idx].entry(import_ref).or_default();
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

  fn deconflict_exported_names(
    &self,
    chunk_graph: &mut ChunkGraph,
    index_chunk_exported_symbols: &IndexChunkExportedSymbols,
    used_symbol_refs: &UsedSymbolRefs,
    order_live_symbols: &FxHashSet<SymbolRef>,
  ) {
    let is_preserve_modules_enabled = self.options.preserve_modules;
    let allow_to_minify_internal_exports =
      !is_preserve_modules_enabled && self.options.minify_internal_exports;
    // Generate cross-chunk exports. These must be computed before cross-chunk
    // imports because of export alias renaming, which must consider all export
    // aliases simultaneously to avoid collisions.
    let preserve_export_names_modules =
      std::mem::take(&mut chunk_graph.common_chunk_preserve_export_names_modules);
    for (chunk_id, chunk) in chunk_graph.chunk_table.iter_mut_enumerated() {
      if allow_to_minify_internal_exports {
        // Reference: https://github.com/rollup/rollup/blob/f76339428586620ff3e4c32fce48f923e7be7b05/src/utils/exportNames.ts#L5
        let mut named_index = 0;
        let mut used_names = FxHashSet::default();

        let mut processed_entry_exports = FxHashSet::default();
        if let Some(entry_module_idx) = chunk.entry_module_idx() {
          let exported_chunk_symbols = &index_chunk_exported_symbols[chunk_id];
          // If this's an entry point, we need to make sure the entry modules' exports are not minified.
          let entry_module = &self.link_output.metas[entry_module_idx];
          entry_module.canonical_exports(false).for_each(|(name, export)| {
            let export_ref = self.link_output.symbol_db.canonical_ref_for(export.symbol_ref);
            if !exported_chunk_symbols.contains_key(&export.symbol_ref)
              || !self.link_output.retained_export_symbols.contains(&export.symbol_ref)
            {
              // Rolldown supports tree-shaking on dynamic entries, so not all exports are used.
              return;
            }
            used_names.insert(name.clone());
            chunk.exports_to_other_chunks.entry(export_ref).or_default().push(name.clone());
            processed_entry_exports.insert(export_ref);
          });
        }
        // Also preserve exports from AllowExtension emitted chunks that were merged into this chunk
        if let Some(modules) = preserve_export_names_modules.get(&chunk_id) {
          let exported_chunk_symbols = &index_chunk_exported_symbols[chunk_id];
          for &module_idx in modules {
            let module_meta = &self.link_output.metas[module_idx];
            module_meta.canonical_exports(false).for_each(|(name, export)| {
              let export_ref = self.link_output.symbol_db.canonical_ref_for(export.symbol_ref);
              // Use canonical ref for lookup since that's the key in exported_chunk_symbols
              if !exported_chunk_symbols.contains_key(&export_ref)
                || !self.link_output.retained_export_symbols.contains(&export_ref)
              {
                return;
              }
              // Skip if already processed (e.g., same symbol re-exported from multiple modules)
              if processed_entry_exports.contains(&export_ref) {
                return;
              }
              used_names.insert(name.clone());
              chunk.exports_to_other_chunks.entry(export_ref).or_default().push(name.clone());
              processed_entry_exports.insert(export_ref);
            });
          }
        }
        for (chunk_export, _predefined_names) in index_chunk_exported_symbols[chunk_id]
          .iter()
          .sorted_unstable_by_key(|(symbol_ref, _predefined_names)| {
            // Canonical naming order — see `deconflict_order_key`.
            deconflict_order_key(
              **symbol_ref,
              &self.link_output.module_table,
              &self.link_output.symbol_db,
            )
          })
        {
          let export_ref = self.link_output.symbol_db.canonical_ref_for(*chunk_export);
          if processed_entry_exports.contains(&export_ref) {
            continue;
          }

          let mut export_name: CompactStr;
          loop {
            named_index += 1;
            export_name = generate_minified_names(named_index);
            // Unreachable in practice — the generator first produces the four-character `then`
            // at value 443,179, i.e. after ~443k internal exports in one chunk — but it is the
            // only other source of internal export names, so make it impossible rather than
            // improbable.
            if !used_names.contains(&export_name) && export_name != THENABLE_HAZARD_EXPORT_NAME {
              break;
            }
          }
          used_names.insert(export_name.clone());
          chunk.exports_to_other_chunks.entry(export_ref).or_default().push(export_name);
        }

        continue;
      }

      // The symbols an `emitFile` consumer reaches under the name `then`. Unlike an entry
      // signature they arrive with no predefined name, so they would otherwise be
      // indistinguishable from a bundler-owned internal name below. Only the export name is the
      // contract: a preserve-name module whose local `then` leaves under an alias goes through
      // the resolver like everything else, so it can never hand `then` to the chunk.
      //
      // The carve-out below additionally requires the declaring symbol to be named `then`: with
      // internal minification off this pass outputs declaring-symbol names, so export aliases are
      // already not honored — a pre-existing defect tracked in #10500, whose fix (routing
      // preserved names through the predefined-names path) also removes this set and the
      // first-wins flag below.
      let preserved_then_refs: FxHashSet<SymbolRef> = preserve_export_names_modules
        .get(&chunk_id)
        .map(|modules| {
          modules
            .iter()
            .flat_map(|&module_idx| {
              self.link_output.metas[module_idx]
                .canonical_exports(false)
                .filter(|(name, _)| name.as_str() == THENABLE_HAZARD_EXPORT_NAME)
                .map(|(_, export)| self.link_output.symbol_db.canonical_ref_for(export.symbol_ref))
            })
            .collect()
        })
        .unwrap_or_default();
      let mut preserved_then_taken = false;

      let mut resolver =
        ConflictResolver::with_capacity(index_chunk_exported_symbols[chunk_id].len());
      // Names taken from source symbols can collide with `then`; reserving it up front deconflicts
      // those to `then$1` like any other collision. See
      // internal-docs/code-splitting/design.md ("Thenable chunk namespaces"). Predefined names take the `lst` branch below,
      // which re-reserves (a no-op) and emits them verbatim, so a public `then` still stays `then`.
      resolver.reserve(CompactStr::new_const(THENABLE_HAZARD_EXPORT_NAME));
      for (chunk_export, predefined_names) in index_chunk_exported_symbols[chunk_id]
        .iter()
        .sorted_by_cached_key(|(symbol_ref, _predefined_names)| {
          // Canonical naming order — see `deconflict_order_key`.
          deconflict_order_key(
            **symbol_ref,
            &self.link_output.module_table,
            &self.link_output.symbol_db,
          )
        })
      {
        // Same liveness rule as the cross-chunk import loop above (dynamic entries
        // register their namespace refs among the exported-symbol candidates).
        if !self.cross_chunk_symbol_is_live(
          used_symbol_refs.view(),
          order_live_symbols,
          *chunk_export,
        ) {
          continue;
        }
        let original_name: CompactStr = match predefined_names.as_slice() {
          [] => CompactStr::new(chunk_export.name(&self.link_output.symbol_db)),
          lst => {
            for item in lst {
              resolver.reserve(CompactStr::new(item));
            }

            chunk.exports_to_other_chunks.entry(*chunk_export).or_default().extend_from_slice(lst);
            continue;
          }
        };
        // A special case for `default` export when setting `preserve_modules`: the
        // single default export per chunk must be named `default`. Otherwise use the
        // `default_export_ref` representative name. The `&&` keeps the `entry_module`
        // lookup guarded behind the `preserve_modules` check.
        //
        // `preserve_modules` emits one chunk per module, so a chunk normally carries the module it
        // mirrors. Synthetic chunks are the exception: the shared `rolldown-runtime` chunk that
        // strict execution order splits out mirrors no user module and is `ChunkKind::Common`, so
        // it has no entry module and none of its exports can be a module's default export.
        let base = if self.options.preserve_modules
          && chunk
            .entry_module(&self.link_output.module_table)
            .is_some_and(|entry_module| entry_module.default_export_ref == *chunk_export)
        {
          CompactStr::new_const("default")
        } else {
          original_name
        };
        let chosen = if base == THENABLE_HAZARD_EXPORT_NAME
          && !preserved_then_taken
          && preserved_then_refs
            .contains(&self.link_output.symbol_db.canonical_ref_for(*chunk_export))
        {
          // A name an `emitFile` consumer relies on is a contract, so it keeps `then`. The
          // reservation above only fences off bundler-owned internal names. Two preserved
          // modules both exporting the name `then` cannot both be honored — the second falls
          // back to the resolver so the chunk at least stays parseable.
          preserved_then_taken = true;
          base
        } else {
          resolver.resolve(base, |_, _| true)
        };
        chunk.exports_to_other_chunks.entry(*chunk_export).or_default().push(chosen);
      }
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

/// Sorts the importees of a chunk by `exec_order`. Then the importees that `ranks` contains get
/// rank order, in the positions that they already have. The other importees, for example the
/// runtime chunk, keep their positions.
/// See internal-docs/code-splitting/implementation.md#chunk-import-order.
fn sort_chunk_importees(
  chunk_graph: &ChunkGraph,
  importees: &mut [ChunkIdx],
  ranks: Option<&FxHashMap<ChunkIdx, u32>>,
) {
  sort_chunk_importees_by(
    importees,
    |chunk_idx| chunk_graph.chunk_table[chunk_idx].exec_order,
    ranks,
  );
}

/// The sort of `sort_chunk_importees` with any order key in the place of `exec_order`. The runtime
/// host check `runtime_host_keeps_evaluation_order` sorts with the key that a host would get.
pub(super) fn sort_chunk_importees_by<T: Copy + Eq + Hash, K: Ord>(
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
fn interleave_static_imports(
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
/// in its own chunk and in the host.
pub(super) fn chunk_evaluation_order(
  root: ChunkIdx,
  mut importees: impl FnMut(ChunkIdx) -> Vec<ChunkIdx>,
) -> Vec<ChunkIdx> {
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
