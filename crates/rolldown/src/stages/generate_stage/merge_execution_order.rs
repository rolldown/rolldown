use oxc_index::IndexVec;
use rolldown_common::{ChunkIdx, ImportKind, ModuleIdx};
use rolldown_utils::BitSet;
use rustc_hash::{FxHashMap, FxHashSet};

use super::{
  GenerateStage, chunk_optimizer::ChunkOptimizationGraph, fold_execution_order::EntryOrders,
};

/// What `MergeOrderCheck` borrows. The merge pass has no atoms, so no entry has modules that ran
/// before it, and the walk of an entry keeps every module that it loads statically.
pub(super) struct MergeOrderInputs {
  entry_module_by_bit: Vec<ModuleIdx>,
  order_sensitive: IndexVec<ModuleIdx, bool>,
  module_to_atom_idx: IndexVec<ModuleIdx, Option<usize>>,
  loaded_atoms_by_entry: Vec<BitSet>,
}

/// Whether a merge of a common chunk into an entry chunk changes the order in which an entry runs
/// two modules whose position matters (see `GenerateStage::order_sensitive_modules`). The modules
/// of the common chunk move into the body of the entry chunk, which runs after every chunk and
/// external that the entry chunk imports. See
/// internal-docs/code-splitting/implementation.md#common-module-merging-try_insert_common_module_to_exist_chunk.
pub(super) struct MergeOrderCheck<'a> {
  inputs: &'a MergeOrderInputs,
  entry_orders: EntryOrders<'a>,
  /// Per chunk, the chunks that its modules are certain to import, as the chunks were before any
  /// merge. Computed when a check first needs the chunk.
  certain_imports: FxHashMap<ChunkIdx, Vec<ChunkIdx>>,
  /// The chunks, as they were before any merge, whose modules import each external whose position
  /// matters. Computed when a check first needs it.
  external_importers: Option<FxHashMap<ModuleIdx, Vec<ChunkIdx>>>,
}

impl<'a> MergeOrderCheck<'a> {
  pub(super) fn new(inputs: &'a MergeOrderInputs) -> Self {
    Self {
      inputs,
      entry_orders: EntryOrders::new(
        &inputs.entry_module_by_bit,
        &inputs.order_sensitive,
        &inputs.module_to_atom_idx,
        &[],
        &inputs.loaded_atoms_by_entry,
      ),
      certain_imports: FxHashMap::default(),
      external_importers: None,
    }
  }
}

/// A merge of the common chunk `source` into the entry chunk `target`.
#[derive(Clone, Copy)]
pub(super) struct ChunkMerge<'m> {
  pub(super) source: ChunkIdx,
  pub(super) target: ChunkIdx,
  /// The bits of the entries whose order the merge must keep.
  pub(super) entry_bits: &'m [usize],
  /// The other common chunks that merge into `target` together with `source`. Their modules join
  /// the same body, which runs its modules in `exec_order`.
  pub(super) co_merged: &'m [ChunkIdx],
}

impl GenerateStage<'_> {
  pub(super) fn merge_order_inputs(&self) -> MergeOrderInputs {
    let entry_module_by_bit = self.flattened_entry_modules();
    MergeOrderInputs {
      order_sensitive: self.order_sensitive_modules(),
      module_to_atom_idx: IndexVec::from_vec(vec![
        None;
        self.link_output.module_table.modules.len()
      ]),
      loaded_atoms_by_entry: vec![BitSet::new(0); entry_module_by_bit.len()],
      entry_module_by_bit,
    }
  }

  /// Whether the merge runs a module of `source` that matters after a module or an external that
  /// an entry runs after it. Before the merge, the entry chunk imports the common chunk, which
  /// runs where the entry first needs it. After the merge, the modules of the common chunk run
  /// after everything that the entry chunk imports. A chunk that `source` is certain to import ran
  /// before `source` already, with every module that it holds.
  pub(super) fn merge_runs_modules_late(
    &self,
    check: &mut MergeOrderCheck<'_>,
    graph: &ChunkOptimizationGraph,
    merge: ChunkMerge<'_>,
  ) -> bool {
    let ChunkMerge { source, target, entry_bits, co_merged } = merge;
    let MergeOrderCheck { inputs, entry_orders, certain_imports, external_importers } = check;
    let order_sensitive = &inputs.order_sensitive;
    let module_table = &self.link_output.module_table;
    // The chunk that holds the modules of `chunk_idx` after the merge.
    let after_merge = |chunk_idx: ChunkIdx| {
      let chunk_idx = graph.merged_representative(chunk_idx);
      if co_merged.contains(&chunk_idx) { target } else { chunk_idx }
    };
    let moved: Vec<ModuleIdx> = graph
      .modules(source)
      .iter()
      .copied()
      .filter(|&module_idx| order_sensitive[module_idx])
      .collect();
    if moved.is_empty() {
      return false;
    }
    // The chunks that the entry chunk imports after the merge, directly or not.
    let mut imported: Option<FxHashSet<ChunkIdx>> = None;
    let mut loaded_before: Option<FxHashSet<ChunkIdx>> = None;
    for entry in entry_orders.walk(module_table, entry_bits) {
      let Some(earliest) = entry.positions(&moved).min() else {
        continue;
      };
      let start = entry.order_sensitive.partition_point(|&(position, _)| position <= earliest);
      for &(position, module_idx) in &entry.order_sensitive[start..] {
        // A module runs in the body of its chunk. An external runs at the top of each chunk that
        // imports it.
        let own_chunk = graph.chunk_of(module_idx);
        let chunks: &[ChunkIdx] = match &own_chunk {
          Some(chunk_idx) => std::slice::from_ref(chunk_idx),
          None => external_importers
            .get_or_insert_with(|| self.order_sensitive_external_importers(graph, order_sensitive))
            .get(&module_idx)
            .map_or(&[], Vec::as_slice),
        };
        // A module of `source` moves with it, and an external that `source` imports ran before
        // its body already.
        if chunks.contains(&source) {
          continue;
        }
        // A module of a chunk that merges with `source` runs in the same body, after the moved
        // modules that come before it in `exec_order`.
        if let Some(chunk_idx) = own_chunk
          && co_merged.contains(&graph.merged_representative(chunk_idx))
        {
          let exec_order = module_table[module_idx].exec_order();
          if moved.iter().all(|&moved_idx| {
            entry.position(moved_idx).is_none_or(|moved_position| moved_position > position)
              || module_table[moved_idx].exec_order() < exec_order
          }) {
            continue;
          }
          return true;
        }
        let imported = imported.get_or_insert_with(|| {
          let mut sources = vec![source];
          sources.extend_from_slice(co_merged);
          graph.imported_after_merge(&sources, target)
        });
        let runs_before_merged_modules = chunks.iter().any(|&chunk_idx| {
          let chunk_idx = after_merge(chunk_idx);
          imported.contains(&chunk_idx) || (own_chunk.is_none() && chunk_idx == target)
        });
        if runs_before_merged_modules
          && !chunks.iter().any(|&chunk_idx| {
            loaded_before
              .get_or_insert_with(|| self.certainly_loaded_before(graph, certain_imports, source))
              .contains(&graph.merged_representative(chunk_idx))
          })
        {
          return true;
        }
      }
    }
    false
  }

  /// The chunks that ran before the body of `source`: those that it is certain to import,
  /// directly or not, and the chunks that hold their modules now.
  fn certainly_loaded_before(
    &self,
    graph: &ChunkOptimizationGraph,
    certain_imports: &mut FxHashMap<ChunkIdx, Vec<ChunkIdx>>,
    source: ChunkIdx,
  ) -> FxHashSet<ChunkIdx> {
    let mut loaded = FxHashSet::default();
    let mut visited = FxHashSet::from_iter([source]);
    let mut stack = vec![source];
    while let Some(chunk_idx) = stack.pop() {
      let imports = certain_imports.entry(chunk_idx).or_insert_with(|| {
        let mut imports: Vec<ChunkIdx> = graph
          .modules(chunk_idx)
          .iter()
          .flat_map(|&module_idx| self.predicted_static_import_targets(module_idx))
          .filter_map(|dep_module_idx| graph.chunk_of(dep_module_idx))
          .filter(|&dep_chunk_idx| dep_chunk_idx != chunk_idx)
          .collect();
        imports.sort_unstable();
        imports.dedup();
        imports
      });
      for &next in imports.iter() {
        if visited.insert(next) {
          loaded.insert(graph.merged_representative(next));
          stack.push(next);
        }
      }
    }
    loaded
  }

  fn order_sensitive_external_importers(
    &self,
    graph: &ChunkOptimizationGraph,
    order_sensitive: &IndexVec<ModuleIdx, bool>,
  ) -> FxHashMap<ModuleIdx, Vec<ChunkIdx>> {
    let module_table = &self.link_output.module_table;
    let mut importers: FxHashMap<ModuleIdx, Vec<ChunkIdx>> = FxHashMap::default();
    for module in module_table.modules.iter().filter_map(|module| module.as_normal()) {
      let Some(chunk_idx) = graph.chunk_of(module.idx) else {
        continue;
      };
      for record in module.import_records.iter().filter(|record| record.kind == ImportKind::Import)
      {
        if let Some(dep_idx) = record.resolved_module
          && module_table[dep_idx].is_external()
          && order_sensitive[dep_idx]
        {
          let chunks = importers.entry(dep_idx).or_default();
          if !chunks.contains(&chunk_idx) {
            chunks.push(chunk_idx);
          }
        }
      }
    }
    importers
  }
}
