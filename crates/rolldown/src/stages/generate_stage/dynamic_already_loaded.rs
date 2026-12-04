use std::collections::VecDeque;

use oxc_index::{IndexVec, index_vec};
use rolldown_common::{
  ChunkIdx, ChunkKind, ChunkMeta, ImportKind, ImportRecordIdx, ImportRecordMeta, ModuleIdx,
  PreserveEntrySignatures, RuntimeHelper, StmtEvalFlags, StmtInfoIdx, SymbolOrMemberExprRef,
  SymbolRef, UsedSymbolRefsBuilder, UsedSymbolRefsView,
  dynamic_import_usage::DynamicImportExportsUsage, side_effects::DeterminedSideEffects,
};
use rolldown_error::{BuildDiagnostic, ChunkCycleEdge, ChunkCycleEdgeKind};
#[cfg(not(target_family = "wasm"))]
use rolldown_utils::rayon::IndexedParallelIterator;
use rolldown_utils::rayon::{IntoParallelRefIterator, ParallelIterator};
use rolldown_utils::{BitSet, indexmap::FxIndexMap};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::chunk_graph::ChunkGraph;
use crate::esm_init_obligations::collect_entry_reexported_wrapper_inits;
use crate::stages::link_stage::IncludeContext;
use crate::utils::chunk::normalize_preserve_entry_signature;

use super::{
  GenerateStage,
  code_splitting::IndexSplittingInfo,
  dynamic_entry_namespace::is_pure_dynamic_entry_chunk,
  fold_execution_order::{EntryOrders, imported_order_sensitive_externals},
  manual_code_splitting::ManualGroupPlan,
  reduced_chunk_graph::{AtomExecutionOrders, ReducedChunkGraph},
  simulated_facade_inclusion::include_simulated_facade_namespace,
};

struct ChunkAtom {
  modules: Vec<ModuleIdx>,
  dependent_entries: BitSet,
  /// The planned manual group chunk that takes the atom's modules (see `ManualGroupPlan`), or the
  /// runtime chunk (see `split_atoms_for_plan`).
  manual_group: Option<usize>,
}

/// Atom-level edge graphs for the pass's two consumers. `reachability` under-approximates the
/// emitted chunk imports (safe to miss an edge, never to invent one); `cycle` over-approximates
/// them (safe to invent an edge, never to miss one). See `compute_atom_dependencies`.
struct AtomDependencyGraphs {
  reachability: Vec<Vec<usize>>,
  cycle: Vec<Vec<usize>>,
}

/// The atoms of the fold and what it computes before its moves.
struct PreparedFold {
  atoms: Vec<ChunkAtom>,
  module_to_atom_idx: IndexVec<ModuleIdx, Option<usize>>,
  /// The `cycle` graph of `compute_atom_dependencies`.
  atom_dependencies: Vec<Vec<usize>>,
  /// Per atom, its bits without the dynamic entries whose importers already load it, or `None`
  /// when the atom has no move to try.
  reduced_bits_by_atom: Vec<Option<BitSet>>,
  dynamic_entry_modules_by_entry: Vec<Option<ModuleIdx>>,
  /// `None` with strict execution order, which keeps the order through its wrappers.
  order: Option<FoldOrderContext>,
}

/// What the execution-order check of the fold reads besides the atoms. See
/// `ReducedChunkGraph::check_execution_order`.
struct FoldOrderContext {
  /// The `reachability` graph of `compute_atom_dependencies`.
  certain_dependencies: Vec<Vec<usize>>,
  already_loaded_atoms_by_entry: Vec<BitSet>,
  order_sensitive: IndexVec<ModuleIdx, bool>,
}

/// Per atom, its modules, those of them whose position matters, and the externals whose position
/// matters that they import.
struct AtomOrderInputs {
  modules: Vec<Vec<ModuleIdx>>,
  order_sensitive: Vec<Vec<ModuleIdx>>,
  externals: Vec<Vec<ModuleIdx>>,
}

/// The fold as it runs when the manual groups are decided after it, for the fold against the
/// planned group chunks. See `GenerateStage::fold_without_groups`.
pub(super) struct FoldWithoutGroups {
  prepared: PreparedFold,
  /// Per atom, whether that fold accepts its move.
  moved: Vec<bool>,
  /// The cycles of that fold's graph, if it started cyclic and a cycle rejected a move. For the
  /// `IneffectiveChunkOptimization` warning.
  initial_cycles: Vec<Vec<ChunkCycleEdge>>,
}

struct DynamicEntryAnalysis {
  dynamic_entry_indices: Vec<usize>,
  dynamic_entry_modules_by_entry: Vec<Option<ModuleIdx>>,
  dynamic_imports_by_entry: Vec<BitSet>,
  dynamically_dependent_entries_by_dynamic_entry: Vec<BitSet>,
}

enum ReducedEntriesAction {
  Avoid,
  Apply,
  // The atom can be added to the dynamic entry chunk, but it needs care to preserve
  // its namespace due to it being dynamically imported.
  ApplyWithNamespaceExtraction { entry_chunk_idx: ChunkIdx, entry_module_idx: ModuleIdx },
}

impl ReducedEntriesAction {
  fn apply_if(apply: bool) -> Self {
    if apply { ReducedEntriesAction::Apply } else { ReducedEntriesAction::Avoid }
  }

  fn record_namespace_extraction(
    &self,
    namespace_extractions: &mut FxHashSet<(ChunkIdx, ModuleIdx)>,
  ) {
    if let ReducedEntriesAction::ApplyWithNamespaceExtraction {
      entry_chunk_idx,
      entry_module_idx,
    } = *self
    {
      namespace_extractions.insert((entry_chunk_idx, entry_module_idx));
    }
  }

  /// Records the chunk when this plain merge moves the atom into the chunk of a pure dynamic
  /// entry. A plain merge into such a chunk passes only the weak first check of
  /// `can_use_reduced_dependent_entries`. `find_leaking_dynamic_entry_namespaces` checks the chunk
  /// again with the links.
  fn record_dynamic_entry_merge_target(
    &self,
    reduced: &BitSet,
    chunk_graph: &ChunkGraph,
    dynamic_entry_merge_targets: &mut FxHashSet<ChunkIdx>,
  ) {
    if matches!(self, ReducedEntriesAction::Apply)
      && reduced.bit_count() == 1
      && let Some(entry_bit) = reduced.index_of_one().next()
      && let entry_chunk_idx = ChunkIdx::from_raw(entry_bit)
      && chunk_graph.chunk_table.get(entry_chunk_idx).is_some_and(is_pure_dynamic_entry_chunk)
    {
      dynamic_entry_merge_targets.insert(entry_chunk_idx);
    }
  }
}

/// A reduction that the pass accepted but did not apply in its first loop: the cycle check or the
/// execution-order check rejected the move, or the move waits for
/// `keep_inlinable_dynamic_entry_atoms_shared`.
struct RejectedMove {
  atom_idx: usize,
  reduced: BitSet,
  action: ReducedEntriesAction,
}

impl GenerateStage<'_> {
  pub(super) fn optimize_dynamic_entry_bits(
    &mut self,
    index_splitting_info: &mut IndexSplittingInfo,
    chunk_graph: &mut ChunkGraph,
    entries_len: u32,
    used_symbol_refs_builder: &mut UsedSymbolRefsBuilder,
    dynamic_entry_merge_targets: &mut FxHashSet<ChunkIdx>,
    planned: Option<(&ManualGroupPlan, FoldWithoutGroups)>,
  ) {
    let mut namespace_extractions = FxHashSet::default();
    let flattened_entry_modules = self.flattened_entry_modules();
    let is_planned = planned.is_some();
    let mut cycles_without_groups = vec![];
    let prepared = match planned {
      Some((plan, mut fold)) => {
        cycles_without_groups = std::mem::take(&mut fold.initial_cycles);
        self.split_atoms_for_plan(fold, plan, &flattened_entry_modules, used_symbol_refs_builder)
      }
      None => {
        let Some(prepared) = self.prepare_fold(
          index_splitting_info,
          entries_len,
          &flattened_entry_modules,
          used_symbol_refs_builder,
        ) else {
          return;
        };
        prepared
      }
    };
    let PreparedFold {
      mut atoms,
      module_to_atom_idx,
      atom_dependencies,
      mut reduced_bits_by_atom,
      dynamic_entry_modules_by_entry,
      order,
    } = prepared;
    // Indexed by entry bit, so `ReducedChunkGraph` can pair each facade chunk with its entry
    // module's host atom.
    let host_atom_by_entry_bit: Vec<Option<usize>> =
      flattened_entry_modules.iter().map(|&module_idx| module_to_atom_idx[module_idx]).collect();

    let manual_group_by_atom: Vec<Option<usize>> =
      atoms.iter().map(|atom| atom.manual_group).collect();
    let atom_order_inputs = order.as_ref().map(|order| self.atom_order_inputs(&atoms, order));
    let mut reduced_chunk_graph = ReducedChunkGraph::new(
      atoms.iter().map(|atom| &atom.dependent_entries),
      &atom_dependencies,
      &host_atom_by_entry_bit,
      &manual_group_by_atom,
    );
    // With a plan, a group chunk can run before a module that the entry runs earlier, so the moves
    // that `fold_without_groups` accepted are checked again against the group chunks
    // (`chunk_optimization/dynamic_already_loaded_manual_group_order`).
    if let (Some(order), Some(inputs)) = (&order, &atom_order_inputs) {
      self.check_fold_execution_order(
        &mut reduced_chunk_graph,
        order,
        inputs,
        &module_to_atom_idx,
        &flattened_entry_modules,
      );
    }
    let mut changed = false;
    let mut rejected_moves = vec![];
    // With manual groups, a rejected move is not retried (`issues/9225`).
    let retries = !self.options.has_manual_code_splitting_groups();
    // A move that can cost a facade file waits for `keep_inlinable_dynamic_entry_atoms_shared`.
    let waits_for_facade_check = |atom: &ChunkAtom| {
      retries
        && atom.dependent_entries.bit_count() == 1
        && self.prefers_inline_with_dynamic_entries(&atom.modules)
    };
    for (atom_idx, atom) in atoms.iter_mut().enumerate() {
      let Some(reduced) = reduced_bits_by_atom[atom_idx].take() else {
        continue;
      };
      // A group takes the module wherever its bits put it, so the move changes no chunk and needs
      // no check. The plan already counted the module with these bits.
      if atom.manual_group.is_some() {
        atom.dependent_entries = reduced;
        changed = true;
        continue;
      }
      let original_dependent_entries = std::mem::replace(&mut atom.dependent_entries, reduced);
      let action = self.can_use_reduced_dependent_entries(
        atom,
        &original_dependent_entries,
        &atom.dependent_entries,
        chunk_graph,
        &dynamic_entry_modules_by_entry,
      );
      if matches!(action, ReducedEntriesAction::Avoid) {
        atom.dependent_entries = original_dependent_entries;
      } else if !waits_for_facade_check(atom)
        && reduced_chunk_graph.try_move(atom_idx, &atom.dependent_entries)
      {
        changed = true;
        action.record_namespace_extraction(&mut namespace_extractions);
        action.record_dynamic_entry_merge_target(
          &atom.dependent_entries,
          chunk_graph,
          dynamic_entry_merge_targets,
        );
      } else {
        let reduced = std::mem::replace(&mut atom.dependent_entries, original_dependent_entries);
        rejected_moves.push(RejectedMove { atom_idx, reduced, action });
      }
    }
    if retries {
      self.keep_inlinable_dynamic_entry_atoms_shared(
        &mut rejected_moves,
        &atoms,
        &module_to_atom_idx,
        &dynamic_entry_modules_by_entry,
      );
      changed |= Self::retry_rejected_moves(
        &mut atoms,
        &mut reduced_chunk_graph,
        &mut rejected_moves,
        &mut namespace_extractions,
        chunk_graph,
        dynamic_entry_merge_targets,
      );
    }

    // While the graph has a cycle, a move succeeds only if it leaves the graph acyclic. So a graph
    // that still has a cycle here is the graph the pass started with, and every move left in
    // `rejected_moves` was last tried against it. A cyclic graph with no such move costs nothing,
    // and neither does one whose moves only the order check rejected.
    // With a plan, `fold_without_groups` made this check on its graph, which has no group nodes.
    let cycles = if is_planned {
      cycles_without_groups
    } else if !rejected_moves.is_empty()
      && reduced_chunk_graph.rejected_a_move_for_a_cycle()
      && !reduced_chunk_graph.is_acyclic()
    {
      self.initial_fold_graph_cycles(
        &reduced_chunk_graph,
        &atoms,
        &module_to_atom_idx,
        &flattened_entry_modules,
        used_symbol_refs_builder,
      )
    } else {
      vec![]
    };
    if !cycles.is_empty() {
      self
        .link_output
        .diagnostics
        .push(BuildDiagnostic::ineffective_chunk_optimization(cycles).with_severity_warning());
    }

    // With a plan, the bits already hold the moves of `fold_without_groups`, which this fold can
    // decide differently.
    if !changed && !is_planned {
      debug_assert!(namespace_extractions.is_empty());
      return;
    }

    for atom in atoms {
      // The modules of an atom share their bits.
      if atom
        .modules
        .first()
        .is_none_or(|&module_idx| index_splitting_info[module_idx].bits == atom.dependent_entries)
      {
        continue;
      }
      let share_count = atom.dependent_entries.bit_count();
      for module_idx in atom.modules {
        index_splitting_info[module_idx].bits = atom.dependent_entries.clone();
        index_splitting_info[module_idx].share_count = share_count;
      }
    }

    self.apply_dynamic_entry_namespace_extractions(
      chunk_graph,
      &namespace_extractions,
      used_symbol_refs_builder,
    );
  }

  /// Retries the rejected moves after the first pass. A rejected move can close a cycle only
  /// through an atom that has not moved yet, so a later move can make it acyclic. Each round first
  /// moves the rejected atoms with equal reduced bits together, then one by one, until a round
  /// moves nothing, and `rejected_moves` keeps the moves that are still rejected.
  /// See internal-docs/code-splitting/implementation.md#dynamic-already-loaded-analysis.
  fn retry_rejected_moves(
    atoms: &mut [ChunkAtom],
    reduced_chunk_graph: &mut ReducedChunkGraph<'_>,
    rejected_moves: &mut Vec<RejectedMove>,
    namespace_extractions: &mut FxHashSet<(ChunkIdx, ModuleIdx)>,
    chunk_graph: &ChunkGraph,
    dynamic_entry_merge_targets: &mut FxHashSet<ChunkIdx>,
  ) -> bool {
    let mut changed = false;
    while !rejected_moves.is_empty() {
      let mut groups: FxIndexMap<&BitSet, Vec<usize>> = FxIndexMap::default();
      for (idx, rejected_move) in rejected_moves.iter().enumerate() {
        groups.entry(&rejected_move.reduced).or_default().push(idx);
      }
      let mut moved = vec![false; rejected_moves.len()];
      for (bits, idxs) in groups {
        let atom_idxs = idxs.iter().map(|&idx| rejected_moves[idx].atom_idx).collect::<Vec<_>>();
        if atom_idxs.len() > 1 && reduced_chunk_graph.try_move_atoms(&atom_idxs, bits) {
          idxs.iter().for_each(|&idx| moved[idx] = true);
          continue;
        }
        // Last first: an atom that would run late against a later atom that has not moved yet can
        // move once that one has, so a chain of them moves in one round instead of one per round.
        for (&idx, &atom_idx) in idxs.iter().zip(&atom_idxs).rev() {
          moved[idx] = reduced_chunk_graph.try_move(atom_idx, bits);
        }
      }
      if !moved.contains(&true) {
        break;
      }
      changed = true;
      let mut moved = moved.into_iter();
      rejected_moves.retain(|rejected_move| {
        if !moved.next().unwrap_or_default() {
          return true;
        }
        atoms[rejected_move.atom_idx].dependent_entries = rejected_move.reduced.clone();
        rejected_move.action.record_namespace_extraction(namespace_extractions);
        rejected_move.action.record_dynamic_entry_merge_target(
          &rejected_move.reduced,
          chunk_graph,
          dynamic_entry_merge_targets,
        );
        false
      });
    }
    changed
  }

  fn can_use_reduced_dependent_entries(
    &self,
    atom: &ChunkAtom,
    original_dependent_entries: &BitSet,
    dependent_entries: &BitSet,
    chunk_graph: &ChunkGraph,
    dynamic_entry_modules_by_entry: &[Option<ModuleIdx>],
  ) -> ReducedEntriesAction {
    let bit_count = dependent_entries.bit_count();
    if bit_count != 1 {
      return ReducedEntriesAction::apply_if(bit_count > 1);
    }

    let Some(entry_bit) = dependent_entries.index_of_one().next() else {
      return ReducedEntriesAction::Avoid;
    };
    let entry_chunk_idx = ChunkIdx::from_raw(entry_bit);
    let Some(chunk) = chunk_graph.chunk_table.get(entry_chunk_idx) else {
      return ReducedEntriesAction::Avoid;
    };

    // See internal-docs/inline-common-chunks/design.md#keeping-shared-code-available-for-inlining.
    if self.prefers_inline_common_chunk(&atom.modules) {
      return ReducedEntriesAction::Avoid;
    }

    let can_merge_without_changing_entry_signature =
      self.can_merge_without_changing_entry_signature(chunk, &atom.modules);
    let is_runtime_only_atom = self.is_runtime_only_atom(atom);
    let removed_entries_are_dynamic_entry_modules = Self::removed_entries_are_dynamic_entry_modules(
      atom,
      original_dependent_entries,
      dependent_entries,
      dynamic_entry_modules_by_entry,
    );

    if can_merge_without_changing_entry_signature
      || is_runtime_only_atom
      || removed_entries_are_dynamic_entry_modules
    {
      return ReducedEntriesAction::Apply;
    }

    // If a chunk is a dynamic entry point, we may still inline into it by taking care of the namespace.
    if let ChunkKind::EntryPoint { meta, module: entry_module_idx, .. } = chunk.kind
      && meta == ChunkMeta::DynamicImported
    {
      if self.dynamic_entry_partial_usage_allows_plain_merge(entry_module_idx) {
        return ReducedEntriesAction::Apply;
      }
      if self.dynamic_entry_supports_namespace_extraction(entry_module_idx) {
        return ReducedEntriesAction::ApplyWithNamespaceExtraction {
          entry_chunk_idx,
          entry_module_idx,
        };
      }
      return ReducedEntriesAction::Avoid;
    }

    ReducedEntriesAction::apply_if(
      !chunk.is_async_entry()
        && !matches!(chunk.preserve_entry_signature, Some(PreserveEntrySignatures::Strict)),
    )
  }

  /// If all the used exports of the dynamic import are statically known and actual exports
  /// of the module, code will never observe the extra exports and we can avoid the extra
  /// indirection of exporting a synthetic namespace.
  pub(super) fn dynamic_entry_partial_usage_allows_plain_merge(
    &self,
    entry_module_idx: ModuleIdx,
  ) -> bool {
    let Some(DynamicImportExportsUsage::Partial(used)) =
      self.link_output.dynamic_import_exports_usage_map.get(&entry_module_idx)
    else {
      return false;
    };
    let resolved_exports = &self.link_output.metas[entry_module_idx].resolved_exports;
    used.iter().all(|name| resolved_exports.contains_key(name))
  }

  /// Whether `import()` of this dynamic entry can be preserved by exporting the
  /// entry's namespace object from its chunk and rewriting every dynamic importer to
  /// `.then((n) => n.<ns>)` (see `rewrite_dynamic_import_for_merged_entry`).
  pub(super) fn dynamic_entry_supports_namespace_extraction(
    &self,
    entry_module_idx: ModuleIdx,
  ) -> bool {
    if self.link_output.module_table[entry_module_idx].as_normal().is_none() {
      return false;
    }

    // `import()` assimilates a namespace that carries a callable `then`. The extraction callback
    // would then get whatever that `then` returns, not the namespace. Only the export name can do
    // this. A local symbol named `then` that leaves under an alias is harmless, because the alias
    // is what lands in the namespace.
    //
    // No other export name can become `then`. The minified generator skips it, and
    // `ConflictResolver` reserves it up front. So an internal export named `then` deconflicts to
    // `then$1`. See `THENABLE_HAZARD_EXPORT_NAME` in compute_cross_chunk_links.rs.
    if self.link_output.metas[entry_module_idx]
      .resolved_exports
      .keys()
      .any(|name| name.as_str() == "then")
    {
      return false;
    }

    // If the entry has dynamic exports through `export * from`, it _might_
    // have a `then` export.
    !self.link_output.metas[entry_module_idx].has_dynamic_exports
  }

  /// Generates a definition for a fake module namespace for the inlined module, which is then
  /// exported. Dynamic importers of this atom from this chunk can then do `.then((n) => n.<ns>)`
  /// to get that namespace.
  pub(super) fn apply_dynamic_entry_namespace_extractions<'a>(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    namespace_extractions: impl IntoIterator<Item = &'a (ChunkIdx, ModuleIdx)> + Copy,
    used_symbol_refs_builder: &mut UsedSymbolRefsBuilder,
  ) {
    if namespace_extractions.into_iter().next().is_none() {
      return;
    }

    for &(_, entry_module_idx) in namespace_extractions {
      self.narrow_namespace_stmt_to_used_symbols(entry_module_idx, used_symbol_refs_builder);
    }

    self.replay_link_stage_inclusion(used_symbol_refs_builder, |context| {
      Self::include_dynamic_entry_namespace_extractions(context, chunk_graph, namespace_extractions)
    });
  }

  /// When a namespace needs `__exportAll`, the chunk gets the helper flag. The flag makes the chunk
  /// a runtime consumer, so runtime placement needs no other record of the chunk.
  pub(super) fn include_dynamic_entry_namespace_extractions<'a>(
    context: &mut IncludeContext<'_>,
    chunk_graph: &mut ChunkGraph,
    namespace_extractions: impl IntoIterator<Item = &'a (ChunkIdx, ModuleIdx)>,
  ) -> bool {
    let mut needs_export_all_helper = false;
    for &(entry_chunk_idx, entry_module_idx) in namespace_extractions {
      chunk_graph
        .common_chunk_exported_facade_chunk_namespace
        .entry(entry_chunk_idx)
        .or_default()
        .insert(entry_module_idx);

      if include_simulated_facade_namespace(context, entry_module_idx) {
        chunk_graph.chunk_table[entry_chunk_idx]
          .depended_runtime_helper
          .insert(RuntimeHelper::ExportAll);
        needs_export_all_helper = true;
      }
    }
    needs_export_all_helper
  }

  /// Drops the rejected moves that would merge an atom holding a dynamic entry module into an entry
  /// chunk at the cost of a facade file, when inline common chunks could keep the atom as a record
  /// instead. See internal-docs/inline-common-chunks/design.md#chunks-an-import-loads.
  fn keep_inlinable_dynamic_entry_atoms_shared(
    &self,
    rejected_moves: &mut Vec<RejectedMove>,
    atoms: &[ChunkAtom],
    module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
    dynamic_entry_modules_by_entry: &[Option<ModuleIdx>],
  ) {
    let candidates = rejected_moves
      .iter()
      .filter(|rejected_move| {
        rejected_move.reduced.bit_count() == 1
          && self.prefers_inline_with_dynamic_entries(&atoms[rejected_move.atom_idx].modules)
      })
      .map(|rejected_move| rejected_move.atom_idx)
      .collect::<FxHashSet<_>>();
    if candidates.is_empty() {
      return;
    }
    let importer_atoms = self.live_importer_atoms(atoms, module_to_atom_idx);
    let targets_dynamic_entry = |reduced: &BitSet| {
      reduced.index_of_one().next().is_some_and(|entry_bit| {
        dynamic_entry_modules_by_entry.get(entry_bit as usize).copied().flatten().is_some()
      })
    };
    let mut pending_moves = rejected_moves
      .iter()
      .map(|rejected_move| (rejected_move.atom_idx, rejected_move.reduced.clone()))
      .collect::<FxHashMap<_, _>>();
    // Dropping a move can leave another move's importer outside, so repeat until nothing changes.
    loop {
      let dropped = rejected_moves
        .iter()
        .filter(|rejected_move| {
          candidates.contains(&rejected_move.atom_idx)
            && pending_moves.contains_key(&rejected_move.atom_idx)
            && (targets_dynamic_entry(&rejected_move.reduced)
              || Self::imported_from_outside_entry_chunk(
                atoms,
                &importer_atoms,
                &pending_moves,
                rejected_move.atom_idx,
                &rejected_move.reduced,
              ))
        })
        .map(|rejected_move| rejected_move.atom_idx)
        .collect::<Vec<_>>();
      if dropped.is_empty() {
        break;
      }
      for atom_idx in dropped {
        pending_moves.remove(&atom_idx);
      }
    }
    // An entry chunk that another chunk still imports is a facade anyway, so the moves into it go
    // ahead.
    let mut facade_entries = FxHashMap::default();
    rejected_moves.retain(|rejected_move| {
      let reduced = &rejected_move.reduced;
      pending_moves.contains_key(&rejected_move.atom_idx)
        || (!targets_dynamic_entry(reduced)
          && *facade_entries.entry(reduced.clone()).or_insert_with(|| {
            (0..atoms.len()).any(|idx| {
              Self::ends_in_entry_chunk(atoms, &pending_moves, idx, reduced)
                && Self::imported_from_outside_entry_chunk(
                  atoms,
                  &importer_atoms,
                  &pending_moves,
                  idx,
                  reduced,
                )
            })
          }))
    });
  }

  /// Whether the atom ends in the chunk of `reduced`'s single entry: it has those bits, or
  /// `pending_moves` moves it there.
  fn ends_in_entry_chunk(
    atoms: &[ChunkAtom],
    pending_moves: &FxHashMap<usize, BitSet>,
    atom_idx: usize,
    reduced: &BitSet,
  ) -> bool {
    atoms[atom_idx].dependent_entries == *reduced || pending_moves.get(&atom_idx) == Some(reduced)
  }

  /// Whether another atom that does not end in the chunk of `reduced`'s single entry loads the atom.
  fn imported_from_outside_entry_chunk(
    atoms: &[ChunkAtom],
    importer_atoms: &[FxHashSet<usize>],
    pending_moves: &FxHashMap<usize, BitSet>,
    atom_idx: usize,
    reduced: &BitSet,
  ) -> bool {
    importer_atoms[atom_idx].iter().any(|&importer_atom_idx| {
      !Self::ends_in_entry_chunk(atoms, pending_moves, importer_atom_idx, reduced)
    })
  }

  /// The other atoms that load each atom through an import that tree shaking keeps. An `import()`
  /// of an entry module runs that entry, so it does not split the entry's chunk and is left out.
  fn live_importer_atoms(
    &self,
    atoms: &[ChunkAtom],
    module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
  ) -> Vec<FxHashSet<usize>> {
    let mut importer_atoms = vec![FxHashSet::default(); atoms.len()];
    let mut static_importees = vec![];
    for (atom_idx, atom) in atoms.iter().enumerate() {
      for &module_idx in &atom.modules {
        let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
          continue;
        };
        let meta = &self.link_output.metas[module_idx];
        static_importees.clear();
        self.push_kept_static_importees(module_idx, &mut static_importees);
        let dynamic_importees = module.import_records.iter().filter_map(|rec| {
          let info = rec.dynamic_import_expr_info.as_deref()?;
          let importee_idx = rec.resolved_module?;
          (rec.kind == ImportKind::DynamicImport
            && !rec.meta.contains(ImportRecordMeta::DeadDynamicImport)
            && meta.stmt_info_included.has_bit(info.stmt_info_idx)
            && !self.link_output.entries.get(&importee_idx).is_some_and(|entry_points| {
              entry_points.iter().any(|entry| !entry.kind.is_dynamic_import())
            }))
          .then_some(importee_idx)
        });
        for importee_idx in static_importees.iter().copied().chain(dynamic_importees) {
          if let Some(importee_atom_idx) = module_to_atom_idx[importee_idx]
            && importee_atom_idx != atom_idx
          {
            importer_atoms[importee_atom_idx].insert(atom_idx);
          }
        }
      }
    }
    importer_atoms
  }

  fn is_runtime_only_atom(&self, atom: &ChunkAtom) -> bool {
    atom.modules.len() == 1 && atom.modules[0] == self.link_output.runtime.id()
  }

  fn removed_entries_are_dynamic_entry_modules(
    atom: &ChunkAtom,
    original_dependent_entries: &BitSet,
    dependent_entries: &BitSet,
    dynamic_entry_modules_by_entry: &[Option<ModuleIdx>],
  ) -> bool {
    let mut has_removed_dynamic_entry = false;
    for removed_entry_idx in
      original_dependent_entries.index_of_one().filter(|idx| !dependent_entries.has_bit(*idx))
    {
      let Some(dynamic_entry_module_idx) =
        dynamic_entry_modules_by_entry.get(removed_entry_idx as usize).copied().flatten()
      else {
        return false;
      };
      has_removed_dynamic_entry = true;
      if !atom.modules.contains(&dynamic_entry_module_idx) {
        return false;
      }
    }
    has_removed_dynamic_entry
  }

  fn compute_module_to_atom_idx(&self, atoms: &[ChunkAtom]) -> IndexVec<ModuleIdx, Option<usize>> {
    let mut module_to_atom_idx = index_vec![None; self.link_output.module_table.modules.len()];
    for (atom_idx, atom) in atoms.iter().enumerate() {
      for &module_idx in &atom.modules {
        module_to_atom_idx[module_idx] = Some(atom_idx);
      }
    }
    module_to_atom_idx
  }

  /// The entry module behind each entry bit, in the bit order `determine_reachable_modules_for_entry`
  /// assigns (`link_output.entries` flattened, one bit per entry point).
  fn flattened_entry_modules(&self) -> Vec<ModuleIdx> {
    self
      .link_output
      .entries
      .iter()
      .flat_map(|(&idx, entries)| std::iter::repeat_n(idx, entries.len()))
      .collect()
  }

  // See internal-docs/code-splitting/implementation.md#dynamic-already-loaded-analysis.
  //
  // The two graphs serve the pass's two consumers, whose safe approximations point in opposite
  // directions. `reachability` must only contain edges the emitted chunks really have: its
  // entry-export service edges are liveness-gated and attached only when the entry module is
  // hosted by its own entry chunk, because emission hangs those imports on the entry (facade)
  // chunk, not on whichever shared chunk hosts the module. `cycle` must contain every edge the
  // emitted chunks might have: its service edges are attached to the hosting atom regardless,
  // with no liveness gate — `used_symbol_refs_builder` still grows after this pass
  // (namespace-extraction and facade-elimination replays), so an export dead here can be live at
  // emission.
  //
  // Hosting-atom attribution over-approximates rather than misses only because of the facade edges
  // `ReducedChunkGraph` adds: the facade depends on the host, which is where
  // these edges land, so anything emission hangs on the facade stays reachable as facade -> host ->
  // target. Before rolldown#10734 this rested on facades having zero static in-degree, which a
  // fold moving an atom into a facade broke — re-derive it before attributing them elsewhere.
  //
  // The price of the ungated edges is that a dead entry re-export can conservatively veto a fold
  // that would have been acyclic — a missed optimization, accepted over trusting a liveness
  // snapshot the replays may outgrow. The liveness-growth immunity is scoped to service edges:
  // the base prediction's ambiguous branch (`referenced_symbol_owners`) still reads decision-time
  // statement inclusion, a narrower pre-existing skew the replays can also outgrow.
  /// The cycles of the fold's cycle graph before any move, as module-level edges, for the
  /// `IneffectiveChunkOptimization` warning. The graph has no group nodes, so each node is still one
  /// atom. An edge that only an entry's re-export creates comes first in its cycle, since breaking
  /// it is the usual fix.
  fn initial_fold_graph_cycles(
    &self,
    graph: &ReducedChunkGraph<'_>,
    atoms: &[ChunkAtom],
    module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
    flattened_entry_modules: &[ModuleIdx],
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) -> Vec<Vec<ChunkCycleEdge>> {
    const MAX_EDGES_PER_CYCLE: usize = 8;
    let id = |module_idx: ModuleIdx| self.link_output.module_table[module_idx].id().to_string();
    let first_module = |atom_idx: usize| atoms[atom_idx].modules.first().copied();
    graph
      .cyclic_components()
      .into_iter()
      .map(|component| {
        let members: FxHashSet<usize> = component.iter().copied().collect();
        let mut edges = vec![];
        for &from in &component {
          for to in graph.node_dependencies(from).filter(|to| members.contains(to)) {
            if let Some(entry_bit) = graph.facade_entry_bit_of_edge(from, to) {
              if let (Some(&entry), Some(host)) =
                (flattened_entry_modules.get(entry_bit), first_module(to))
              {
                edges.push(ChunkCycleEdge {
                  importer: id(entry),
                  imported: id(host),
                  kind: ChunkCycleEdgeKind::Import,
                });
              }
              continue;
            }
            let edge = self
              .atom_cycle_edge(&atoms[from], to, module_to_atom_idx, used_symbol_refs_builder)
              .or_else(|| {
                Some(ChunkCycleEdge {
                  importer: id(first_module(from)?),
                  imported: id(first_module(to)?),
                  kind: ChunkCycleEdgeKind::Import,
                })
              });
            edges.extend(edge);
          }
        }
        edges.sort_by_key(|edge| edge.kind);
        edges.truncate(MAX_EDGES_PER_CYCLE);
        edges
      })
      .collect()
  }

  /// Whether `module_idx` has a static import record of its own, other than a re-export
  /// (`export * from`, `export { x } from`, `export * as ns from`), that resolves to `target`.
  /// The runtime module counts as one: its helpers are imported without an import record.
  fn imports_directly(&self, module_idx: ModuleIdx, target: ModuleIdx) -> bool {
    if target == self.link_output.runtime.id() {
      return true;
    }
    let reexport = ImportRecordMeta::IsExportStar | ImportRecordMeta::IsReExportOnly;
    self.link_output.module_table[module_idx].as_normal().is_some_and(|module| {
      module.import_records.iter().any(|rec| {
        rec.kind != ImportKind::DynamicImport
          && rec.resolved_module == Some(target)
          && !rec.meta.intersects(reexport)
      })
    })
  }

  /// A module-level reason for the cycle-graph edge from `from` to the atom `to_atom`: a direct
  /// import if one exists (then no re-export can break the edge), else a predicted import that a
  /// re-export creates, else an entry re-export that only the cycle graph counts.
  fn atom_cycle_edge(
    &self,
    from: &ChunkAtom,
    to_atom: usize,
    module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) -> Option<ChunkCycleEdge> {
    let id = |module_idx: ModuleIdx| self.link_output.module_table[module_idx].id().to_string();
    let in_target = |module_idx: &ModuleIdx| module_to_atom_idx[*module_idx] == Some(to_atom);
    // Mirrors `compute_atom_dependencies`, which builds the cycle graph.
    let strict_execution_order = self.options.is_strict_execution_order_enabled();
    let mut reexport = None;
    for &module_idx in &from.modules {
      let imports = if strict_execution_order {
        self.link_output.metas[module_idx].dependencies.iter().copied().collect::<Vec<_>>()
      } else {
        self.predicted_static_import_targets(module_idx)
      };
      for target in imports.into_iter().filter(|m| in_target(m)) {
        if self.imports_directly(module_idx, target) {
          return Some(ChunkCycleEdge {
            importer: id(module_idx),
            imported: id(target),
            kind: ChunkCycleEdgeKind::Import,
          });
        }
        reexport.get_or_insert((module_idx, target));
      }
    }
    if let Some((module_idx, target)) = reexport {
      return Some(ChunkCycleEdge {
        importer: id(module_idx),
        imported: id(target),
        kind: ChunkCycleEdgeKind::Reexport,
      });
    }
    if strict_execution_order {
      return None;
    }
    for &module_idx in &from.modules {
      let mut targets = vec![];
      self.entry_export_service_targets(
        module_idx,
        used_symbol_refs_builder.view(),
        true,
        &mut targets,
      );
      if let Some(target) = targets.into_iter().find(|m| in_target(m)) {
        let live = {
          let mut live_targets = vec![];
          self.entry_export_service_targets(
            module_idx,
            used_symbol_refs_builder.view(),
            false,
            &mut live_targets,
          );
          live_targets.contains(&target)
        };
        return Some(ChunkCycleEdge {
          importer: id(module_idx),
          imported: id(target),
          kind: if live {
            ChunkCycleEdgeKind::Reexport
          } else {
            ChunkCycleEdgeKind::UnusedReexport
          },
        });
      }
    }
    None
  }

  fn compute_atom_dependencies(
    &self,
    atoms: &[ChunkAtom],
    module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
    flattened_entry_modules: &[ModuleIdx],
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) -> AtomDependencyGraphs {
    let (reachability, cycle) = atoms
      .par_iter()
      .enumerate()
      .map(|(atom_idx, atom)| {
        self.atom_dependencies_of(
          atom_idx,
          atom,
          module_to_atom_idx,
          flattened_entry_modules,
          used_symbol_refs_builder,
        )
      })
      .unzip();
    AtomDependencyGraphs { reachability, cycle }
  }

  /// The `reachability` and `cycle` edges of one atom. See `compute_atom_dependencies`.
  fn atom_dependencies_of(
    &self,
    atom_idx: usize,
    atom: &ChunkAtom,
    module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
    flattened_entry_modules: &[ModuleIdx],
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) -> (Vec<usize>, Vec<usize>) {
    let strict_execution_order = self.options.is_strict_execution_order_enabled();
    let mut reachability_deps = FxHashSet::default();
    let mut cycle_deps = FxHashSet::default();
    let add = |dep_module_idx: ModuleIdx, dependencies: &mut FxHashSet<usize>| {
      if let Some(dep_atom_idx) = module_to_atom_idx[dep_module_idx]
        && dep_atom_idx != atom_idx
      {
        dependencies.insert(dep_atom_idx);
      }
    };
    for &module_idx in &atom.modules {
      if strict_execution_order {
        // Strict lowering can turn linked import records back into `init_*` imports.
        for &dep_module_idx in &self.link_output.metas[module_idx].dependencies {
          add(dep_module_idx, &mut reachability_deps);
          add(dep_module_idx, &mut cycle_deps);
        }
        continue;
      }
      for dep_module_idx in self.predicted_static_import_targets(module_idx) {
        add(dep_module_idx, &mut reachability_deps);
        add(dep_module_idx, &mut cycle_deps);
      }

      let mut service_targets = vec![];
      self.entry_export_service_targets(
        module_idx,
        used_symbol_refs_builder.view(),
        true,
        &mut service_targets,
      );
      for dep_module_idx in service_targets {
        add(dep_module_idx, &mut cycle_deps);
      }

      let entry_hosted_by_own_chunk = atom.dependent_entries.bit_count() == 1
        && atom.dependent_entries.index_of_one().next().is_some_and(|entry_bit| {
          flattened_entry_modules.get(entry_bit as usize) == Some(&module_idx)
        });
      if entry_hosted_by_own_chunk {
        let mut service_targets = vec![];
        self.entry_export_service_targets(
          module_idx,
          used_symbol_refs_builder.view(),
          false,
          &mut service_targets,
        );
        for dep_module_idx in service_targets {
          add(dep_module_idx, &mut reachability_deps);
        }
      }
    }
    (reachability_deps.into_iter().collect(), cycle_deps.into_iter().collect())
  }

  /// Returns the targets that `compute_cross_chunk_links` will import for this module. Transitive
  /// side-effect dependencies behind a `sideEffects: false` barrel are retained only when an
  /// included symbol reference also requires them.
  pub(super) fn predicted_static_import_targets(&self, module_idx: ModuleIdx) -> Vec<ModuleIdx> {
    let meta = &self.link_output.metas[module_idx];
    let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
      return meta.load_dependencies.iter().copied().collect();
    };

    // A side-effectful runtime dependency has no import record.
    let side_effectful_runtime_idx =
      meta.has_side_effectful_runtime_dep.then(|| self.link_output.runtime.id());

    let direct_record_targets: FxHashSet<ModuleIdx> = module
      .import_records
      .iter()
      .filter(|rec| rec.kind != ImportKind::DynamicImport)
      .filter_map(|rec| rec.resolved_module)
      .collect();

    let mut ambiguous = vec![];
    let mut targets = Vec::with_capacity(meta.load_dependencies.len());
    for &dep_module_idx in &meta.load_dependencies {
      if !self.link_output.module_table[dep_module_idx].side_effects().has_side_effects()
        || side_effectful_runtime_idx == Some(dep_module_idx)
        || direct_record_targets.contains(&dep_module_idx)
      {
        targets.push(dep_module_idx);
      } else {
        ambiguous.push(dep_module_idx);
      }
    }
    if !ambiguous.is_empty() {
      let symbol_owners = self.referenced_symbol_owners(module_idx);
      targets.extend(ambiguous.into_iter().filter(|dep_idx| symbol_owners.contains(dep_idx)));
    }
    targets
  }

  /// An entry chunk imports the canonical symbol of every live resolved export it serves
  /// (`register_entry_export_depended_symbols`), even when no included statement of the entry
  /// references it — a re-export the entry never uses still becomes a real import of the owner's
  /// chunk. These targets supplement `load_dependencies` using the same export candidates as registration.
  ///
  /// With `assume_all_live: false` the liveness gate mirrors emission exactly: a dead export
  /// produces no import. `assume_all_live: true` skips the gate for consumers that need a stable
  /// over-approximation — `used_symbol_refs_builder` keeps growing after the fold's decisions, so a
  /// dead-here export can still emit an import later.
  pub(super) fn entry_export_service_targets(
    &self,
    module_idx: ModuleIdx,
    used_symbol_refs_view: UsedSymbolRefsView<'_>,
    assume_all_live: bool,
    targets: &mut Vec<ModuleIdx>,
  ) {
    if !self.link_output.entries.contains_key(&module_idx) {
      return;
    }
    if !self.entry_can_export_bindings(module_idx) {
      return;
    }
    let meta = &self.link_output.metas[module_idx];
    let symbol_db = &self.link_output.symbol_db;
    let mut verdicts = FxHashMap::default();
    for (_, resolved_export) in self.entry_exports_requiring_bindings(module_idx) {
      let served = symbol_db.canonical_ref_resolving_namespace(resolved_export.symbol_ref);
      if !self.entry_export_needs_service(module_idx, served.owner, &mut verdicts) {
        continue;
      }
      let is_live = assume_all_live
        || if let Some(owner) = self.link_output.module_table[served.owner].as_normal()
          && owner.namespace_object_ref == served
        {
          self.link_output.metas[served.owner].namespace_included
        } else {
          used_symbol_refs_view.contains(&served)
        };
      if is_live {
        targets.push(served.owner);
      }
    }
    // An unwrapped entry re-exporting a wrapped ESM module also imports its `init_*` wrapper.
    for init in collect_entry_reexported_wrapper_inits(
      module_idx,
      meta,
      &self.link_output.metas,
      &self.link_output.module_table.modules,
      symbol_db,
      None,
    ) {
      if self.entry_export_needs_service(module_idx, init.owner, &mut verdicts)
        && (assume_all_live || used_symbol_refs_view.contains(&init.wrapper_ref))
      {
        targets.push(init.wrapper_ref.owner);
      }
    }
  }

  pub(super) fn entry_preserves_signature(&self, entry: ModuleIdx) -> bool {
    self.options.preserve_modules
      || !self.link_output.module_table[entry].as_normal().unwrap().dynamic_importers.is_empty()
      || !matches!(
        normalize_preserve_entry_signature(
          &self.link_output.overrode_preserve_entry_signature_map,
          self.options,
          entry,
        ),
        PreserveEntrySignatures::False
      )
  }

  /// Whether the entry chunk must import `owner`, the module behind one of its exports.
  /// With a dropped signature, an import is needed only when `owner` or a static dependency has
  /// side effects. The walk skips the statements in `sideEffects: false` modules and reads
  /// statement flags because `Analyzed` verdicts also count dynamic imports.
  /// `verdicts` caches each owner's result and marks every module visited by a side-effect-free
  /// walk as `false`.
  pub(super) fn entry_export_needs_service(
    &self,
    entry: ModuleIdx,
    owner: ModuleIdx,
    verdicts: &mut FxHashMap<ModuleIdx, bool>,
  ) -> bool {
    if self.entry_preserves_signature(entry) {
      return true;
    }
    let mut pending = vec![owner];
    let mut visited = FxHashSet::default();
    while let Some(idx) = pending.pop() {
      let known = verdicts.get(&idx).copied();
      if known == Some(false) || !visited.insert(idx) {
        continue;
      }
      let module = &self.link_output.module_table[idx];
      if known == Some(true)
        || match module.side_effects() {
          DeterminedSideEffects::Analyzed(_) => {
            self.link_output.stmt_infos[idx].iter().any(|stmt| {
              !stmt.force_tree_shaking && stmt.eval_flags.contains(StmtEvalFlags::UnknownSideEffect)
            })
          }
          side_effects => side_effects.has_side_effects(),
        }
      {
        verdicts.insert(owner, true);
        return true;
      }
      pending.extend(
        module
          .import_records()
          .iter()
          .filter(|rec| rec.kind == ImportKind::Import)
          .filter_map(|rec| rec.resolved_module),
      );
    }
    verdicts.extend(visited.into_iter().map(|idx| (idx, false)));
    false
  }

  pub(super) fn referenced_symbol_owners(&self, module_idx: ModuleIdx) -> FxHashSet<ModuleIdx> {
    let meta = &self.link_output.metas[module_idx];
    let mut owners = FxHashSet::default();
    let note = |symbol_ref: SymbolRef, owners: &mut FxHashSet<ModuleIdx>| {
      let canonical_ref = self.link_output.symbol_db.canonical_ref_for(symbol_ref);
      owners.insert(canonical_ref.owner);
      if let Some(ns) = &self.link_output.symbol_db.get(canonical_ref).namespace_alias {
        owners.insert(ns.namespace_ref.owner);
      }
    };
    for (symbol_ref, _) in &meta.referenced_symbols_by_entry_point_chunk {
      note(*symbol_ref, &mut owners);
    }
    for (stmt_idx, stmt_info) in self.link_output.stmt_infos[module_idx].iter_enumerated() {
      if !meta.stmt_info_included.has_bit(stmt_idx) {
        continue;
      }
      for reference_ref in &stmt_info.referenced_symbols {
        match reference_ref {
          SymbolOrMemberExprRef::Symbol(symbol_ref) => note(*symbol_ref, &mut owners),
          SymbolOrMemberExprRef::MemberExpr(member_expr) => {
            if let Some(symbol_ref) =
              member_expr.represent_symbol_ref(&meta.resolved_member_expr_refs)
            {
              note(symbol_ref, &mut owners);
            }
          }
        }
      }
    }
    owners
  }

  fn analyze_dynamic_entries(
    &self,
    index_splitting_info: &IndexSplittingInfo,
    entries_len: u32,
  ) -> DynamicEntryAnalysis {
    let entries_count = entries_len as usize;
    let mut dynamic_entry_indices = vec![];
    let mut dynamic_entry_modules_by_entry = vec![None; entries_count];
    let mut dynamic_imports_by_entry = vec![BitSet::new(entries_len); entries_count];
    let mut dynamically_dependent_entries_by_dynamic_entry =
      vec![BitSet::new(entries_len); entries_count];

    for (dynamic_entry_idx, (dynamic_entry_module_idx, entry_point)) in self
      .link_output
      .entries
      .iter()
      .flat_map(|(&idx, entries)| entries.iter().map(move |entry| (idx, entry)))
      .enumerate()
    {
      if !entry_point.kind.is_dynamic_import() {
        continue;
      }

      dynamic_entry_indices.push(dynamic_entry_idx);
      dynamic_entry_modules_by_entry[dynamic_entry_idx] = Some(dynamic_entry_module_idx);
      let dynamic_entry_bit: u32 =
        dynamic_entry_idx.try_into().expect("Too many entries, u32 overflowed.");

      for (importer_idx, stmt_info_idx, _node_id, import_record_idx) in
        &entry_point.related_stmt_infos
      {
        if !self.is_included_dynamic_import_record(
          *importer_idx,
          *stmt_info_idx,
          *import_record_idx,
          dynamic_entry_module_idx,
        ) {
          continue;
        }

        for importer_entry_idx in index_splitting_info[*importer_idx].bits.index_of_one() {
          dynamically_dependent_entries_by_dynamic_entry[dynamic_entry_idx]
            .set_bit(importer_entry_idx);
          dynamic_imports_by_entry[importer_entry_idx as usize].set_bit(dynamic_entry_bit);
        }
      }
    }

    DynamicEntryAnalysis {
      dynamic_entry_indices,
      dynamic_entry_modules_by_entry,
      dynamic_imports_by_entry,
      dynamically_dependent_entries_by_dynamic_entry,
    }
  }

  pub(super) fn is_included_dynamic_import_record(
    &self,
    importer_idx: ModuleIdx,
    stmt_info_idx: StmtInfoIdx,
    import_record_idx: ImportRecordIdx,
    dynamic_entry_module_idx: ModuleIdx,
  ) -> bool {
    if !self.link_output.metas[importer_idx].stmt_info_included.has_bit(stmt_info_idx) {
      return false;
    }

    let Some(importer) = self.link_output.module_table[importer_idx].as_normal() else {
      return false;
    };
    let Some(import_record) = importer.import_records.get(import_record_idx) else {
      return false;
    };

    import_record.kind == ImportKind::DynamicImport
      && import_record.resolved_module == Some(dynamic_entry_module_idx)
      && !import_record.meta.contains(ImportRecordMeta::DeadDynamicImport)
  }

  fn group_modules_by_dependent_entries(
    &self,
    index_splitting_info: &IndexSplittingInfo,
  ) -> Vec<ChunkAtom> {
    let mut atoms = vec![];
    let mut bits_to_atom_idx = FxHashMap::default();
    for module_idx in &self.link_output.sorted_modules {
      let Some(normal_module) = self.link_output.module_table[*module_idx].as_normal() else {
        continue;
      };
      if !self.link_output.metas[normal_module.idx].is_included {
        continue;
      }

      let bits = &index_splitting_info[normal_module.idx].bits;
      if bits.is_empty() {
        continue;
      }

      let atom_idx = match bits_to_atom_idx.entry(bits.clone()) {
        std::collections::hash_map::Entry::Occupied(occupied) => *occupied.get(),
        std::collections::hash_map::Entry::Vacant(vacant) => {
          let atom_idx = atoms.len();
          atoms.push(ChunkAtom {
            modules: vec![],
            dependent_entries: bits.clone(),
            manual_group: None,
          });
          *vacant.insert(atom_idx)
        }
      };
      atoms[atom_idx].modules.push(normal_module.idx);
    }
    atoms
  }

  /// The atoms, their cycle graph and their reduced bits, as the fold computes them before its
  /// moves. `None` when the fold has nothing to do.
  fn prepare_fold(
    &self,
    index_splitting_info: &IndexSplittingInfo,
    entries_len: u32,
    flattened_entry_modules: &[ModuleIdx],
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) -> Option<PreparedFold> {
    let mut analysis = self.analyze_dynamic_entries(index_splitting_info, entries_len);
    if analysis.dynamic_entry_indices.is_empty() {
      return None;
    }
    let atoms = self.group_modules_by_dependent_entries(index_splitting_info);
    if atoms.is_empty() {
      return None;
    }
    let module_to_atom_idx = self.compute_module_to_atom_idx(&atoms);
    let AtomDependencyGraphs { reachability, cycle } = self.compute_atom_dependencies(
      &atoms,
      &module_to_atom_idx,
      flattened_entry_modules,
      used_symbol_refs_builder,
    );
    let dynamic_entry_modules_by_entry =
      std::mem::take(&mut analysis.dynamic_entry_modules_by_entry);
    let static_dependency_atoms_by_entry = self.compute_static_dependency_atoms_by_entry(
      entries_len as usize,
      &atoms,
      &reachability,
      &module_to_atom_idx,
    );
    let already_loaded_atoms_by_entry = Self::compute_already_loaded_atoms_by_entry(
      &static_dependency_atoms_by_entry,
      analysis.dynamically_dependent_entries_by_dynamic_entry,
      &analysis.dynamic_imports_by_entry,
      &analysis.dynamic_entry_indices,
      atoms.len(),
    );
    let reduced_bits_by_atom = Self::reduced_bits_by_atom(&atoms, &already_loaded_atoms_by_entry);
    // Strict execution order keeps the order through its wrappers.
    let order = (!self.options.is_strict_execution_order_enabled()).then(|| FoldOrderContext {
      certain_dependencies: reachability,
      already_loaded_atoms_by_entry,
      order_sensitive: self.order_sensitive_modules(),
    });
    Some(PreparedFold {
      atoms,
      module_to_atom_idx,
      atom_dependencies: cycle,
      reduced_bits_by_atom,
      dynamic_entry_modules_by_entry,
      order,
    })
  }

  fn atom_order_inputs(&self, atoms: &[ChunkAtom], order: &FoldOrderContext) -> AtomOrderInputs {
    let modules: Vec<Vec<ModuleIdx>> = atoms.iter().map(|atom| atom.modules.clone()).collect();
    let order_sensitive = modules
      .iter()
      .map(|modules| {
        modules.iter().copied().filter(|&module_idx| order.order_sensitive[module_idx]).collect()
      })
      .collect();
    let externals = modules
      .iter()
      .map(|modules| {
        imported_order_sensitive_externals(
          modules,
          &self.link_output.module_table,
          &order.order_sensitive,
        )
      })
      .collect();
    AtomOrderInputs { modules, order_sensitive, externals }
  }

  fn check_fold_execution_order<'a>(
    &'a self,
    reduced_chunk_graph: &mut ReducedChunkGraph<'a>,
    order: &'a FoldOrderContext,
    inputs: &'a AtomOrderInputs,
    module_to_atom_idx: &'a IndexVec<ModuleIdx, Option<usize>>,
    flattened_entry_modules: &'a [ModuleIdx],
  ) {
    reduced_chunk_graph.check_execution_order(
      AtomExecutionOrders {
        certain_dependencies: &order.certain_dependencies,
        modules: &inputs.modules,
        order_sensitive: &inputs.order_sensitive,
        externals: &inputs.externals,
        module_to_atom_idx,
        module_table: &self.link_output.module_table,
      },
      EntryOrders::new(
        &self.link_output.module_table,
        flattened_entry_modules,
        &order.order_sensitive,
        module_to_atom_idx,
        &inputs.modules,
        &order.already_loaded_atoms_by_entry,
      ),
    );
  }

  /// Runs the fold as it runs when the manual groups are decided after it, so that the groups can
  /// be planned on the bits it gives, and writes those bits. With groups, the fold retries no move,
  /// so one pass in module order gives the same moves. `optimize_dynamic_entry_bits` then folds
  /// against the planned group chunks, starting from what this computed.
  pub(super) fn fold_without_groups(
    &self,
    index_splitting_info: &mut IndexSplittingInfo,
    chunk_graph: &ChunkGraph,
    entries_len: u32,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) -> Option<FoldWithoutGroups> {
    let flattened_entry_modules = self.flattened_entry_modules();
    let mut prepared = self.prepare_fold(
      index_splitting_info,
      entries_len,
      &flattened_entry_modules,
      used_symbol_refs_builder,
    )?;
    let host_atom_by_entry_bit: Vec<Option<usize>> = flattened_entry_modules
      .iter()
      .map(|&module_idx| prepared.module_to_atom_idx[module_idx])
      .collect();
    let mut reduced_chunk_graph = ReducedChunkGraph::new(
      prepared.atoms.iter().map(|atom| &atom.dependent_entries),
      &prepared.atom_dependencies,
      &host_atom_by_entry_bit,
      &[],
    );
    let atom_order_inputs =
      prepared.order.as_ref().map(|order| self.atom_order_inputs(&prepared.atoms, order));
    if let (Some(order), Some(inputs)) = (&prepared.order, &atom_order_inputs) {
      self.check_fold_execution_order(
        &mut reduced_chunk_graph,
        order,
        inputs,
        &prepared.module_to_atom_idx,
        &flattened_entry_modules,
      );
    }
    let mut moved = vec![false; prepared.atoms.len()];
    for (atom_idx, atom) in prepared.atoms.iter().enumerate() {
      let Some(reduced) = &prepared.reduced_bits_by_atom[atom_idx] else {
        continue;
      };
      let action = self.can_use_reduced_dependent_entries(
        atom,
        &atom.dependent_entries,
        reduced,
        chunk_graph,
        &prepared.dynamic_entry_modules_by_entry,
      );
      if matches!(action, ReducedEntriesAction::Avoid) {
        prepared.reduced_bits_by_atom[atom_idx] = None;
        continue;
      }
      if reduced_chunk_graph.try_move(atom_idx, reduced) {
        moved[atom_idx] = true;
        let share_count = reduced.bit_count();
        for &module_idx in &atom.modules {
          index_splitting_info[module_idx].bits = reduced.clone();
          index_splitting_info[module_idx].share_count = share_count;
        }
      }
    }
    // As in `optimize_dynamic_entry_bits`: a graph that still has a cycle is the graph the pass
    // started with.
    let initial_cycles =
      if reduced_chunk_graph.rejected_a_move_for_a_cycle() && !reduced_chunk_graph.is_acyclic() {
        self.initial_fold_graph_cycles(
          &reduced_chunk_graph,
          &prepared.atoms,
          &prepared.module_to_atom_idx,
          &flattened_entry_modules,
          used_symbol_refs_builder,
        )
      } else {
        vec![]
      };
    Some(FoldWithoutGroups { prepared, moved, initial_cycles })
  }

  /// Splits the atoms of `fold_without_groups` by the planned group chunks. The part of an atom
  /// outside every group chunk keeps the place of the atom, because a move can need an earlier
  /// move to stay acyclic. A part in a group chunk gets the bits that the plan saw, and the other
  /// part tries the same move. Only the split atoms and the atoms that import them get new edges.
  /// The runtime module is split off the same way, since it gets a chunk of its own before the
  /// groups (`extract_standalone_runtime_chunk`). In the node of its bits, it would add edges that
  /// the output does not have, and a group chunk that uses the runtime would then reject moves.
  /// An atom whose move `fold_without_groups` rejected tries no move, so this fold moves no more
  /// than the plan saw. The moves it tries are checked again, the cycle and the execution order,
  /// since a group chunk changes what a chunk imports.
  fn split_atoms_for_plan(
    &self,
    fold: FoldWithoutGroups,
    plan: &ManualGroupPlan,
    flattened_entry_modules: &[ModuleIdx],
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
  ) -> PreparedFold {
    let FoldWithoutGroups { mut prepared, moved, .. } = fold;
    let mut chunk_by_module = plan.chunk_by_module(self.link_output.module_table.modules.len());
    let runtime_module_idx = self.link_output.runtime.id();
    if self.modules_assigned_before_manual_groups().has_bit(runtime_module_idx) {
      chunk_by_module[runtime_module_idx] = Some(plan.chunk_count());
    }
    let atom_count = prepared.atoms.len();
    let mut origin: Vec<usize> = (0..atom_count).collect();
    let mut split = FxHashSet::default();
    for atom_idx in 0..atom_count {
      let atom = &mut prepared.atoms[atom_idx];
      if atom.modules.iter().all(|&module_idx| chunk_by_module[module_idx].is_none()) {
        continue;
      }
      let mut parts: FxIndexMap<Option<usize>, Vec<ModuleIdx>> = FxIndexMap::default();
      for &module_idx in &atom.modules {
        parts.entry(chunk_by_module[module_idx]).or_default().push(module_idx);
      }
      let (manual_group, modules) = match parts.shift_remove(&None) {
        Some(modules) => (None, modules),
        None => parts.shift_remove_index(0).expect("a grouped atom has a part"),
      };
      atom.manual_group = manual_group;
      atom.modules = modules;
      if parts.is_empty() {
        continue;
      }
      split.insert(atom_idx);
      let dependent_entries = atom.dependent_entries.clone();
      for (manual_group, modules) in parts {
        let part_idx = prepared.atoms.len();
        for &module_idx in &modules {
          prepared.module_to_atom_idx[module_idx] = Some(part_idx);
        }
        prepared.atoms.push(ChunkAtom {
          modules,
          dependent_entries: dependent_entries.clone(),
          manual_group,
        });
        origin.push(atom_idx);
        split.insert(part_idx);
      }
    }

    if !split.is_empty() {
      let imports_split =
        |dependencies: &[usize]| dependencies.iter().any(|dependency| split.contains(dependency));
      let mut stale: Vec<usize> = (0..atom_count)
        .filter(|&atom_idx| {
          split.contains(&atom_idx)
            || imports_split(&prepared.atom_dependencies[atom_idx])
            || prepared
              .order
              .as_ref()
              .is_some_and(|order| imports_split(&order.certain_dependencies[atom_idx]))
        })
        .collect();
      stale.extend(atom_count..prepared.atoms.len());
      let atom_total = prepared.atoms.len();
      prepared.atom_dependencies.resize_with(atom_total, Vec::new);
      if let Some(order) = &mut prepared.order {
        order.certain_dependencies.resize_with(atom_total, Vec::new);
      }
      for atom_idx in stale {
        let (reachability, cycle) = self.atom_dependencies_of(
          atom_idx,
          &prepared.atoms[atom_idx],
          &prepared.module_to_atom_idx,
          flattened_entry_modules,
          used_symbol_refs_builder,
        );
        prepared.atom_dependencies[atom_idx] = cycle;
        if let Some(order) = &mut prepared.order {
          order.certain_dependencies[atom_idx] = reachability;
        }
      }
      // A part runs where its atom ran, so it was loaded already wherever the atom was.
      if let Some(order) = &mut prepared.order {
        let atom_bits: u32 = atom_total.try_into().expect("Too many atoms, u32 overflowed.");
        for loaded in &mut order.already_loaded_atoms_by_entry {
          let mut extended = BitSet::new(atom_bits);
          for (atom_idx, &origin) in origin.iter().enumerate() {
            let origin_bit: u32 = origin.try_into().expect("Too many atoms, u32 overflowed.");
            if loaded.has_bit(origin_bit) {
              extended.set_bit(atom_idx.try_into().expect("Too many atoms, u32 overflowed."));
            }
          }
          *loaded = extended;
        }
      }
    }

    prepared.reduced_bits_by_atom = origin
      .iter()
      .map(|&origin| prepared.reduced_bits_by_atom[origin].clone().filter(|_| moved[origin]))
      .collect();
    prepared
  }

  /// Per atom, its bits without the dynamic entries whose importers already load it, or `None`
  /// when no entry drops out.
  fn reduced_bits_by_atom(
    atoms: &[ChunkAtom],
    already_loaded_atoms_by_entry: &[BitSet],
  ) -> Vec<Option<BitSet>> {
    atoms
      .iter()
      .enumerate()
      .map(|(atom_idx, atom)| {
        let atom_bit: u32 = atom_idx.try_into().expect("Too many atoms, u32 overflowed.");
        let mut reduced = atom.dependent_entries.clone();
        for entry_idx in atom.dependent_entries.index_of_one() {
          if already_loaded_atoms_by_entry[entry_idx as usize].has_bit(atom_bit) {
            reduced.clear_bit(entry_idx);
          }
        }
        (reduced != atom.dependent_entries).then_some(reduced)
      })
      .collect()
  }

  fn compute_static_dependency_atoms_by_entry(
    &self,
    entries_count: usize,
    atoms: &[ChunkAtom],
    atom_dependencies: &[Vec<usize>],
    module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
  ) -> Vec<BitSet> {
    let atom_count: u32 = atoms.len().try_into().expect("Too many atoms, u32 overflowed.");
    let mut static_dependency_atoms_by_entry = vec![BitSet::new(atom_count); entries_count];

    if self.options.is_strict_execution_order_enabled() {
      // Conservative strict edges are safe for cycle detection, but cannot prove an atom is loaded.
      // Keep the `load_dependencies` reachability recorded in the dependent-entry bits.
      for (atom_idx, atom) in atoms.iter().enumerate() {
        let atom_bit: u32 = atom_idx.try_into().expect("Too many atoms, u32 overflowed.");
        for entry_idx in atom.dependent_entries.index_of_one() {
          static_dependency_atoms_by_entry[entry_idx as usize].set_bit(atom_bit);
        }
      }
      return static_dependency_atoms_by_entry;
    }

    for (entry_module_idx, loaded_atoms) in self
      .link_output
      .entries
      .iter()
      .flat_map(|(&idx, entries)| std::iter::repeat_n(idx, entries.len()))
      .zip(static_dependency_atoms_by_entry.iter_mut())
    {
      let Some(entry_atom_idx) = module_to_atom_idx[entry_module_idx] else {
        continue;
      };
      let mut stack = vec![entry_atom_idx];
      while let Some(atom_idx) = stack.pop() {
        let atom_bit: u32 = atom_idx.try_into().expect("Too many atoms, u32 overflowed.");
        if loaded_atoms.has_bit(atom_bit) {
          continue;
        }
        loaded_atoms.set_bit(atom_bit);
        stack.extend(atom_dependencies[atom_idx].iter().copied());
      }
    }
    static_dependency_atoms_by_entry
  }

  fn compute_already_loaded_atoms_by_entry(
    static_dependency_atoms_by_entry: &[BitSet],
    mut dynamically_dependent_entries_by_dynamic_entry: Vec<BitSet>,
    dynamic_imports_by_entry: &[BitSet],
    dynamic_entry_indices: &[usize],
    atom_count: usize,
  ) -> Vec<BitSet> {
    let entries_count = static_dependency_atoms_by_entry.len();
    let atom_count: u32 = atom_count.try_into().expect("Too many atoms, u32 overflowed.");
    let mut is_dynamic_entry = vec![false; entries_count];
    for &dynamic_entry_idx in dynamic_entry_indices {
      is_dynamic_entry[dynamic_entry_idx] = true;
    }

    let mut already_loaded_atoms_by_entry = is_dynamic_entry
      .iter()
      .map(|is_dynamic| if *is_dynamic { BitSet::all(atom_count) } else { BitSet::new(atom_count) })
      .collect::<Vec<_>>();

    let mut queued = vec![false; entries_count];
    let mut queue = VecDeque::new();
    for &dynamic_entry_idx in dynamic_entry_indices {
      if !dynamically_dependent_entries_by_dynamic_entry[dynamic_entry_idx].is_empty() {
        queued[dynamic_entry_idx] = true;
        queue.push_back(dynamic_entry_idx);
      }
    }

    while let Some(dynamic_entry_idx) = queue.pop_front() {
      queued[dynamic_entry_idx] = false;
      // One copy per visit: the atoms loaded by each importer (its static dependencies plus
      // what was already loaded before it) are intersected in place, not cloned and unioned.
      let mut updated_loaded_atoms = already_loaded_atoms_by_entry[dynamic_entry_idx].clone();

      for importer_entry_idx in
        dynamically_dependent_entries_by_dynamic_entry[dynamic_entry_idx].index_of_one()
      {
        let importer_entry_idx = importer_entry_idx as usize;
        updated_loaded_atoms.intersect_with_union(
          &static_dependency_atoms_by_entry[importer_entry_idx],
          &already_loaded_atoms_by_entry[importer_entry_idx],
        );
      }

      if updated_loaded_atoms == already_loaded_atoms_by_entry[dynamic_entry_idx] {
        continue;
      }

      already_loaded_atoms_by_entry[dynamic_entry_idx] = updated_loaded_atoms;
      let dynamic_entry_bit: u32 =
        dynamic_entry_idx.try_into().expect("Too many entries, u32 overflowed.");
      for next_dynamic_entry_idx in dynamic_imports_by_entry[dynamic_entry_idx].index_of_one() {
        let next_dynamic_entry_idx = next_dynamic_entry_idx as usize;
        dynamically_dependent_entries_by_dynamic_entry[next_dynamic_entry_idx]
          .set_bit(dynamic_entry_bit);
        if !queued[next_dynamic_entry_idx] {
          queued[next_dynamic_entry_idx] = true;
          queue.push_back(next_dynamic_entry_idx);
        }
      }
    }

    already_loaded_atoms_by_entry
  }
}
