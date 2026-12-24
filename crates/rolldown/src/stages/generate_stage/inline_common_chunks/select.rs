use arcstr::ArcStr;
use itertools::Itertools;
use rolldown_common::{
  Chunk, ChunkIdx, ChunkKind, ChunkReasonType, EntryPointKind, ImportKind, ImportRecordMeta,
  ModuleIdx, NormalModule, RuntimeHelper, StmtInfo, StmtInfoMeta, SymbolOrMemberExprRef, WrapKind,
  side_effects::DeterminedSideEffects,
};
use rolldown_utils::indexmap::{FxIndexMap, FxIndexSet};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{
  LOG_TARGET,
  place::{InlinePlacement, compute_placement},
};
use crate::{
  chunk_graph::ChunkGraph,
  stages::generate_stage::{
    GenerateStage, compute_cross_chunk_links::CrossChunkLinkState, order_wrap_state::OrderWrapState,
  },
};

/// Chunk-level facts every candidate is checked against.
struct SelectionFacts<'a> {
  link_state: &'a CrossChunkLinkState,
  runtime_chunk: ChunkIdx,
  emitted_files: &'a FxHashMap<ChunkIdx, Vec<ArcStr>>,
  /// Chunks some `import()` resolves to, plus chunks hosting a collapsed dynamic-entry facade.
  dynamic_targets: &'a FxHashSet<ChunkIdx>,
  /// The dynamic targets that are common chunks only because the chunks of these dynamic entry
  /// modules were merged into them. They can be records: `import()` then loads a file that only
  /// registers them.
  dynamic_entry_hosts: &'a FxHashMap<ChunkIdx, FxHashSet<ModuleIdx>>,
  /// Chunks owning a symbol that another chunk re-exports with `export { x }`: an ESM export
  /// needs a local binding, which a bridge property read cannot provide.
  foreign_exported_owner_chunks: &'a FxHashSet<ChunkIdx>,
  /// Chunks whose symbols a module with direct `eval` references by name.
  eval_read_chunks: &'a FxHashSet<ChunkIdx>,
  max_size: usize,
}

/// Registers the registry helpers each file uses as runtime demand. The demand goes through the
/// synthetic-statement channel order wrappers use, so the next link derivation imports and exports
/// the helpers like any other runtime symbol. `record_importers` are the chunks with an `import()`
/// of a record, which reads it from the registry.
fn register_registry_demand(
  order_state: &mut OrderWrapState,
  placement: &InlinePlacement,
  loaders: &FxIndexMap<ChunkIdx, ChunkIdx>,
  record_importers: impl Iterator<Item = ChunkIdx>,
) {
  for file in placement.reading_files.iter().copied() {
    let mut helpers = RuntimeHelper::ShareRequire;
    if placement.carried.contains_key(&file) {
      helpers |= RuntimeHelper::Share | RuntimeHelper::ShareExport;
    }
    order_state.insert_runtime_helper_demand(file, helpers);
  }
  // A loader only registers factories; it needs `__share_require` when one of them reads another
  // record.
  for loader in loaders.values() {
    if let Some(carried) = placement.carried.get(loader) {
      let mut helpers = RuntimeHelper::Share | RuntimeHelper::ShareExport;
      if carried.iter().any(|record| placement.readers.contains_key(record)) {
        helpers |= RuntimeHelper::ShareRequire;
      }
      order_state.insert_runtime_helper_demand(*loader, helpers);
    }
  }
  for chunk_idx in record_importers {
    order_state.insert_runtime_helper_demand(chunk_idx, RuntimeHelper::ShareRequire);
  }
}

/// Creates the loader of each record, with the index selection assigned to it. A loader is a
/// common chunk without modules, named and ordered like its record. The next link derivation gives
/// it the runtime imports its demand asks for, and the projection gives it the imports of the
/// records it carries.
fn add_loader_chunks(chunk_graph: &mut ChunkGraph, loaders: &FxIndexMap<ChunkIdx, ChunkIdx>) {
  for (record, loader) in loaders {
    let record_chunk = &chunk_graph.chunk_table[*record];
    let mut chunk = Chunk::new(
      None,
      None,
      record_chunk.bits.clone(),
      vec![],
      ChunkKind::Common,
      record_chunk.input_base.clone(),
      None,
    );
    chunk.exec_order = record_chunk.exec_order;
    let chunk_idx = chunk_graph.add_chunk(chunk);
    assert_eq!(chunk_idx, *loader, "a loader gets the index selection assigned to it");
    let position = chunk_graph
      .sorted_chunk_idx_vec
      .iter()
      .position(|chunk_idx| chunk_idx == record)
      .expect("a record is in sorted_chunk_idx_vec");
    chunk_graph.sorted_chunk_idx_vec.insert(position + 1, chunk_idx);
  }
}

/// The records to turn back into files because their copies beyond the first add up to
/// `max_duplicated_size` or more. `duplicated_size` is a record's size times its copies beyond the
/// first (a loader's copy counts like a carrier's), and `reads` the records a record reads.
///
/// A record-only static cycle is one candidate: its members' duplicated sizes are summed and all
/// of them stay files together, so no cycle mixes records and files. A candidate that an
/// over-limit candidate reads, directly or through other candidates, waits for a later round: once
/// that reader is a file, it prints the one copy its importers used to repeat.
fn records_over_duplication_limit<'a>(
  records: &FxIndexSet<ChunkIdx>,
  record_cycles: &[Vec<ChunkIdx>],
  duplicated_size: impl Fn(ChunkIdx) -> u64,
  reads: impl Fn(ChunkIdx) -> Option<&'a Vec<ChunkIdx>>,
  max_duplicated_size: u64,
) -> Vec<ChunkIdx> {
  let mut candidate_of = FxHashMap::<ChunkIdx, usize>::default();
  let mut candidates = Vec::<Vec<ChunkIdx>>::new();
  for cycle in record_cycles {
    let members = cycle.iter().copied().filter(|record| records.contains(record)).collect_vec();
    if members.is_empty() {
      continue;
    }
    for member in &members {
      candidate_of.insert(*member, candidates.len());
    }
    candidates.push(members);
  }
  for record in records {
    candidate_of.entry(*record).or_insert_with(|| {
      candidates.push(vec![*record]);
      candidates.len() - 1
    });
  }
  let over = candidates
    .iter()
    .enumerate()
    .filter(|(_, members)| {
      members.iter().map(|member| duplicated_size(*member)).fold(0, u64::saturating_add)
        >= max_duplicated_size
    })
    .map(|(candidate, _)| candidate)
    .collect::<FxHashSet<_>>();
  let mut waiting = FxHashSet::default();
  let mut pending = over.iter().copied().collect_vec();
  while let Some(candidate) = pending.pop() {
    for read in candidates[candidate].iter().filter_map(|member| reads(*member)).flatten() {
      if let Some(&read_candidate) = candidate_of.get(read)
        && read_candidate != candidate
        && waiting.insert(read_candidate)
      {
        pending.push(read_candidate);
      }
    }
  }
  records
    .iter()
    .copied()
    .filter(|record| {
      let candidate = candidate_of[record];
      over.contains(&candidate) && !waiting.contains(&candidate)
    })
    .collect()
}

impl GenerateStage<'_> {
  /// The selection point. `link_state` is the final cross-chunk derivation: order lowering and
  /// the unused-runtime sweep are done, liveness is sealed, and nothing after this moves a module
  /// between chunks. Returns whether any record was selected; the caller then derives the links
  /// again so the registry demand registered here reaches the runtime chunk's imports and exports.
  pub(in crate::stages::generate_stage) fn select_inline_common_chunks(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    link_state: &CrossChunkLinkState,
    order_state: &mut OrderWrapState,
  ) -> bool {
    let Some((max_size, max_duplicated_size)) = self
      .options
      .inline_common_chunks
      .as_ref()
      .map(|options| (options.max_size, options.max_duplicated_size))
    else {
      return false;
    };

    // The registry lives in the runtime module. `try_merge_runtime_chunk` never merges the
    // runtime while the option is on, and any candidate's members demand a helper (`__esmMin` for
    // an order-wrapped module, `__commonJS` for a CommonJS one), so the sweep keeps the runtime
    // whenever there is something to select. A build that still has no standalone runtime chunk
    // has no candidate either.
    let runtime_idx = self.link_output.runtime.id();
    let Some(runtime_chunk) = chunk_graph.module_to_chunk[runtime_idx].filter(|chunk_idx| {
      chunk_graph.chunk_is_live(*chunk_idx)
        && chunk_graph.chunk_table[*chunk_idx].modules.len() == 1
    }) else {
      tracing::debug!(target: LOG_TARGET, "no standalone runtime chunk, nothing selected");
      return false;
    };

    let is_live = |chunk_idx: ChunkIdx| {
      !chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx)
    };
    // The edges `commit_cross_chunk_links` will write; the projection step recomputes the
    // placement from the committed table and asserts it is the same. Dead chunks and self-edges
    // are skipped where the table is read.
    let static_importees = link_state.static_importee_table(chunk_graph);
    let emitted_files = chunk_graph.emitted_chunk_reference_ids_by_file();
    let dynamic_targets = link_state
      .index_cross_chunk_dynamic_imports
      .iter()
      .flatten()
      .copied()
      .chain(chunk_graph.common_chunk_exported_facade_chunk_namespace.keys().copied())
      .chain(chunk_graph.entry_module_to_entry_chunk.values().copied())
      .collect::<FxHashSet<_>>();
    let dynamic_entry_hosts = self.dynamic_entry_hosts(chunk_graph);
    let foreign_exported_owner_chunks = self.foreign_exported_owner_chunks(chunk_graph, link_state);
    let eval_read_chunks = self.eval_read_chunks(chunk_graph);
    let facts = SelectionFacts {
      link_state,
      runtime_chunk,
      emitted_files: &emitted_files,
      dynamic_targets: &dynamic_targets,
      dynamic_entry_hosts: &dynamic_entry_hosts,
      foreign_exported_owner_chunks: &foreign_exported_owner_chunks,
      eval_read_chunks: &eval_read_chunks,
      max_size,
    };

    let mut candidates = FxIndexSet::default();
    for chunk_idx in chunk_graph.sorted_chunk_idx_vec.iter().copied() {
      if !is_live(chunk_idx) {
        continue;
      }
      let chunk = &chunk_graph.chunk_table[chunk_idx];
      match self.keep_as_file_reason(chunk_idx, chunk, order_state, &facts) {
        Some(reason) => {
          tracing::debug!(
            target: LOG_TARGET,
            chunk = chunk_idx.raw(),
            modules = ?self.module_ids_of(chunk),
            reason,
            "kept as file"
          );
        }
        None => {
          candidates.insert(chunk_idx);
        }
      }
    }

    // A carrier prints a record's imports as its own. A file that is both a reader of the record
    // (so it carries it) and one of the record's importees would have to import itself, so a
    // static-import cycle that mixes records and files keeps every record in it as a file.
    // Record-only cycles are fine: records reach each other through bridges, not imports.
    let mut graph = petgraph::prelude::DiGraphMap::<ChunkIdx, ()>::new();
    for (chunk_idx, importees) in static_importees.iter_enumerated() {
      if !is_live(chunk_idx) || chunk_idx == runtime_chunk {
        continue;
      }
      graph.add_node(chunk_idx);
      for importee in importees {
        if *importee != runtime_chunk && is_live(*importee) {
          graph.add_edge(chunk_idx, *importee, ());
        }
      }
    }
    let record_cycles =
      self.keep_mixed_cycle_members_as_files(&graph, &mut candidates, chunk_graph);

    // A dynamic entry host that another chunk's `import()` loads gets a loader file, unless every
    // path that runs such an `import()` has registered the record already. The loaders are created
    // after selection, with the indices assigned here.
    let dynamically_imported = link_state
      .index_cross_chunk_dynamic_imports
      .iter_enumerated()
      .filter(|(chunk_idx, _)| is_live(*chunk_idx))
      .flat_map(|(_, targets)| targets.iter().copied())
      .collect::<FxHashSet<_>>();
    let first_loader = chunk_graph.chunk_table.len();
    let assign_loaders = |records: &FxIndexSet<ChunkIdx>,
                          registered_where_loaded: &FxHashSet<ChunkIdx>|
     -> FxIndexMap<ChunkIdx, ChunkIdx> {
      records
        .iter()
        .copied()
        .filter(|record| {
          dynamically_imported.contains(record) && !registered_where_loaded.contains(record)
        })
        .enumerate()
        .map(|(index, record)| (record, ChunkIdx::from_usize(first_loader + index)))
        .collect()
    };

    let mut records = candidates;
    // A carrier names its own modules and its records' in one pass, and a module with direct
    // `eval` reads its bindings by their source names, which the renamer does not protect; a
    // record such a file would print stays a file. Removing a record moves other records'
    // carriers, so the placement is recomputed until every record passes.
    let eval_files = self.eval_files(chunk_graph);
    // Records whose loader would carry nothing: every path that loads it has registered the record
    // and the records it reads. Recomputed after every rejection.
    let mut registered_where_loaded = FxHashSet::default();
    let (placement, loaders) = loop {
      let loaders = assign_loaders(&records, &registered_where_loaded);
      let placement = compute_placement(
        &static_importees,
        &link_state.index_cross_chunk_dynamic_imports,
        is_live,
        |chunk_idx| {
          chunk_graph.chunk_table[chunk_idx].is_user_defined_entry()
            || emitted_files.contains_key(&chunk_idx)
        },
        |chunk_idx| chunk_graph.chunk_table[chunk_idx].exec_order,
        &records,
        &loaders,
      );
      let empty_loaders = loaders
        .iter()
        .filter(|(_, loader)| !placement.carried.contains_key(*loader))
        .map(|(record, _)| *record)
        .collect_vec();
      if !empty_loaders.is_empty() {
        registered_where_loaded.extend(empty_loaders);
        continue;
      }
      let mut rejected = records
        .iter()
        .copied()
        .filter_map(|record| {
          // A loader carries its record without reading it: a record only its loader carries is
          // imported by no file, and inlining it removes no request.
          if !placement.is_carried(record, loaders.get(&record).copied()) {
            return Some((record, "no file reads it"));
          }
          let eval_carrier = placement
            .carried
            .iter()
            .any(|(file, carried)| eval_files.contains(file) && carried.contains(&record));
          eval_carrier.then_some((record, "a file that prints it holds a module with direct eval"))
        })
        .collect_vec();
      if rejected.is_empty() && max_duplicated_size != u64::MAX {
        rejected = self.over_duplicated_records(
          chunk_graph,
          &records,
          &record_cycles,
          &placement,
          max_duplicated_size,
        );
      }
      if rejected.is_empty() {
        break (placement, loaders);
      }
      registered_where_loaded.clear();
      for (record, reason) in rejected {
        records.shift_remove(&record);
        tracing::debug!(
          target: LOG_TARGET,
          chunk = record.raw(),
          modules = ?self.module_ids_of(&chunk_graph.chunk_table[record]),
          reason,
          "kept as file"
        );
      }
    };
    if records.is_empty() {
      tracing::debug!(target: LOG_TARGET, "no common chunk selected");
      return false;
    }
    for record in &records {
      let chunk = &chunk_graph.chunk_table[*record];
      tracing::debug!(
        target: LOG_TARGET,
        chunk = record.raw(),
        modules = ?self.module_ids_of(chunk),
        size = self.chunk_size(chunk),
        readers = ?placement.readers.iter().filter(|(_, read)| read.contains(record)).map(|(reader, _)| reader.raw()).sorted_unstable().collect::<Vec<_>>(),
        loader = ?loaders.get(record).map(|loader| loader.raw()),
        "selected as record"
      );
    }

    let record_importers = link_state
      .index_cross_chunk_dynamic_imports
      .iter_enumerated()
      .filter(|(chunk_idx, targets)| {
        is_live(*chunk_idx) && targets.iter().any(|target| records.contains(target))
      })
      .map(|(chunk_idx, _)| chunk_idx);
    register_registry_demand(order_state, &placement, &loaders, record_importers);
    order_state.compute_runtime_symbol_closure(
      &self.link_output.runtime,
      &self.link_output.stmt_infos[runtime_idx],
      &self.link_output.symbol_db,
    );

    add_loader_chunks(chunk_graph, &loaders);

    self.inline_state.set_selection(records, &loaders, placement, runtime_chunk);
    true
  }

  fn module_ids_of(&self, chunk: &Chunk) -> Vec<String> {
    chunk
      .modules
      .iter()
      .map(|module_idx| self.link_output.module_table[*module_idx].stable_id().to_string())
      .collect()
  }

  /// Removes the candidates of every static-import cycle that also holds a file, and returns the
  /// cycles made only of candidates. Without strict execution order a factory runs its unwrapped
  /// members' code when required, so a cycle of records would read a record whose factory is still
  /// running, and every candidate in a cycle stays a file.
  fn keep_mixed_cycle_members_as_files(
    &self,
    graph: &petgraph::prelude::DiGraphMap<ChunkIdx, ()>,
    candidates: &mut FxIndexSet<ChunkIdx>,
    chunk_graph: &ChunkGraph,
  ) -> Vec<Vec<ChunkIdx>> {
    let strict = self.options.is_strict_execution_order_enabled();
    let mut record_cycles = vec![];
    for component in rolldown_utils::tarjan_scc(graph) {
      let selected =
        component.iter().copied().filter(|chunk_idx| candidates.contains(chunk_idx)).collect_vec();
      if selected.is_empty() || component.len() == 1 {
        continue;
      }
      if strict && selected.len() == component.len() {
        record_cycles.push(component);
        continue;
      }
      for chunk_idx in selected {
        candidates.shift_remove(&chunk_idx);
        tracing::debug!(
          target: LOG_TARGET,
          chunk = chunk_idx.raw(),
          modules = ?self.module_ids_of(&chunk_graph.chunk_table[chunk_idx]),
          reason = if strict {
            "in a static import cycle with a file"
          } else {
            "in a static import cycle and strict execution order is off"
          },
          "kept as file"
        );
      }
    }
    record_cycles
  }

  fn over_duplicated_records(
    &self,
    chunk_graph: &ChunkGraph,
    records: &FxIndexSet<ChunkIdx>,
    record_cycles: &[Vec<ChunkIdx>],
    placement: &InlinePlacement,
    max_duplicated_size: u64,
  ) -> Vec<(ChunkIdx, &'static str)> {
    let mut copies = FxHashMap::<ChunkIdx, usize>::default();
    for record in placement.carried.values().flatten() {
      *copies.entry(*record).or_default() += 1;
    }
    records_over_duplication_limit(
      records,
      record_cycles,
      |record| {
        let extra_copies = copies.get(&record).map_or(0, |count| count.saturating_sub(1));
        (extra_copies as u64)
          .saturating_mul(self.chunk_size(&chunk_graph.chunk_table[record]) as u64)
      },
      |record| placement.readers.get(&record),
      max_duplicated_size,
    )
    .into_iter()
    .map(|record| (record, "its copies reach `maxDuplicatedSize`"))
    .collect()
  }

  fn chunk_size(&self, chunk: &Chunk) -> usize {
    chunk.modules.iter().fold(0, |size, module_idx| {
      size.saturating_add(self.link_output.module_table[*module_idx].size())
    })
  }

  /// `None` means the chunk is a candidate. The first failing rule names why it stays a file.
  fn keep_as_file_reason(
    &self,
    chunk_idx: ChunkIdx,
    chunk: &Chunk,
    order_state: &OrderWrapState,
    facts: &SelectionFacts<'_>,
  ) -> Option<&'static str> {
    if !matches!(chunk.kind, ChunkKind::Common) {
      return Some("entry chunk");
    }
    if !matches!(*chunk.chunk_reason_type, ChunkReasonType::Common) {
      return Some("not created by common code splitting");
    }
    if chunk_idx == facts.runtime_chunk {
      return Some("runtime chunk");
    }
    if facts.emitted_files.contains_key(&chunk_idx) {
      return Some("emitted chunk");
    }
    if facts.dynamic_targets.contains(&chunk_idx)
      && !facts.dynamic_entry_hosts.contains_key(&chunk_idx)
    {
      return Some("target of a dynamic import");
    }
    if chunk.modules.is_empty() {
      return Some("empty chunk");
    }
    if facts.foreign_exported_owner_chunks.contains(&chunk_idx) {
      return Some("another chunk re-exports one of its symbols");
    }
    if facts.eval_read_chunks.contains(&chunk_idx) {
      return Some("a module with direct eval references its symbols");
    }
    if !chunk.entry_level_external_module_idx.is_empty()
      || !facts.link_state.index_chunk_direct_imports_from_external_modules[chunk_idx].is_empty()
      || !facts.link_state.index_chunk_indirect_imports_from_external_modules[chunk_idx].is_empty()
      || !facts.link_state.index_chunk_dynamic_imports_from_external_modules[chunk_idx].is_empty()
    {
      return Some("imports an external module");
    }
    let dynamic_entries = facts.dynamic_entry_hosts.get(&chunk_idx);
    for module_idx in chunk.modules.iter().copied() {
      if let Some(reason) = self.inline_common_chunk_module_bailout(module_idx, dynamic_entries) {
        return Some(reason);
      }
      let meta = &self.link_output.metas[module_idx];
      if self.options.is_esm_format_with_node_platform()
        && meta.depended_runtime_helper.contains(RuntimeHelper::Require)
      {
        // See internal-docs/inline-common-chunks/design.md ("Why each candidate rule exists").
        return Some("member uses the Node require helper");
      }
      // Without strict execution order, `inline_common_chunk_module_bailout` already rejected an
      // unwrapped member whose statements run for their effect alone; an unwrapped member runs in
      // the factory.
      if self.options.is_strict_execution_order_enabled()
        && order_state.esm_init_target(module_idx, meta).is_none()
        && !matches!(meta.wrap_kind(), WrapKind::Cjs)
      {
        return Some("member has no wrapper");
      }
    }
    if facts.max_size != usize::MAX && self.chunk_size(chunk) >= facts.max_size {
      return Some("not smaller than maxSize");
    }
    None
  }

  pub(in crate::stages::generate_stage) fn prefers_inline_common_chunk(
    &self,
    modules: &[ModuleIdx],
  ) -> bool {
    self.passes_inline_preference(modules, None)
  }

  /// The placement preference with the modules that only `import()` makes entries accepted. See
  /// internal-docs/inline-common-chunks/design.md#chunks-an-import-loads.
  pub(in crate::stages::generate_stage) fn prefers_inline_with_dynamic_entries(
    &self,
    modules: &[ModuleIdx],
  ) -> bool {
    if self.options.inline_common_chunks.is_none() {
      return false;
    }
    let dynamic_entries = modules
      .iter()
      .copied()
      .filter(|module_idx| {
        self.link_output.entries.get(module_idx).is_some_and(|entry_points| {
          entry_points.iter().all(|entry_point| entry_point.kind.is_dynamic_import())
        })
      })
      .collect::<FxHashSet<_>>();
    self.passes_inline_preference(modules, Some(&dynamic_entries))
  }

  fn passes_inline_preference(
    &self,
    modules: &[ModuleIdx],
    dynamic_entries: Option<&FxHashSet<ModuleIdx>>,
  ) -> bool {
    let Some(options) = &self.options.inline_common_chunks else {
      return false;
    };
    let mut size: usize = 0;
    let mut has_module = false;
    for &module_idx in modules {
      if module_idx == self.link_output.runtime.id() {
        continue;
      }
      has_module = true;
      if self.inline_common_chunk_module_bailout(module_idx, dynamic_entries).is_some() {
        return false;
      }
      size = size.saturating_add(self.link_output.module_table[module_idx].size());
    }
    has_module && (options.max_size == usize::MAX || size < options.max_size)
  }

  /// `dynamic_entries`: the dynamic entry modules the chunk being checked may hold (in final
  /// selection, the ones whose chunks were merged into it, [`SelectionFacts::dynamic_entry_hosts`]);
  /// every other entry module keeps its chunk a file.
  fn inline_common_chunk_module_bailout(
    &self,
    module_idx: ModuleIdx,
    dynamic_entries: Option<&FxHashSet<ModuleIdx>>,
  ) -> Option<&'static str> {
    let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
      return Some("member is not a normal module");
    };
    if self.link_output.entries.contains_key(&module_idx)
      && !dynamic_entries.is_some_and(|modules| modules.contains(&module_idx))
    {
      return Some("hosts an entry module");
    }
    if self.inline_state.is_excluded_module(module_idx) {
      return Some("member matches `exclude`");
    }
    let meta = &self.link_output.metas[module_idx];
    // `rewrite_dynamic_import_of_defer_target` reads the deferred namespace from the
    // imported file. A record loader only registers the factory.
    if meta.dynamic_defer_target {
      return Some("target of import.defer()");
    }
    if meta.is_tla_or_contains_tla_dependency {
      return Some("member uses top-level await");
    }
    if module.meta.has_eval() {
      return Some("member uses direct eval");
    }
    // A factory runs when its first reader starts, after that reader's earlier imports and,
    // unlike the file it replaces, after its later ones too. An analyzed verdict also counts the
    // effects of every dependency, but a dependency outside the record still runs before the
    // carrier, so only the member's own included statements decide. Without strict execution
    // order, an effect that initializes a binding may move with it; a statement that binds
    // nothing runs for its effect alone and keeps the member a file.
    if !self.options.is_strict_execution_order_enabled()
      && matches!(meta.wrap_kind(), WrapKind::None)
      && module.side_effects.has_side_effects()
      && (!matches!(module.side_effects, DeterminedSideEffects::Analyzed(_))
        || self.link_output.stmt_infos[module_idx].iter_enumerated().any(
          |(stmt_info_idx, stmt_info)| {
            meta.stmt_info_included.has_bit(stmt_info_idx)
              && stmt_info.eval_flags.has_side_effect_for_tree_shaking()
              && !Self::stmt_only_initializes_bindings(module, stmt_info)
          },
        ))
    {
      return Some("member has side effects and strict execution order is off");
    }
    for (stmt_info_idx, stmt_info) in self.link_output.stmt_infos[module_idx].iter_enumerated() {
      if !meta.stmt_info_included.has_bit(stmt_info_idx) {
        continue;
      }
      if stmt_info.meta.contains(StmtInfoMeta::ImportMeta) {
        return Some("member uses import.meta");
      }
      if stmt_info.meta.contains(StmtInfoMeta::NonStaticDynamicImport) {
        return Some("member uses dynamic import");
      }
      for rec_idx in &stmt_info.import_records {
        let rec = &module.import_records[*rec_idx];
        match rec.kind {
          ImportKind::Import | ImportKind::Require => match rec.resolved_module {
            Some(importee_idx) => {
              if self.link_output.module_table[importee_idx].is_external() {
                return Some("member imports an external module");
              }
            }
            None => return Some("member has an unresolved import"),
          },
          ImportKind::DynamicImport => {
            if !rec.meta.contains(ImportRecordMeta::DeadDynamicImport)
              && !rec
                .resolved_module
                .is_some_and(|idx| self.link_output.module_table[idx].is_normal())
            {
              return Some("member uses dynamic import");
            }
          }
          // Only dev mode records these, and the finalizer prints each as the accepted module's
          // id. See internal-docs/inline-common-chunks/design.md ("Dev mode").
          ImportKind::HotAccept => {}
          ImportKind::AtImport | ImportKind::UrlImport | ImportKind::NewUrl => {
            return Some("member uses an unsupported import kind");
          }
        }
      }
    }
    if !meta.star_exports_from_external_modules.is_empty() {
      // The finalizer prints `import * as ns from "ext"` and `__reExport` for it inside the
      // module body; an import declaration cannot sit inside a factory.
      return Some("member re-exports an external module's exports");
    }
    // The builtin asset and copy module types stand for an emitted file whose reference is
    // rewritten in `renderChunk`, relative to the chunk that prints it; copies in two carriers
    // would not agree.
    if self.plugin_driver.file_emitter.file_ref_for_module(&module.id).is_some() {
      return Some("member is an emitted asset");
    }
    None
  }

  /// Common chunks that dynamic entry modules' chunks were merged into, with those modules: every
  /// module that names the chunk in `entry_module_to_entry_chunk` is a dynamic entry (and no other
  /// kind of entry) placed in the chunk, whose namespace the chunk exports for the `import()` call
  /// sites.
  fn dynamic_entry_hosts(
    &self,
    chunk_graph: &ChunkGraph,
  ) -> FxHashMap<ChunkIdx, FxHashSet<ModuleIdx>> {
    let mut hosts: FxHashMap<ChunkIdx, FxHashSet<ModuleIdx>> = FxHashMap::default();
    let mut rejected = FxHashSet::default();
    for (&module_idx, &chunk_idx) in &chunk_graph.entry_module_to_entry_chunk {
      if !matches!(chunk_graph.chunk_table[chunk_idx].kind, ChunkKind::Common) {
        continue;
      }
      let is_dynamic_entry = self.link_output.entries.get(&module_idx).is_some_and(|entries| {
        entries.iter().all(|entry| matches!(entry.kind, EntryPointKind::DynamicImport))
      });
      let namespace_exported = chunk_graph
        .common_chunk_exported_facade_chunk_namespace
        .get(&chunk_idx)
        .is_some_and(|modules| modules.contains(&module_idx));
      if is_dynamic_entry
        && namespace_exported
        && chunk_graph.module_to_chunk[module_idx] == Some(chunk_idx)
      {
        hosts.entry(chunk_idx).or_default().insert(module_idx);
      } else {
        rejected.insert(chunk_idx);
      }
    }
    hosts.retain(|chunk_idx, _| !rejected.contains(chunk_idx));
    hosts
  }

  /// A declaration, or an import whose wrapper call (`require_x()`, `init_x()`) produces the
  /// bindings it imports. A bare import or an export star binds nothing of its own.
  fn stmt_only_initializes_bindings(module: &NormalModule, stmt_info: &StmtInfo) -> bool {
    let mut is_import = false;
    for rec_idx in &stmt_info.import_records {
      let rec = &module.import_records[*rec_idx];
      if !matches!(rec.kind, ImportKind::Import) {
        continue;
      }
      is_import = true;
      if rec.meta.contains(ImportRecordMeta::IsExportStar)
        || !module.named_imports.values().any(|named| named.record_idx == *rec_idx)
      {
        return false;
      }
    }
    is_import || !stmt_info.declared_symbols.is_empty()
  }

  fn foreign_exported_owner_chunks(
    &self,
    chunk_graph: &ChunkGraph,
    link_state: &CrossChunkLinkState,
  ) -> FxHashSet<ChunkIdx> {
    let mut owners = FxHashSet::default();
    for (chunk_idx, exported) in link_state.index_chunk_exported_symbols.iter_enumerated() {
      if chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx) {
        continue;
      }
      for symbol_ref in exported.keys() {
        let symbol_db = &self.link_output.symbol_db;
        let canonical_ref = symbol_db.canonical_ref_for(*symbol_ref);
        // An export of a CommonJS module's binding is a namespace alias: the file prints
        // `var x = ns.prop` and exports `x`, so the chunk declaring `ns` matters as much as the
        // symbol's own. Ownership is the chunk that prints the declaration, not the chunk of the
        // owning module: an order wrapper's interop symbols belong to the importing module but are
        // declared in the imported CommonJS module's chunk.
        let namespace_ref = symbol_db
          .get(canonical_ref)
          .namespace_alias
          .as_ref()
          .map(|alias| symbol_db.canonical_ref_for(alias.namespace_ref));
        for declared in std::iter::once(canonical_ref).chain(namespace_ref) {
          if let Some(owner_chunk) = link_state.symbol_chunk(declared, symbol_db)
            && owner_chunk != chunk_idx
          {
            owners.insert(owner_chunk);
          }
        }
      }
    }
    owners
  }

  /// The chunks holding an included module that uses direct `eval`.
  fn eval_files(&self, chunk_graph: &ChunkGraph) -> FxHashSet<ChunkIdx> {
    self
      .link_output
      .module_table
      .modules
      .iter()
      .filter_map(|module| module.as_normal())
      .filter(|module| self.link_output.metas[module.idx].is_included && module.meta.has_eval())
      .filter_map(|module| chunk_graph.module_to_chunk[module.idx])
      .collect()
  }

  fn eval_read_chunks(&self, chunk_graph: &ChunkGraph) -> FxHashSet<ChunkIdx> {
    let mut chunks = FxHashSet::default();
    let symbols = &self.link_output.symbol_db;
    for module in
      self.link_output.module_table.modules.iter().filter_map(|module| module.as_normal())
    {
      let meta = &self.link_output.metas[module.idx];
      if !meta.is_included || !module.meta.has_eval() {
        continue;
      }
      for (stmt_info_idx, stmt_info) in self.link_output.stmt_infos[module.idx].iter_enumerated() {
        if !meta.stmt_info_included.has_bit(stmt_info_idx) {
          continue;
        }
        for reference in &stmt_info.referenced_symbols {
          let symbol_ref = match reference {
            SymbolOrMemberExprRef::Symbol(symbol_ref) => Some(*symbol_ref),
            SymbolOrMemberExprRef::MemberExpr(member_expr) => {
              member_expr.represent_symbol_ref(&meta.resolved_member_expr_refs)
            }
          };
          if let Some(symbol_ref) = symbol_ref
            && let Some(owner_chunk) = chunk_graph.module_to_chunk
              [symbols.canonical_ref_resolving_namespace(symbol_ref).owner]
          {
            chunks.insert(owner_chunk);
          }
        }
      }
    }
    chunks
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn idx(raw: u32) -> ChunkIdx {
    ChunkIdx::from_raw(raw)
  }

  fn list(items: &[u32]) -> Vec<ChunkIdx> {
    items.iter().map(|i| idx(*i)).collect()
  }

  /// `records` are `(chunk, duplicated size, records it reads)`.
  fn over(records: &[(u32, u64, &[u32])], cycles: &[&[u32]], limit: u64) -> Vec<ChunkIdx> {
    let record_set = records.iter().map(|(record, ..)| idx(*record)).collect::<FxIndexSet<_>>();
    let sizes =
      records.iter().map(|(record, size, _)| (idx(*record), *size)).collect::<FxHashMap<_, _>>();
    let reads = records
      .iter()
      .map(|(record, _, read)| (idx(*record), list(read)))
      .collect::<FxHashMap<_, _>>();
    let cycles = cycles.iter().map(|cycle| list(cycle)).collect_vec();
    records_over_duplication_limit(
      &record_set,
      &cycles,
      |record| sizes[&record],
      |record| reads.get(&record),
      limit,
    )
  }

  #[test]
  fn a_record_at_the_limit_stays_a_file() {
    assert_eq!(over(&[(1, 100, &[]), (2, 99, &[])], &[], 100), list(&[1]));
  }

  #[test]
  fn a_record_read_by_an_over_limit_record_waits() {
    assert_eq!(over(&[(1, 100, &[2]), (2, 100, &[])], &[], 100), list(&[1]));
  }

  #[test]
  fn a_record_read_through_an_under_limit_record_waits() {
    assert_eq!(over(&[(1, 100, &[2]), (2, 10, &[3]), (3, 100, &[])], &[], 100), list(&[1]));
  }

  #[test]
  fn a_cycle_is_judged_on_its_summed_size_and_kept_whole() {
    // Neither member reaches the limit alone; together they do.
    assert_eq!(over(&[(1, 60, &[2]), (2, 60, &[1]), (3, 10, &[])], &[&[1, 2]], 100), list(&[1, 2]));
    assert_eq!(over(&[(1, 40, &[2]), (2, 40, &[1])], &[&[1, 2]], 100), list(&[]));
  }

  #[test]
  fn a_cycle_read_by_an_over_limit_record_waits() {
    assert_eq!(over(&[(1, 100, &[2]), (2, 60, &[3]), (3, 60, &[2])], &[&[2, 3]], 100), list(&[1]));
  }

  #[test]
  fn a_cycle_member_that_is_no_longer_a_record_is_left_out() {
    assert_eq!(over(&[(1, 60, &[])], &[&[1, 2]], 100), list(&[]));
  }
}
