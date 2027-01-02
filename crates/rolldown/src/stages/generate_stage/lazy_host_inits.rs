use std::hash::Hash;

use arcstr::ArcStr;
use oxc_index::IndexVec;
use rolldown_common::{
  Chunk, ChunkIdx, ChunkKind, ChunkModulesOrderBy, CrossChunkImportItem, ExportsKind, ImportKind,
  ImportRecordIdx, Module, ModuleIdx, NormalModule, NormalizedBundlerOptions, OutputExports,
  OutputFormat, PreliminaryFilename, ResolvedImportRecord, RuntimeHelper, StaticImport,
  StmtInfoIdx, UsedSymbolRefs, WrapKind,
};
use rolldown_error::{BuildDiagnostic, EventKind};
use rolldown_utils::{concat_string, dashmap::FxDashMap, make_unique_name::make_unique_name};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  chunk_graph::{ChunkGraph, LazyHostInit, LazyHostInitChunk, LazyHostInits},
  esm_init_obligations::{
    ObligationPurpose, WrappedEsmInitTarget, WrappedEsmInitTargetContext,
    collect_entry_reexported_wrapper_inits, collect_wrapped_esm_init_targets_for_import_record,
    record_is_init_obligation,
  },
  stages::link_stage::LinkStageOutput,
};

use super::{
  FinalEsmInitMetadata, GenerateStage, PreGeneratedChunkName,
  chunk_ext::{ChunkCreationReason, ChunkDebugExt},
  order_wrap_state::OrderWrapState,
};

/// Where an import of the importer runs, when the chunk of the importer loads
/// (`LazyHostInitPlanner::import_load_step`).
enum ImportLoadStep {
  /// While the chunk loads: at this position of its `static_imports`.
  AtLoad(usize),
  /// The import runs no code.
  NoCode,
  /// In the body of the chunk: the importer runs code for the import there, for example
  /// `init_x()`, `require_x()`, a read of a `default` getter, or the preparation of a deferred
  /// import.
  InBody,
}

/// What `GenerateStage::split_modules_before_deferred_imports` does with a common chunk that holds
/// deferred modules (`GenerateStage::modules_after_deferred_modules`).
enum HostSplit {
  /// The chunk runs no module at load after its first deferred module with an eager importer in
  /// another chunk.
  Keep,
  /// The modules that move to a new common chunk.
  Move(Vec<ModuleIdx>),
  /// The deferred modules that the chunk runs at load, at their place
  /// (`ChunkGraph::deferred_modules_run_at_load`).
  RunAtLoad(Vec<ModuleIdx>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HostPlacement {
  /// Move the modules as one synchronous block.
  Together,
  /// Give each module its own evaluation boundary in the loader.
  Separate,
}

/// An init of `LazyHostInitPlanner::add_declined_inits`, and the call that it moves out of the
/// body of its importer.
struct DeclinedInit {
  importer: ModuleIdx,
  stmt_idx: StmtInfoIdx,
  /// The position in the `static_imports` of the chunk of the import that the init follows.
  position: usize,
  /// The raw position in `static_imports` of the host chunk of `init.module`.
  chunk_pos: usize,
  init: LazyHostInit,
  moved_call: Option<(ModuleIdx, ModuleIdx)>,
}

impl DeclinedInit {
  fn as_stayed(&self) -> StayedInBody {
    StayedInBody {
      importer: self.importer,
      stmt_idx: self.stmt_idx,
      chunk_pos: self.chunk_pos,
      effective_pos: self.position,
    }
  }
}

/// An import in another chunk whose evaluation stays in the body of its importer only because of
/// `import defer`: either a deferred module that got no init, or a deferred import with top-level
/// await preparation (`__esmGather`).
struct StayedInBody {
  importer: ModuleIdx,
  stmt_idx: StmtInfoIdx,
  /// Raw position in `static_imports` of the target module's chunk (`0` if not statically imported).
  chunk_pos: usize,
  /// Effective position within `importer` (`max(last_position, chunk_pos)`).
  effective_pos: usize,
}

/// Tracks the minimum `chunk_pos` seen across distinct importers so any query can exclude its own
/// importer in O(1).
struct OtherImporterMinPos {
  first: Option<(usize, ModuleIdx)>,
  second: usize,
}

impl OtherImporterMinPos {
  fn new() -> Self {
    Self { first: None, second: usize::MAX }
  }

  fn record(&mut self, importer: ModuleIdx, pos: usize) {
    match self.first {
      Some((first_pos, first_imp)) if first_imp == importer => {
        if pos < first_pos {
          self.first = Some((pos, importer));
        }
      }
      Some((first_pos, _)) if pos < first_pos => {
        self.second = first_pos;
        self.first = Some((pos, importer));
      }
      None => self.first = Some((pos, importer)),
      Some(_) => self.second = self.second.min(pos),
    }
  }

  fn min_all(&self) -> usize {
    self.first.map_or(usize::MAX, |(pos, _)| pos)
  }

  fn min_excluding(&self, importer: ModuleIdx) -> usize {
    match self.first {
      Some((first_pos, first_imp)) if first_imp != importer => first_pos,
      Some(_) => self.second,
      None => usize::MAX,
    }
  }
}

/// Mutable state for a single online native-ESM depth-first walk from a non-leaf chunk root.
struct RootOrderWalk<'a, 'b> {
  planner: &'a LazyHostInitPlanner<'b>,
  chunk_idx: ChunkIdx,
  declined: &'a [DeclinedInit],
  other_by_stmt: &'a FxHashMap<(ModuleIdx, StmtInfoIdx), usize>,
  cands_by_stmt: &'a FxHashMap<(ModuleIdx, StmtInfoIdx), Vec<usize>>,
  tracked_by_module: &'a FxHashMap<ModuleIdx, Vec<StmtInfoIdx>>,
  tracked_ancestors: &'a FxHashSet<ModuleIdx>,
  visited: &'a mut FxHashSet<ModuleIdx>,
  active: &'a mut [bool],
  seen_stamp: &'a mut [usize],
  stamp: usize,
  remaining_cands: usize,
  min_pos: OtherImporterMinPos,
  newly_blocked: bool,
}

impl RootOrderWalk<'_, '_> {
  /// Preorder DFS matching ESM evaluation order from `cur`, crossing `chunk_idx` modules and
  /// tree-shaken barrel modules (`module_to_chunk == None`). Records stayed statements before each
  /// statement's intra-chunk imports and checks candidate statements after them so unfinished
  /// ancestors constrain descendants only for statements `<=` the active import statement. Skips
  /// subgraphs outside `tracked_ancestors` and stops once `remaining_cands` reaches zero.
  fn visit(&mut self, cur: ModuleIdx) {
    if self.remaining_cands == 0
      || !self.tracked_ancestors.contains(&cur)
      || !self.visited.insert(cur)
    {
      return;
    }
    let Some(module) = self.planner.link_output.module_table[cur].as_normal() else {
      return;
    };
    let has_tracked_child = module.import_records.iter().any(|rec| {
      self
        .planner
        .intra_chunk_import_target(self.chunk_idx, rec)
        .is_some_and(|t| t != cur && self.tracked_ancestors.contains(&t))
    });
    if !has_tracked_child {
      if let Some(tracked_stmts) = self.tracked_by_module.get(&cur) {
        for &s_idx in tracked_stmts {
          self.record_stmt_start(cur, s_idx);
          self.record_stmt_end(cur, s_idx);
          if self.remaining_cands == 0 {
            return;
          }
        }
      }
      return;
    }
    let mut in_stmt = vec![false; module.import_records.len()];
    for stmt_info in self.planner.link_output.stmt_infos[cur].iter() {
      for &rec_idx in &stmt_info.import_records {
        in_stmt[rec_idx.index()] = true;
      }
    }
    for (rec_idx, rec) in module.import_records.iter_enumerated() {
      if !in_stmt[rec_idx.index()]
        && let Some(target) = self.planner.intra_chunk_import_target(self.chunk_idx, rec)
      {
        self.visit(target);
        if self.remaining_cands == 0 {
          return;
        }
      }
    }
    let tracked_stmts = self.tracked_by_module.get(&cur).map(Vec::as_slice).unwrap_or(&[]);
    let mut tracked_pos = 0;
    for (s_idx, s_info) in self.planner.link_output.stmt_infos[cur].iter_enumerated() {
      let is_tracked = tracked_stmts.get(tracked_pos) == Some(&s_idx);
      if is_tracked {
        tracked_pos += 1;
        self.record_stmt_start(cur, s_idx);
      }
      for &rec_idx in &s_info.import_records {
        if let Some(target) =
          self.planner.intra_chunk_import_target(self.chunk_idx, &module.import_records[rec_idx])
        {
          self.visit(target);
          if self.remaining_cands == 0 {
            return;
          }
        }
      }
      if is_tracked {
        self.record_stmt_end(cur, s_idx);
        if self.remaining_cands == 0 {
          return;
        }
      }
    }
    debug_assert_eq!(tracked_pos, tracked_stmts.len());
  }

  fn record_stmt_start(&mut self, cur: ModuleIdx, s_idx: StmtInfoIdx) {
    if let Some(&chunk_pos) = self.other_by_stmt.get(&(cur, s_idx)) {
      self.min_pos.record(cur, chunk_pos);
    }
  }

  fn record_stmt_end(&mut self, cur: ModuleIdx, s_idx: StmtInfoIdx) {
    let Some(cand_indices) = self.cands_by_stmt.get(&(cur, s_idx)) else {
      return;
    };
    for &cand_idx in cand_indices {
      if !self.active[cand_idx] {
        continue;
      }
      self.seen_stamp[cand_idx] = self.stamp;
      self.remaining_cands -= 1;
      let cand = &self.declined[cand_idx];
      if cand.position >= self.min_pos.min_excluding(cand.importer) {
        self.active[cand_idx] = false;
        self.newly_blocked = true;
        // Every later distinct-importer candidate on this walk (and every unvisited candidate if
        // the walk runs to completion) executes after `cand` starts, so propagating `cand`
        // collapses same-root fixed-point chains into one pass.
        self.min_pos.record(cand.importer, cand.chunk_pos);
      }
    }
  }
}

impl GenerateStage<'_> {
  /// The host of a deferred module loads without running the module
  /// (`ChunkGraph::deferred_init_host`): the lazy host of the module, or a common chunk. Thus an
  /// eager importer in another chunk calls `init_x()` in its body. The imports of a chunk run
  /// before its body, so the module then runs after the later static imports of the importer:
  /// `import './x.js'; import './y.js'` runs `y` first. Here, a chunk with such an importer
  /// initializes the module right after its import of the host. In `esm` output, an init chunk
  /// with no modules imports `init_x` from the host and calls it, and the chunk imports the init
  /// chunk right after the host. In `cjs` output, the chunk calls `require_x.init_x()` after the
  /// `require()` of the host. The importer then does not call `init_x()` in its body. Adjacent
  /// synchronous init calls in `esm` output that share the same host, consumer chunks, and
  /// contiguous order coalesce into a single init chunk (`coalesce_adjacent_lazy_host_inits`).
  ///
  /// The init then runs before the body of the chunk, so each step that runs before the module in
  /// native ESM must also run before the init:
  /// - Only the first module of the body that runs code takes part. A wrapped importer calls
  ///   `init_x()` in its own init function, and a deferred-only importer has no call.
  /// - Each earlier import of the importer must run while the chunk loads (`import_load_step`).
  ///   When the import of an earlier module comes after the import of the host, the init runs
  ///   after that import: in `import './a1.js'; import './w.js'; import './a2.js'`, with `a1` and
  ///   `a2` in one common host and `w` in another chunk, the init of `a2` runs after the import of
  ///   `w`. An import that runs code in the body stops the plan for the later hosts of the
  ///   importer: a module of the same chunk, a CommonJS module that a getter runs, an init function
  ///   that the importer calls for a module behind an unwrapped re-export, and the preparation of a
  ///   deferred import with top-level await (`__esmGather`).
  /// - A chunk initializes a module only when its wrapper is not a no-op (`init_is_noop`) and
  ///   either a static import of the chunk after the init can run new code at load or an earlier
  ///   static import loads a split async group chunk (`summarize_chunk_load`). Otherwise the call
  ///   in the body runs in the same order.
  /// - The host must not import the chunk, directly or through other chunks. In such a cycle, the
  ///   module can read bindings of the chunk before its body runs.
  /// - With `strictExecutionOrder`, only with `preserveModules`. Without it, a module of a common
  ///   chunk runs when an init function calls it, so the order wrappers already call `init_x()` in
  ///   the order of the imports. With it, each file calls the init function of its own module at
  ///   load, so an importer with an order wrapper also runs when its chunk loads. Such an importer
  ///   keeps its call: in a cycle, another module can call its init function before its chunk
  ///   imports the init chunk. A common chunk that holds an entry module is not a host there
  ///   (`LazyHostInitPlanner::init_host`).
  /// - Not with `inlineChunks`: a file can run the modules of the records that
  ///   it carries.
  ///
  /// When the first two rules decline an importer, the call in its body can run the module after
  /// code of a later static import of the chunk. The chunk then initializes the module at the
  /// place of the plan anyway, as the build without `import defer` does
  /// (`LazyHostInitPlanner::add_declined_inits`).
  ///
  /// Call it after the cross-chunk links and the export modes are final: it reads
  /// `static_imports`, `imports_from_other_chunks` and `output_exports`. The init chunks need
  /// names, so call it before the chunks get their names.
  /// See internal-docs/import-defer/implementation.md ("Init after the import of a host").
  pub fn plan_lazy_host_inits(
    &self,
    chunk_graph: &mut ChunkGraph,
    order_state: &OrderWrapState,
    used_symbol_refs: &UsedSymbolRefs,
    final_esm_init_metadata: &FinalEsmInitMetadata,
  ) {
    if !self.options.experimental.is_import_defer_enabled()
      || (self.options.is_strict_execution_order_enabled() && !self.options.preserve_modules)
      || self.options.is_dev_mode_enabled()
      || self.options.inline_common_chunks.is_some()
      || !matches!(self.options.format, OutputFormat::Esm | OutputFormat::Cjs)
    {
      return;
    }
    let planner = LazyHostInitPlanner {
      link_output: self.link_output,
      options: self.options,
      chunk_graph,
      order_state,
      used_symbol_refs,
      final_esm_init_metadata,
      reverse_static_imports: IndexVec::new(),
      runs_only_declarations: IndexVec::new(),
      runs_code_at_load: FxHashSet::default(),
      can_suspend_at_load: FxHashSet::default(),
      loads_tla_at_load: FxHashSet::default(),
      loads_split_async_group: FxHashSet::default(),
      wrapped_without_defer: FxHashSet::default(),
    };
    chunk_graph.lazy_host_inits = planner.plan();
    if matches!(self.options.format, OutputFormat::Esm) {
      self.add_lazy_host_init_chunks(chunk_graph, order_state);
    }
  }

  /// Only the first module of the body of a chunk can take part in `plan_lazy_host_inits`: an init
  /// before the body also runs before each earlier module of the body. In `import './x.js'; import
  /// './a.js'; import './y.js'`, native ESM runs `x`, `a`, `y`. When `x` is in the chunk of the
  /// importer, and `a` is a deferred module in another chunk, the chunk runs `y`, `x`, `a`. Here,
  /// the modules of the body before the importer move to a new common chunk. The chunk imports the
  /// new chunk at its first import of them, so the plan can then initialize `a` after the import
  /// of its host: `x`, `a`, `y`. The same holds for `import './a.js'; import './x.js'; import
  /// './y.js'`: `a`, `x`, `y`.
  ///
  /// The importer is the first module of the body with an import of a deferred module in another
  /// chunk. A chunk splits only when the moved modules cannot read the chunk at load, and keep
  /// their order among the other imports of the chunk:
  /// - The moved modules do not import the other modules of the chunk, have no top-level await and
  ///   use no runtime helper.
  /// - The walk of the import ranks (`chunk_import_ranks`) visits the moved modules as one block
  ///   (`split_keeps_import_order`).
  /// - No import of the importer before the import of `a` calls an init function in the body. The
  ///   plan stops at such an import.
  /// - A later import of the importer can run code at load: an import of another chunk or an
  ///   external. Before a later import of a module of the chunk,
  ///   `ensure_lazy_module_initialization_order` already calls `init_a()`.
  ///
  /// Before that, a common host gives up its later modules, or runs its deferred modules at load
  /// (`modules_after_deferred_modules`).
  ///
  /// Call it after the modules have their chunks, and before the chunk modules are sorted.
  /// See internal-docs/import-defer/implementation.md ("Split before a deferred import").
  pub(super) fn split_modules_before_deferred_imports(&mut self, chunk_graph: &mut ChunkGraph) {
    let options = self.options;
    if !options.experimental.is_import_defer_enabled()
      || options.is_strict_execution_order_enabled()
      || options.preserve_modules
      || options.is_dev_mode_enabled()
      || options.inline_common_chunks.is_some()
      || options.code_splitting.is_disabled()
      || !matches!(options.format, OutputFormat::Esm | OutputFormat::Cjs)
      || !self.link_output.metas.iter().any(|meta| meta.wrapped_by_import_defer)
    {
      return;
    }
    let eagerly_imported = self.deferred_modules_with_eager_importers(chunk_graph);
    if eagerly_imported.is_empty() {
      return;
    }
    // `split_keeps_import_order` reads the chunk modules in execution order.
    let module_id_order =
      matches!(options.experimental.chunk_modules_order, Some(ChunkModulesOrderBy::ModuleId));
    // The common hosts first, so that the importers see the final chunk of each module.
    let host_splits = chunk_graph
      .chunk_table
      .iter_enumerated()
      .map(|(chunk_idx, _)| {
        let split = self.modules_after_deferred_modules(
          chunk_graph,
          chunk_idx,
          &eagerly_imported,
          !module_id_order,
        );
        (chunk_idx, split)
      })
      .collect::<Vec<_>>();
    let mut grouped_inits = FxHashSet::default();
    for (chunk_idx, split) in host_splits {
      match split {
        HostSplit::Keep => {}
        HostSplit::Move(moved) => {
          self.move_host_modules(chunk_graph, chunk_idx, &moved, HostPlacement::Together);
        }
        HostSplit::RunAtLoad(modules)
          if chunk_graph.chunk_table[chunk_idx].chunk_reason_type.group_index().is_some() =>
        {
          grouped_inits.extend(modules);
        }
        HostSplit::RunAtLoad(modules) => chunk_graph.deferred_modules_run_at_load.extend(modules),
      }
    }
    self.plan_grouped_run_at_load(chunk_graph, grouped_inits);
    if module_id_order {
      return;
    }
    let splits = chunk_graph
      .chunk_table
      .iter_enumerated()
      .filter_map(|(chunk_idx, _)| {
        self.modules_before_deferred_import(chunk_graph, chunk_idx).map(|moved| (chunk_idx, moved))
      })
      .collect::<Vec<_>>();
    for (chunk_idx, moved) in splits {
      self.move_host_modules(chunk_graph, chunk_idx, &moved, HostPlacement::Together);
    }
  }

  /// Prefer to keep the manual group together. A deferred request can put a wrapper before the eager
  /// members of its group in chunk order, even when every eager importer needs it *after* them.
  /// In that case leave the init with the importer. Loading the group from another entry then
  /// only runs its eager members. See internal-docs/import-defer/implementation.md.
  fn plan_grouped_run_at_load(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    mut candidates: FxHashSet<ModuleIdx>,
  ) {
    if candidates.is_empty() {
      return;
    }
    let runtime = self.link_output.runtime.id();
    let mut group_sizes = FxHashMap::default();
    for &idx in &candidates {
      let group = chunk_graph.module_to_chunk[idx].expect("candidate has a host");
      group_sizes.entry(group).or_insert_with(|| {
        chunk_graph.chunk_table[group]
          .modules
          .iter()
          .filter(|&&m| {
            m != runtime && matches!(self.link_output.metas[m].wrap_kind(), WrapKind::None)
          })
          .count()
      });
    }
    // The ordinal in this flattened list is the entry bit assigned by `init_entry_point`.
    let eager_entries: Vec<_> = self
      .link_output
      .entries
      .values()
      .flatten()
      .map(|entry| entry.is_eagerly_requested(&self.link_output.module_table.modules))
      .collect();
    let mut entry_flags = eager_entries.as_slice();
    let mut seen_eagerly = FxHashSet::default();
    let mut early_entries = FxHashMap::<ModuleIdx, usize>::default();
    for (&root, entries) in &self.link_output.entries {
      let (flags, rest) = entry_flags.split_at(entries.len());
      entry_flags = rest;
      let eager_count = flags.iter().filter(|&&eager| eager).count();
      let mut remaining = group_sizes.clone();
      for idx in self.expected_order_for_root(root, false) {
        let Some(count) =
          chunk_graph.module_to_chunk[idx].and_then(|group| remaining.get_mut(&group))
        else {
          continue;
        };
        if idx != runtime && matches!(self.link_output.metas[idx].wrap_kind(), WrapKind::None) {
          *count -= 1;
        } else if candidates.contains(&idx) {
          seen_eagerly.insert(idx);
          if *count != 0 {
            chunk_graph.deferred_modules_run_at_load.insert(idx);
            if eager_count != 0 {
              *early_entries.entry(idx).or_default() += eager_count;
            }
          }
        }
      }
    }
    // Keep the original placement when no eager entry walk reached the candidate.
    candidates.retain(|idx| !seen_eagerly.contains(idx));
    chunk_graph.deferred_modules_run_at_load.extend(candidates);

    let mut consumer_counts = FxHashMap::default();
    let mut conflicts = early_entries
      .into_iter()
      .filter_map(|(idx, count)| {
        let group = chunk_graph.module_to_chunk[idx]?;
        let consumers = consumer_counts.entry(group).or_insert_with(|| {
          chunk_graph.chunk_table[group]
            .bits
            .index_of_one()
            .filter(|&bit| eager_entries[bit as usize])
            .count()
        });
        (count < *consumers).then_some(group)
      })
      .collect::<Vec<_>>();
    conflicts.sort_unstable();
    conflicts.dedup();
    for group in conflicts {
      self.split_conflicting_defer_group(chunk_graph, group);
    }
  }

  /// The group's global init would also evaluate the candidate in an entry that defers it or
  /// requests it later. Keep the wrapped members together. Give the remaining eager members
  /// independent files so the loader can run them in each entry's request order, even with TLA.
  fn split_conflicting_defer_group(&mut self, chunk_graph: &mut ChunkGraph, group: ChunkIdx) {
    let chunk = &chunk_graph.chunk_table[group];
    let runtime = self.link_output.runtime.id();
    let mut moved: Vec<_> = chunk
      .modules
      .iter()
      .copied()
      .filter(|&idx| idx != runtime && self.link_output.metas[idx].wrap_kind().is_none())
      .collect();
    if !self.host_can_move(chunk_graph, group, &moved, HostPlacement::Separate) {
      return;
    }
    moved.sort_unstable_by_key(|&idx| self.link_output.module_table[idx].exec_order());
    let group_name = chunk.name.as_deref().expect("a manual group has a name");
    let module =
      self.link_output.module_table[moved[0]].as_normal().expect("a chunk member is internal");
    let message = format!(
      "Code splitting group `{group_name}` uses separate chunks for its eager modules because its entries require different evaluation orders with `import defer`."
    );
    self.link_output.diagnostics.push(
      BuildDiagnostic::oxc_error(
        module.ecma_view.source.clone(),
        module.id.to_string(),
        String::new(),
        message,
        vec![],
        EventKind::UnsupportedFeatureError,
      )
      .with_severity_warning(),
    );
    for idx in &chunk.modules {
      chunk_graph.deferred_modules_run_at_load.remove(idx);
    }
    self.move_host_modules(chunk_graph, group, &moved, HostPlacement::Separate);
    for idx in moved {
      if self.link_output.metas[idx].is_tla_or_contains_tla_dependency {
        chunk_graph.split_async_group_chunks.insert(chunk_graph.module_to_chunk[idx].unwrap());
      }
    }
  }

  /// The new common chunks inherit the entry bits of the old chunk. Keep runtime helpers that
  /// its remaining modules need, including `ExportAll` for eliminated facades.
  pub(super) fn move_host_modules(
    &self,
    chunk_graph: &mut ChunkGraph,
    chunk_idx: ChunkIdx,
    moved: &[ModuleIdx],
    placement: HostPlacement,
  ) {
    let metas = &self.link_output.metas;
    let old = &mut chunk_graph.chunk_table[chunk_idx];
    let bits = old.bits.clone();
    let input_base = old.input_base.clone();
    let moved_set = moved.iter().copied().collect::<FxHashSet<_>>();
    old.modules.retain(|idx| !moved_set.contains(idx));
    let helpers_of = |modules: &[ModuleIdx]| {
      modules
        .iter()
        .fold(RuntimeHelper::empty(), |helpers, &idx| helpers | metas[idx].depended_runtime_helper)
    };
    let moved_only = helpers_of(moved).difference(helpers_of(&old.modules));
    old.depended_runtime_helper.remove(moved_only.difference(RuntimeHelper::ExportAll));

    let chunk_size = match placement {
      HostPlacement::Together => moved.len(),
      HostPlacement::Separate => 1,
    };
    for members in moved.chunks(chunk_size) {
      let mut split =
        Chunk::new(None, None, bits.clone(), vec![], ChunkKind::Common, input_base.clone(), None);
      split.add_creation_reason(
        ChunkCreationReason::CommonChunk { bits: &bits, link_output: self.link_output },
        self.options,
      );
      let split_idx = chunk_graph.add_chunk(split);
      for &idx in members {
        chunk_graph.add_module_to_chunk(idx, split_idx, metas[idx].depended_runtime_helper);
      }
    }
  }

  /// The deferred modules with a kept eager import from a module with no wrapper in another chunk
  /// than their host (`ChunkGraph::deferred_init_host`). `plan_lazy_host_inits` can initialize
  /// such a module after the import of its host.
  fn deferred_modules_with_eager_importers(
    &self,
    chunk_graph: &ChunkGraph,
  ) -> FxHashSet<ModuleIdx> {
    let metas = &self.link_output.metas;
    let mut result = FxHashSet::default();
    for module in self.link_output.module_table.modules.iter().filter_map(|m| m.as_normal()) {
      let meta = &metas[module.idx];
      let Some(chunk_idx) = chunk_graph.module_to_chunk[module.idx] else { continue };
      if !matches!(meta.wrap_kind(), WrapKind::None) {
        continue;
      }
      for rec in &module.import_records {
        let Some(target_idx) = rec.resolved_module else { continue };
        if rec.kind == ImportKind::Import
          && !rec.is_defer_phase()
          && meta.load_dependencies.contains(&target_idx)
          && chunk_graph
            .deferred_init_host(target_idx, &metas[target_idx])
            .is_some_and(|host_idx| host_idx != chunk_idx)
        {
          result.insert(target_idx);
        }
      }
    }
    result
  }

  /// A common host can hold a deferred module `a` and a module `w` that runs at load. The host
  /// then runs `w` when it loads, before the init after the import of the host. In `import
  /// './a.js'; import './w.js'`, native ESM runs `a`, then `w`. Here, the modules of the host that
  /// run at load and come after its first deferred module in execution order move to a new common
  /// chunk. The importers load the new chunk at their first import of its modules, so `b` runs
  /// `a`, then `w`. A deferred-only importer loads both chunks and runs only `w`. The earlier
  /// modules stay: the host runs them at load, before `a` in the same order as the build without
  /// `import defer`. The first deferred module counts only with an eager importer in another chunk
  /// (`deferred_modules_with_eager_importers`).
  ///
  /// The host splits only when the move keeps the load of each part:
  /// - `chunkModulesOrder` is not `module-id` (`can_move`), and the chunk is not the chunk of a
  ///   code splitting group.
  /// - Each later deferred module of the host comes before all moved modules or after all of them.
  ///   The importers load the new chunk at one place, so in `import './a1.js'; import './w1.js';
  ///   import './a2.js'; import './w2.js'`, no init of `a2` runs between `w1` and `w2`.
  /// - The modules that stay do not import the moved modules: else the host loads the new chunk.
  /// - No dynamic import goes from one part to the other.
  /// - The moved modules have no top-level await, and the chunk does not keep their exports for a
  ///   facade.
  ///
  /// Else the host runs at load, at their place, its deferred modules that come before a module
  /// that it runs at load (`ChunkGraph::deferred_modules_run_at_load`). The build without `import
  /// defer` runs them there too, so the importers keep the order of that build. A deferred-only
  /// importer then also runs them at load.
  fn modules_after_deferred_modules(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    eagerly_imported: &FxHashSet<ModuleIdx>,
    can_move: bool,
  ) -> HostSplit {
    let link_output = &*self.link_output;
    let module_table = &link_output.module_table;
    let metas = &link_output.metas;
    let chunk = &chunk_graph.chunk_table[chunk_idx];
    if !matches!(chunk.kind, ChunkKind::Common) || !chunk_graph.chunk_is_live(chunk_idx) {
      return HostSplit::Keep;
    }
    let exec_order = |module_idx: ModuleIdx| module_table[module_idx].exec_order();
    let mut deferred = chunk
      .modules
      .iter()
      .copied()
      .filter(|&module_idx| {
        eagerly_imported.contains(&module_idx)
          && chunk_graph.deferred_init_host(module_idx, &metas[module_idx]) == Some(chunk_idx)
      })
      .collect::<Vec<_>>();
    deferred.sort_unstable_by_key(|&module_idx| exec_order(module_idx));
    let Some(&first_deferred) = deferred.first() else { return HostSplit::Keep };
    let runtime_idx = link_output.runtime.id();
    let mut moved = chunk
      .modules
      .iter()
      .copied()
      .filter(|&module_idx| {
        module_idx != runtime_idx
          && matches!(metas[module_idx].wrap_kind(), WrapKind::None)
          && exec_order(module_idx) > exec_order(first_deferred)
      })
      .collect::<Vec<_>>();
    moved.sort_unstable_by_key(|&module_idx| exec_order(module_idx));
    let (Some(&first_moved), Some(&last_moved)) = (moved.first(), moved.last()) else {
      return HostSplit::Keep;
    };
    let (first_moved, last_moved) = (exec_order(first_moved), exec_order(last_moved));
    let one_place = deferred[1..].iter().all(|&module_idx| {
      let order = exec_order(module_idx);
      order < first_moved || order > last_moved
    });
    if can_move
      && one_place
      && chunk.chunk_reason_type.group_index().is_none()
      && self.host_can_move(chunk_graph, chunk_idx, &moved, HostPlacement::Together)
    {
      return HostSplit::Move(moved);
    }
    deferred.retain(|&module_idx| exec_order(module_idx) < last_moved);
    HostSplit::RunAtLoad(deferred)
  }

  /// Whether the moved modules of `modules_after_deferred_modules` can leave the host and keep the
  /// load of each part.
  fn host_can_move(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    moved: &[ModuleIdx],
    placement: HostPlacement,
  ) -> bool {
    let link_output = &*self.link_output;
    let module_table = &link_output.module_table;
    let metas = &link_output.metas;
    let chunk = &chunk_graph.chunk_table[chunk_idx];
    let moved_set = moved.iter().copied().collect::<FxHashSet<_>>();
    if moved.is_empty()
      || (placement == HostPlacement::Separate
        && moved.iter().any(|idx| link_output.entries.contains_key(idx)))
      || (placement == HostPlacement::Together
        && moved.iter().any(|&module_idx| metas[module_idx].is_tla_or_contains_tla_dependency))
      || chunk_graph
        .merged_emitted_entries()
        .any(|(module_idx, host)| host == chunk_idx && moved_set.contains(&module_idx))
      || chunk_graph
        .common_chunk_exported_facade_chunk_namespace
        .get(&chunk_idx)
        .is_some_and(|modules| !modules.is_disjoint(&moved_set))
    {
      return false;
    }
    let mut importees = vec![];
    for &module_idx in &chunk.modules {
      let Some(module) = module_table[module_idx].as_normal() else { continue };
      let is_moved = moved_set.contains(&module_idx);
      if module.import_records.iter().any(|rec| {
        rec.kind.is_dynamic()
          && rec.resolved_module.is_some_and(|target_idx| {
            chunk_graph.module_to_chunk[target_idx] == Some(chunk_idx)
              && target_idx != module_idx
              && (moved_set.contains(&target_idx) != is_moved
                || (is_moved && placement == HostPlacement::Separate))
          })
      }) {
        return false;
      }
      if !is_moved || placement == HostPlacement::Separate {
        self.push_kept_static_importees(module_idx, &mut importees);
        // Keep cycles within one file. On a back edge the dependency follows its importer in
        // execution order. A module that stays must also keep its eager imports in the host.
        if importees.drain(..).any(|importee| {
          moved_set.contains(&importee)
            && (!is_moved
              || (importee != module_idx
                && module_table[importee].exec_order() > module.exec_order))
        }) {
          return false;
        }
      }
    }
    true
  }

  /// The modules that `split_modules_before_deferred_imports` moves out of the chunk, in execution
  /// order: the modules of the body before the importer.
  fn modules_before_deferred_import(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
  ) -> Option<Vec<ModuleIdx>> {
    let link_output = &*self.link_output;
    let module_table = &link_output.module_table;
    let metas = &link_output.metas;
    let chunk = &chunk_graph.chunk_table[chunk_idx];
    if !chunk_graph.chunk_is_live(chunk_idx)
      || chunk.chunk_reason_type.group_index().is_some()
      || chunk.modules.contains(&link_output.runtime.id())
    {
      return None;
    }
    let exec_order = |module_idx: ModuleIdx| module_table[module_idx].exec_order();
    // The first module of the walk of `chunk_import_ranks`.
    let lead = match chunk.kind {
      ChunkKind::EntryPoint { module, .. } => module,
      ChunkKind::Common => {
        chunk.modules.iter().copied().max_by_key(|&module_idx| exec_order(module_idx))?
      }
    };
    // The entry module of a facade is in another chunk.
    if chunk_graph.module_to_chunk[lead] != Some(chunk_idx) {
      return None;
    }
    // The body in the order of `sort_chunk_modules`, and the importer: the first module of the
    // body with an import of a deferred module in another chunk.
    let mut body = chunk
      .modules
      .iter()
      .copied()
      .filter(|&module_idx| matches!(metas[module_idx].wrap_kind(), WrapKind::None))
      .collect::<Vec<_>>();
    body.sort_unstable_by_key(|&module_idx| exec_order(module_idx));
    let (position, host_idx) = body.iter().enumerate().find_map(|(position, &module_idx)| {
      self
        .first_deferred_import_host(chunk_graph, chunk_idx, module_idx)
        .map(|host| (position, host))
    })?;
    let importer_idx = body[position];
    let moved = body[..position].to_vec();
    let moved_set = moved.iter().copied().collect::<FxHashSet<_>>();
    if moved.is_empty()
      || metas[importer_idx].is_tla_or_contains_tla_dependency
      || chunk_graph
        .merged_emitted_entries()
        .any(|(module_idx, host)| host == chunk_idx && moved_set.contains(&module_idx))
      || chunk_graph
        .common_chunk_exported_facade_chunk_namespace
        .get(&chunk_idx)
        .is_some_and(|modules| !modules.is_disjoint(&moved_set))
    {
      return None;
    }
    // Each import of the importer before the import of the host must run at load after the
    // split, and a later import must run code at load.
    let importer = module_table[importer_idx].as_normal()?;
    let load_dependencies = &metas[importer_idx].load_dependencies;
    let mut host_seen = false;
    let mut earlier_import_moves = false;
    let mut later_import_runs_code = false;
    for rec in &importer.import_records {
      if rec.kind != ImportKind::Import {
        continue;
      }
      let Some(target_idx) = rec.resolved_module else { continue };
      if rec.is_defer_phase() {
        // The body prepares a deferred import of a module with top-level await, so the plan stops
        // there (`deferred_import_has_preparation`).
        if !host_seen && metas[target_idx].is_tla_or_contains_tla_dependency {
          return None;
        }
        continue;
      }
      // Tree shaking keeps an import when its module is in `load_dependencies`, also when it keeps
      // no statement of the import, as for `import './x.js'` (`push_kept_static_importees`).
      if !load_dependencies.contains(&target_idx) {
        continue;
      }
      let target_chunk_idx = chunk_graph.module_to_chunk[target_idx];
      if host_seen {
        // A later import of a module of the chunk needs no split:
        // `ensure_lazy_module_initialization_order` moves the init call before that module.
        later_import_runs_code |= match target_chunk_idx {
          Some(target_chunk_idx) => target_chunk_idx != chunk_idx && target_chunk_idx != host_idx,
          None => module_table[target_idx].is_external(),
        };
        continue;
      }
      match target_chunk_idx {
        Some(target_chunk_idx) if target_chunk_idx == chunk_idx => {
          if !moved_set.contains(&target_idx) {
            return None;
          }
          earlier_import_moves = true;
        }
        Some(target_chunk_idx) => {
          let target_meta = &metas[target_idx];
          if chunk_graph.deferred_init_host(target_idx, target_meta) == Some(target_chunk_idx) {
            host_seen = true;
          } else if !matches!(target_meta.wrap_kind(), WrapKind::None) {
            // The body calls the init function of the module, so the plan stops there.
            return None;
          }
        }
        None if module_table[target_idx].is_external() => {}
        None => return None,
      }
    }
    if !later_import_runs_code {
      return None;
    }
    // The moved modules must not read the chunk at load.
    let mut importees = vec![];
    for &module_idx in &moved {
      let meta = &metas[module_idx];
      if !meta.depended_runtime_helper.is_empty() || meta.is_tla_or_contains_tla_dependency {
        return None;
      }
      // A dynamic import of a module of the chunk can read its namespace in the chunk.
      let module = module_table[module_idx].as_normal()?;
      if module.import_records.iter().any(|rec| {
        rec.kind.is_dynamic()
          && rec
            .resolved_module
            .is_some_and(|target_idx| chunk_graph.module_to_chunk[target_idx] == Some(chunk_idx))
      }) {
        return None;
      }
      self.push_kept_static_importees(module_idx, &mut importees);
      if importees.drain(..).any(|importee| {
        chunk_graph.module_to_chunk[importee] == Some(chunk_idx) && !moved_set.contains(&importee)
      }) {
        return None;
      }
    }
    self
      .split_keeps_import_order(
        chunk_graph,
        chunk_idx,
        lead,
        &moved_set,
        host_idx,
        earlier_import_moves,
      )
      .then_some(moved)
  }

  /// The chunk of the first kept eager import of a deferred module in another chunk
  /// (`ChunkGraph::deferred_init_host`).
  fn first_deferred_import_host(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    module_idx: ModuleIdx,
  ) -> Option<ChunkIdx> {
    let module = self.link_output.module_table[module_idx].as_normal()?;
    let metas = &self.link_output.metas;
    let load_dependencies = &metas[module_idx].load_dependencies;
    module.import_records.iter().find_map(|rec| {
      let target_idx = rec.resolved_module?;
      if rec.kind != ImportKind::Import
        || rec.is_defer_phase()
        || !load_dependencies.contains(&target_idx)
      {
        return None;
      }
      chunk_graph
        .deferred_init_host(target_idx, &metas[target_idx])
        .filter(|&host_idx| host_idx != chunk_idx)
    })
  }

  /// The walk of `chunk_import_ranks` for the chunk after the split, where the moved modules are
  /// in a new chunk. The new chunk gets its rank at the first moved module that the walk visits.
  /// The order is kept when:
  /// - the moved modules that the walk visits are one block: the walk visits no other chunk or
  ///   external for the first time between them;
  /// - the new chunk comes before the host when an earlier import of the importer moves, so that
  ///   the plan takes the importer;
  /// - the moved modules that the walk visits lead to all moved modules;
  /// - in a common chunk, the walk visits each module that stays. Else the chunk sorts its imports
  ///   by execution order only.
  fn split_keeps_import_order(
    &self,
    chunk_graph: &ChunkGraph,
    chunk_idx: ChunkIdx,
    lead: ModuleIdx,
    moved: &FxHashSet<ModuleIdx>,
    host_idx: ChunkIdx,
    earlier_import_moves: bool,
  ) -> bool {
    let module_table = &self.link_output.module_table;
    let chunk = &chunk_graph.chunk_table[chunk_idx];
    let mut remaining = chunk
      .modules
      .iter()
      .copied()
      .filter(|module_idx| !moved.contains(module_idx))
      .collect::<Vec<_>>();
    remaining.sort_unstable_by_key(|&module_idx| module_table[module_idx].exec_order());
    let mut stack = match chunk.kind {
      ChunkKind::EntryPoint { .. } => {
        remaining.iter().rev().copied().chain(std::iter::once(lead)).collect::<Vec<_>>()
      }
      ChunkKind::Common => vec![lead],
    };
    let mut visited = FxHashSet::default();
    let mut ranked_chunks = FxHashSet::default();
    let mut roots = vec![];
    let mut block_ended = false;
    let mut host_ranked = false;
    let mut walked = 0;
    let mut importees = vec![];
    while let Some(module_idx) = stack.pop() {
      if !visited.insert(module_idx) {
        continue;
      }
      if moved.contains(&module_idx) {
        if block_ended || (roots.is_empty() && earlier_import_moves && host_ranked) {
          return false;
        }
        roots.push(module_idx);
        continue;
      }
      match chunk_graph.module_to_chunk[module_idx] {
        Some(importee) if importee != chunk_idx => {
          if ranked_chunks.insert(importee) {
            block_ended |= !roots.is_empty();
            host_ranked |= importee == host_idx;
          }
        }
        Some(_) => {
          walked += 1;
          self.push_kept_static_importees(module_idx, &mut importees);
          stack.extend(importees.drain(..).rev());
        }
        None => {
          // `visited` makes each external a first visit.
          if module_table[module_idx].is_external() {
            block_ended |= !roots.is_empty();
          }
        }
      }
    }
    if matches!(chunk.kind, ChunkKind::Common) && walked < remaining.len() {
      return false;
    }
    // The moved modules that the roots lead to.
    let mut reached = FxHashSet::default();
    while let Some(module_idx) = roots.pop() {
      if !reached.insert(module_idx) {
        continue;
      }
      self.push_kept_static_importees(module_idx, &mut importees);
      roots.extend(importees.drain(..).filter(|importee| moved.contains(importee)));
    }
    reached.len() == moved.len()
  }

  /// `esm` output: adds the init chunks for `inits_by_chunk`. Adjacent synchronous init calls that
  /// share the same host, the exact same set of consumer chunks, and the same contiguous order in
  /// every consumer (within the same `LazyHostInit::after` slot) coalesce into a single init chunk.
  /// Asynchronous (`tla_tainted`) init calls stay in their own init chunks so sibling top-level
  /// awaits remain concurrent and synchronous errors before an `await` do not turn asynchronous.
  ///
  /// Each consumer chunk imports the init chunk right after `LazyHostInit::after`, and after any
  /// earlier init chunks there. An init chunk is a common chunk with no modules, so the naming,
  /// the plugin hooks, the hashes and the minifier handle it as any other chunk. It is last in
  /// `sorted_chunk_idx_vec`, so the other chunks keep their names.
  fn add_lazy_host_init_chunks(&self, chunk_graph: &mut ChunkGraph, order_state: &OrderWrapState) {
    let symbol_db = &self.link_output.symbol_db;
    let mut importers = chunk_graph
      .lazy_host_inits
      .inits_by_chunk
      .iter()
      .map(|(chunk_idx, inits)| (*chunk_idx, inits.clone()))
      .collect::<Vec<_>>();
    importers.sort_unstable_by_key(|(chunk_idx, _)| *chunk_idx);

    let next_in_run = self.coalesce_adjacent_lazy_host_inits(&importers, order_state);

    let mut init_chunk_by_head: FxHashMap<ModuleIdx, ChunkIdx> = FxHashMap::default();
    let mut host_by_init_chunk: FxHashMap<ChunkIdx, LazyHostInitChunk> = FxHashMap::default();
    for (chunk_idx, inits) in importers {
      // The import before the previous init chunk, and the number of init chunks after that import
      // so far. The inits after one import are next to each other in `inits`.
      let mut previous: Option<(ChunkIdx, usize)> = None;
      let mut index = 0;
      while index < inits.len() {
        let LazyHostInit { after, host: host_idx, module: head } = inits[index];
        let mut run_len = 1;
        let mut tail = head;
        while let Some(&next) = next_in_run.get(&tail) {
          debug_assert!(
            index + run_len < inits.len()
              && inits[index + run_len].module == next
              && inits[index + run_len].after == after
              && inits[index + run_len].host == host_idx,
            "coalesced init run must appear contiguously with matching host and after in every consumer"
          );
          tail = next;
          run_len += 1;
        }
        let run = &inits[index..index + run_len];
        index += run_len;

        let offset = match previous {
          Some((previous_after, count)) if previous_after == after => count,
          _ => 0,
        };
        previous = Some((after, offset + 1));
        let init_idx = if matches!(self.link_output.metas[head].wrap_kind(), WrapKind::Cjs) {
          // The eager facade is already an initializer for this factory.
          chunk_graph.entry_module_to_entry_chunk[&head]
        } else if let Some(&init_idx) = init_chunk_by_head.get(&head) {
          init_idx
        } else {
          let modules: Vec<ModuleIdx> = run.iter().map(|init| init.module).collect();
          let import_items: Vec<CrossChunkImportItem> = modules
            .iter()
            .map(|&module| {
              let wrapper_ref = self.link_output.metas[module]
                .wrapper_ref
                .map(|wrapper_ref| symbol_db.canonical_ref_for(wrapper_ref));
              // The import of `init_x` by the chunk, which the host exports under this reference.
              let import_ref = chunk_graph.chunk_table[chunk_idx].imports_from_other_chunks
                [&host_idx]
                .iter()
                .find(|item| Some(symbol_db.canonical_ref_for(item.import_ref)) == wrapper_ref)
                .expect("the plan checks that the chunk imports `init_x`")
                .import_ref;
              CrossChunkImportItem { import_ref, import_chunk_namespace: false }
            })
            .collect();
          let host = &chunk_graph.chunk_table[host_idx];
          let mut init = Chunk::new(
            None,
            None,
            host.bits.clone(),
            vec![],
            ChunkKind::Common,
            host.input_base.clone(),
            None,
          );
          init.exec_order = host.exec_order;
          init.output_exports = OutputExports::Named;
          init.static_imports.push(StaticImport::Chunk(host_idx));
          init.cross_chunk_imports.push(host_idx);
          init.imports_from_other_chunks.insert(host_idx, import_items);
          let init_idx = chunk_graph.add_chunk(init);
          chunk_graph.sorted_chunk_idx_vec.push(init_idx);
          init_chunk_by_head.insert(head, init_idx);
          host_by_init_chunk.insert(init_idx, LazyHostInitChunk { host: host_idx, modules });
          init_idx
        };
        let chunk = &mut chunk_graph.chunk_table[chunk_idx];
        let position = chunk
          .static_imports
          .iter()
          .position(|import| *import == StaticImport::Chunk(after))
          .expect("the plan reads the position of the import");
        chunk.static_imports.insert(position + 1 + offset, StaticImport::Chunk(init_idx));
        let position = chunk
          .cross_chunk_imports
          .iter()
          .position(|importee| *importee == after)
          .map_or(chunk.cross_chunk_imports.len(), |position| position + 1 + offset);
        chunk.cross_chunk_imports.insert(position, init_idx);
        let index = chunk
          .imports_from_other_chunks
          .get_index_of(&after)
          .expect("every chunk of `static_imports` is in `imports_from_other_chunks`");
        chunk.imports_from_other_chunks.shift_insert(index + 1 + offset, init_idx, vec![]);
      }
    }
    chunk_graph.lazy_host_inits.host_by_init_chunk = host_by_init_chunk;
  }

  /// Finds adjacent synchronous init pairs `(prev -> curr)` that share the same host, the exact
  /// same consumer chunks, and appear immediately adjacent within the same `after` slot in every
  /// consumer. Because each consumer initializes a module at most once, these edges partition the
  /// modules into unique maximal runs without cycles.
  fn coalesce_adjacent_lazy_host_inits(
    &self,
    importers: &[(ChunkIdx, Vec<LazyHostInit>)],
    order_state: &OrderWrapState,
  ) -> FxHashMap<ModuleIdx, ModuleIdx> {
    let mut consumers_by_module: FxHashMap<ModuleIdx, Vec<ChunkIdx>> = FxHashMap::default();
    for (chunk_idx, inits) in importers {
      for init in inits {
        let consumers = consumers_by_module.entry(init.module).or_default();
        debug_assert_ne!(
          consumers.last().copied(),
          Some(*chunk_idx),
          "each consumer initializes a deferred module at most once"
        );
        consumers.push(*chunk_idx);
      }
    }
    let is_sync_init = |module: ModuleIdx| {
      order_state
        .esm_init_target(module, &self.link_output.metas[module])
        .is_some_and(|target| !target.tla_tainted)
    };
    let mut adjacent_counts: FxHashMap<(ModuleIdx, ModuleIdx), usize> = FxHashMap::default();
    for (_, inits) in importers {
      for pair in inits.windows(2) {
        let [prev, curr] = pair else { continue };
        if prev.after == curr.after
          && prev.host == curr.host
          && is_sync_init(prev.module)
          && is_sync_init(curr.module)
          && consumers_by_module[&prev.module] == consumers_by_module[&curr.module]
        {
          *adjacent_counts.entry((prev.module, curr.module)).or_default() += 1;
        }
      }
    }
    let mut next_in_run: FxHashMap<ModuleIdx, ModuleIdx> = FxHashMap::default();
    for ((prev, curr), count) in adjacent_counts {
      if count == consumers_by_module[&prev].len() {
        let previous = next_in_run.insert(prev, curr);
        debug_assert!(previous.is_none(), "a coalesced init module has at most one successor");
      }
    }
    next_in_run
  }

  /// The init chunk of a lazy host gets the name of the host with `.init`: `x.init`, or
  /// `dir/x.init` with `preserveModules`. Without `preserveModules`, the init chunk uses the file
  /// name template of the host, so its file is next to the host. With `preserveModules`, a chunk
  /// with no module is in the folder of the generated chunks: `_virtual/dir/x.init.js`. A common
  /// chunk can hold more than one deferred module, so the init chunk of a module of a common
  /// chunk gets the name of the module with `.init`: its own pre-generated name is the name of the
  /// module. Call it after the hosts have their pre-generated names.
  pub(super) fn name_lazy_host_init_chunks(
    chunk_graph: &ChunkGraph,
    names: &mut IndexVec<ChunkIdx, PreGeneratedChunkName>,
  ) {
    for (&init_idx, init_chunk) in &chunk_graph.lazy_host_inits.host_by_init_chunk {
      let host_idx = init_chunk.host;
      let base_idx = if matches!(chunk_graph.chunk_table[host_idx].kind, ChunkKind::Common) {
        init_idx
      } else {
        host_idx
      };
      let host_name = &names[base_idx];
      let name = PreGeneratedChunkName {
        representative_chunk_name: concat_string!(host_name.representative_chunk_name, ".init")
          .into(),
        chunk_name: concat_string!(host_name.chunk_name, ".init").into(),
      };
      names[init_idx] = name;
    }
  }

  /// The names, in lower case, that the file of an init chunk must not have: the emitted assets,
  /// the emitted prebuilt chunks and the chunks with a `fileName`. The other chunks reserve their
  /// names in `used_name_counts`. An asset that a plugin emits after the chunks have their names
  /// is not in the list.
  pub(super) fn lazy_host_init_reserved_names(
    &self,
    chunk_graph: &ChunkGraph,
  ) -> FxHashSet<String> {
    if chunk_graph.lazy_host_inits.host_by_init_chunk.is_empty() {
      return FxHashSet::default();
    }
    self
      .plugin_driver
      .file_emitter
      .asset_and_prebuilt_chunk_filenames()
      .chain(chunk_graph.chunk_table.iter().filter_map(|chunk| chunk.file_name.clone()))
      .map(|name| name.as_str().to_ascii_lowercase())
      .collect()
  }
}

/// The file name of an init chunk, when another file has the name: the name with a number, as for
/// two chunks with the same name (`make_unique_name`). With `x.init.js` from a plugin, the init
/// chunk of `x.js` is `x2.init.js`. A name with a hash is not changed.
pub(super) fn avoid_reserved_names(
  filename: PreliminaryFilename,
  reserved_names: &FxHashSet<String>,
  used_name_counts: &FxDashMap<ArcStr, u32>,
) -> PreliminaryFilename {
  if filename.hash_placeholder().is_some() {
    return filename;
  }
  let original: ArcStr = (*filename).clone();
  let mut name = original.clone();
  while reserved_names.contains(&name.as_str().to_ascii_lowercase()) {
    name = make_unique_name(&original, used_name_counts);
  }
  if name == original { filename } else { PreliminaryFilename::new(name, None) }
}

/// Propagates a chunk property backwards over `reverse_static_imports`, returning every live chunk
/// in `seeds` and every live chunk that transitively statically imports one.
fn propagate_reverse_static_imports(
  reverse_static_imports: &IndexVec<ChunkIdx, Vec<ChunkIdx>>,
  seeds: FxHashSet<ChunkIdx>,
) -> FxHashSet<ChunkIdx> {
  let mut result = seeds;
  let mut stack: Vec<_> = result.iter().copied().collect();
  while let Some(idx) = stack.pop() {
    for &importer in &reverse_static_imports[idx] {
      if result.insert(importer) {
        stack.push(importer);
      }
    }
  }
  result
}

/// Per-importing-chunk static-import reachability facts, computed once per chunk in `plan()` so
/// every `lazy_host_to_init` lookup is O(1).
struct ChunkLoadSummary {
  /// First index in `chunk.static_imports` for each statically imported chunk.
  chunk_positions: FxHashMap<ChunkIdx, usize>,
  /// Chunks that can transitively reach this chunk via static imports (empty when this chunk has
  /// no incoming static imports).
  reaches_self: FxHashSet<ChunkIdx>,
  /// Smallest `static_imports` index whose chunk loads a split async group chunk.
  first_split_async_pos: Option<usize>,
  /// Largest `static_imports` index that can execute code at load not already synchronously
  /// completed by earlier static imports (`0..index`).
  last_new_code_pos: Option<usize>,
}

/// Tracks pending earlier TLA sources (modules or chunks) as an insertion-ordered reachability
/// antichain where no later live entry statically reaches any earlier live entry.
///
/// Checking whether a candidate `start` reaches all pending entries runs one forward walk over
/// TLA-eligible nodes and skips expanding any pending entry at `slot` once every live entry at
/// `> slot` has been found (by invariant, `slot` cannot reach any entry at `< slot`). When
/// `insert` is true, every pending entry covered by `start` is removed before appending `start`,
/// keeping chains O(1) in size and avoiding repeated dependency walks.
struct ReachAntichain<Idx> {
  items: Vec<Option<Idx>>,
  seen_stamp: Vec<u32>,
  pos_by_item: FxHashMap<Idx, usize>,
  live_count: usize,
  max_live_slot: usize,
  stamp: u32,
  visited: FxHashSet<Idx>,
  stack: Vec<Idx>,
  found_slots: Vec<usize>,
}

impl<Idx: Copy + Eq + Hash> Default for ReachAntichain<Idx> {
  fn default() -> Self {
    Self {
      items: Vec::new(),
      seen_stamp: Vec::new(),
      pos_by_item: FxHashMap::default(),
      live_count: 0,
      max_live_slot: 0,
      stamp: 0,
      visited: FxHashSet::default(),
      stack: Vec::new(),
      found_slots: Vec::new(),
    }
  }
}

impl<Idx: Copy + Eq + Hash> ReachAntichain<Idx> {
  fn is_empty(&self) -> bool {
    self.live_count == 0
  }

  fn clear(&mut self) {
    self.items.clear();
    self.seen_stamp.clear();
    self.pos_by_item.clear();
    self.live_count = 0;
    self.max_live_slot = 0;
  }

  fn push_live(&mut self, item: Idx) {
    let slot = self.items.len();
    self.items.push(Some(item));
    self.seen_stamp.push(0);
    self.pos_by_item.insert(item, slot);
    self.live_count += 1;
    self.max_live_slot = slot;
  }

  fn compact_if_sparse(&mut self) {
    while self.items.last().is_some_and(Option::is_none) {
      self.items.pop();
      self.seen_stamp.pop();
    }
    if self.items.len() > self.live_count.saturating_mul(2) + 16 {
      self.pos_by_item.clear();
      let mut write = 0;
      for read in 0..self.items.len() {
        if let Some(item) = self.items[read] {
          self.items[write] = Some(item);
          self.pos_by_item.insert(item, write);
          write += 1;
        }
      }
      self.items.truncate(write);
      self.seen_stamp.truncate(write);
      self.seen_stamp.fill(0);
    }
    self.max_live_slot = self.items.len().saturating_sub(1);
  }

  /// Returns whether `start` misses at least one live entry in the antichain.
  ///
  /// When `can_reach_any` is false, `start` cannot reach any live entry (for example, a sync
  /// node when every live entry is TLA-tainted) and returns `true` in O(1) without walking.
  /// When `insert` is true, every live entry reached by `start` is removed and `start` is
  /// appended.
  fn check_and_maybe_insert(
    &mut self,
    start: Idx,
    can_reach_any: bool,
    insert: bool,
    mut for_each_neighbor: impl FnMut(Idx, &mut dyn FnMut(Idx)),
  ) -> bool {
    if self.live_count == 0 {
      if insert {
        self.push_live(start);
      }
      return false;
    }
    if !can_reach_any {
      if insert {
        self.push_live(start);
      }
      return true;
    }

    if let Some(next_stamp) = self.stamp.checked_add(1) {
      self.stamp = next_stamp;
    } else {
      self.seen_stamp.fill(0);
      self.stamp = 1;
    }
    let stamp = self.stamp;
    self.found_slots.clear();
    self.visited.clear();
    self.stack.clear();
    self.visited.insert(start);
    self.stack.push(start);
    let mut max_unfound = self.max_live_slot;

    while let Some(cur) = self.stack.pop() {
      if let Some(&slot) = self.pos_by_item.get(&cur) {
        if self.seen_stamp[slot] != stamp {
          self.seen_stamp[slot] = stamp;
          self.found_slots.push(slot);
          if self.found_slots.len() == self.live_count {
            break;
          }
          while max_unfound > 0
            && (self.items[max_unfound].is_none() || self.seen_stamp[max_unfound] == stamp)
          {
            max_unfound -= 1;
          }
        }
        // By invariant, `cur` cannot reach any live entry at `< slot`, and every live entry at
        // `> slot` has already been found once `slot >= max_unfound`.
        if slot >= max_unfound {
          continue;
        }
      }
      for_each_neighbor(cur, &mut |next| {
        if self.visited.insert(next) {
          self.stack.push(next);
        }
      });
    }

    let misses_any = self.found_slots.len() < self.live_count;
    if insert {
      for &slot in &self.found_slots {
        if let Some(removed) = self.items[slot].take() {
          self.pos_by_item.remove(&removed);
          self.live_count -= 1;
        }
      }
      self.compact_if_sparse();
      self.push_live(start);
    }
    misses_any
  }
}

/// The read-only inputs and precomputed chunk-graph reachability tables of `plan_lazy_host_inits`.
struct LazyHostInitPlanner<'a> {
  link_output: &'a LinkStageOutput,
  options: &'a NormalizedBundlerOptions,
  chunk_graph: &'a ChunkGraph,
  order_state: &'a OrderWrapState,
  used_symbol_refs: &'a UsedSymbolRefs,
  final_esm_init_metadata: &'a FinalEsmInitMetadata,
  /// Reverse static chunk import edges (`importee -> importers`) across live chunks.
  reverse_static_imports: IndexVec<ChunkIdx, Vec<ChunkIdx>>,
  /// Whether each chunk itself runs only declarations (no module body or tail runs at load).
  runs_only_declarations: IndexVec<ChunkIdx, bool>,
  /// Live chunks that can execute code at load, directly or via static imports.
  runs_code_at_load: FxHashSet<ChunkIdx>,
  /// Live chunks that can suspend at top-level `await` when loaded, directly or via static imports.
  can_suspend_at_load: FxHashSet<ChunkIdx>,
  /// Live chunks that suspend at internal top-level `await` or split async group chunks when
  /// loaded (excludes chunks whose only possible suspension is an ESM external).
  loads_tla_at_load: FxHashSet<ChunkIdx>,
  /// Live chunks that statically reach a chunk in `ChunkGraph::split_async_group_chunks`.
  loads_split_async_group: FxHashSet<ChunkIdx>,
  /// Normal modules that would already be wrapped (`WrapKind::Esm` or `WrapKind::Cjs`) without
  /// `import defer` (for example, CommonJS modules and ESM modules reached via `require()`).
  wrapped_without_defer: FxHashSet<ModuleIdx>,
}

impl LazyHostInitPlanner<'_> {
  /// For each chunk, the modules that it initializes, the imports that their inits follow, and the
  /// moved calls, in the order of its `static_imports`. The init chunks come later
  /// (`GenerateStage::add_lazy_host_init_chunks`).
  fn plan(mut self) -> LazyHostInits {
    let mut plan = LazyHostInits::default();
    let chunk_graph = self.chunk_graph;
    let link_output = self.link_output;
    let hosts_of_deferred_modules = chunk_graph
      .chunk_table
      .iter_enumerated()
      .filter(|(chunk_idx, chunk)| {
        chunk_graph.chunk_is_live(*chunk_idx)
          && chunk.modules.iter().any(|&module_idx| self.init_host(module_idx) == Some(*chunk_idx))
      })
      .map(|(chunk_idx, _)| chunk_idx)
      .collect::<FxHashSet<_>>();
    if hosts_of_deferred_modules.is_empty() {
      return plan;
    }
    self.precompute_chunk_load_facts();
    let runtime_idx = link_output.runtime.id();
    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      if !chunk_graph.chunk_is_live(chunk_idx)
        || !chunk.static_imports.iter().any(|import| {
          matches!(import, StaticImport::Chunk(importee_idx)
            if hosts_of_deferred_modules.contains(importee_idx))
        })
      {
        continue;
      }
      let summary = self.summarize_chunk_load(chunk_idx);
      // The modules that the chunk initializes, with the positions in `static_imports` of the
      // imports that their inits follow.
      let mut inits: Vec<(usize, LazyHostInit)> = vec![];
      for &importer_idx in &chunk.modules {
        let Some(importer) = link_output.module_table[importer_idx].as_normal() else {
          continue;
        };
        let importer_meta = &link_output.metas[importer_idx];
        if importer_idx == runtime_idx || !matches!(importer_meta.wrap_kind(), WrapKind::None) {
          continue;
        }
        // A consumer-local re-export route renders none of its imports.
        if self.order_state.is_consumer_local_reexport_route(importer_idx) {
          break;
        }
        // Order wrappers exist only with `strictExecutionOrder`, so here with `preserveModules`.
        let keeps_call = self.order_state.has_order_wrapper(importer_idx);
        // An excluded re-export in the init function of an order wrapper still calls the init
        // functions that it forwards to.
        let excluded_init_targets =
          self.final_esm_init_metadata.transitive_init_targets(importer_idx);
        // The last position in `static_imports` of an earlier import of the importer, and whether
        // each earlier import runs while the chunk loads.
        let mut last_position: Option<usize> = None;
        let mut earlier_imports_at_load = true;
        // In ESM output without order wrappers, if an earlier TLA chunk or planned async init is
        // followed by an independent lazy host, every lazy host through that target must run at
        // load so preceding sync hosts do not push the async pair into the body.
        let concurrent_tla_limit = (!keeps_call && self.options.format.is_esm())
          .then(|| self.last_concurrent_tla_target(chunk_idx, &summary, importer))
          .flatten();
        for (stmt_idx, stmt_info) in link_output.stmt_infos[importer_idx].iter_enumerated() {
          if !importer_meta.stmt_info_included.has_bit(stmt_idx) {
            if let Some(targets) =
              excluded_init_targets.and_then(|targets_by_stmt| targets_by_stmt.get(&stmt_idx))
            {
              for &target in targets {
                match target {
                  WrappedEsmInitTarget::Module(target_idx) => {
                    match self.chunk_load_step(chunk_idx, &summary, target_idx) {
                      ImportLoadStep::AtLoad(position) => {
                        last_position =
                          Some(last_position.map_or(position, |last| last.max(position)));
                      }
                      ImportLoadStep::NoCode => {}
                      ImportLoadStep::InBody => earlier_imports_at_load = false,
                    }
                  }
                  WrappedEsmInitTarget::CjsCarrier(_)
                  | WrappedEsmInitTarget::SharedDeferredEagerInit(_) => {
                    earlier_imports_at_load = false;
                  }
                }
              }
            }
            for &rec_idx in &stmt_info.import_records {
              match self.unkept_import_load_step(chunk_idx, &summary, importer, rec_idx) {
                ImportLoadStep::AtLoad(position) => {
                  last_position = Some(last_position.map_or(position, |last| last.max(position)));
                }
                ImportLoadStep::NoCode => {}
                ImportLoadStep::InBody => earlier_imports_at_load = false,
              }
            }
            continue;
          }
          for (rec_pos, &rec_idx) in stmt_info.import_records.iter().enumerate() {
            let rec = &importer.import_records[rec_idx];
            if rec.kind != ImportKind::Import {
              continue;
            }
            let Some(target_idx) = rec.resolved_module else { continue };
            if rec.is_defer_phase() {
              if self.deferred_import_has_preparation(target_idx) {
                earlier_imports_at_load = false;
              }
              continue;
            }
            let extra_trigger = earlier_imports_at_load
              && concurrent_tla_limit.is_some_and(|limit| (stmt_idx, rec_pos) <= limit);
            // An earlier import at the position of the host runs while the host loads, so before
            // the init. For example, an earlier deferred module of the same common chunk.
            match self.lazy_host_to_init(
              chunk_idx,
              &summary,
              target_idx,
              last_position,
              extra_trigger,
            ) {
              Some((init, position)) if earlier_imports_at_load => {
                if !keeps_call {
                  plan.moved_calls.insert((importer_idx, target_idx));
                }
                if !inits
                  .iter()
                  .any(|(_, other)| other.host == init.host && other.module == init.module)
                {
                  inits.push((position, init));
                }
                last_position = Some(position);
              }
              _ => {
                match self.import_load_step(chunk_idx, &summary, importer, rec_idx, target_idx) {
                  ImportLoadStep::AtLoad(position) => {
                    last_position = Some(last_position.map_or(position, |last| last.max(position)));
                  }
                  ImportLoadStep::NoCode => {}
                  ImportLoadStep::InBody => earlier_imports_at_load = false,
                }
              }
            }
          }
        }
        // The body runs after all imports of the chunk, so an init after the import of a host
        // would also run before each later module of the body.
        if !keeps_call {
          break;
        }
      }
      self.add_declined_inits(chunk_idx, &summary, &mut inits, &mut plan.moved_calls);
      if !inits.is_empty() {
        // A stable sort: the inits after one import keep the order of the imports.
        inits.sort_by_key(|(position, _)| *position);
        plan.inits_by_chunk.insert(chunk_idx, inits.into_iter().map(|(_, init)| init).collect());
      }
    }
    plan
  }

  /// Precomputes reverse static imports, `runs_only_declarations`, `runs_code_at_load`, and
  /// `can_suspend_at_load` once for all live chunks in O(V + E).
  fn precompute_chunk_load_facts(&mut self) {
    let chunk_graph = self.chunk_graph;
    let chunk_count = chunk_graph.chunk_table.len();
    let mut reverse_static_imports = IndexVec::from_vec(vec![Vec::new(); chunk_count]);
    let mut runs_only_declarations = IndexVec::from_vec(vec![true; chunk_count]);
    let mut runs_code_seeds = FxHashSet::default();
    let mut suspend_seeds = FxHashSet::default();
    let mut tla_suspend_seeds = FxHashSet::default();

    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      if !chunk_graph.chunk_is_live(chunk_idx) {
        continue;
      }
      let only_decls = self.compute_chunk_runs_only_declarations(chunk_idx);
      runs_only_declarations[chunk_idx] = only_decls;
      if !only_decls {
        runs_code_seeds.insert(chunk_idx);
      }
      if self.chunk_suspends_at_load_directly(chunk_idx) {
        suspend_seeds.insert(chunk_idx);
        tla_suspend_seeds.insert(chunk_idx);
      }
      for &import in &chunk.static_imports {
        match import {
          StaticImport::External(_) => {
            runs_code_seeds.insert(chunk_idx);
            // In ESM, an external module can suspend at top-level `await` or be imported in the
            // defer phase, so chunks reaching an external are never marked synchronously completed.
            if matches!(self.options.format, OutputFormat::Esm) {
              suspend_seeds.insert(chunk_idx);
            }
          }
          StaticImport::Chunk(dep) => {
            reverse_static_imports[dep].push(chunk_idx);
          }
        }
      }
    }

    self.runs_code_at_load =
      propagate_reverse_static_imports(&reverse_static_imports, runs_code_seeds);
    self.can_suspend_at_load =
      propagate_reverse_static_imports(&reverse_static_imports, suspend_seeds);
    self.loads_tla_at_load =
      propagate_reverse_static_imports(&reverse_static_imports, tla_suspend_seeds);
    self.loads_split_async_group = if chunk_graph.split_async_group_chunks.is_empty() {
      FxHashSet::default()
    } else {
      propagate_reverse_static_imports(
        &reverse_static_imports,
        chunk_graph.split_async_group_chunks.iter().copied().collect(),
      )
    };
    self.reverse_static_imports = reverse_static_imports;
    self.runs_only_declarations = runs_only_declarations;
    self.wrapped_without_defer = self.compute_wrapped_without_defer();
  }

  /// Normal modules that would already be wrapped (`WrapKind::Esm` or `WrapKind::Cjs`) in a
  /// multi-chunk build without `import defer` (CommonJS modules and modules reached from them or
  /// from `require()`).
  fn compute_wrapped_without_defer(&self) -> FxHashSet<ModuleIdx> {
    let runtime_idx = self.link_output.runtime.id();
    let modules = &self.link_output.module_table.modules;
    let mut stack = vec![];
    for module in modules.iter().filter_map(Module::as_normal) {
      if module.idx == runtime_idx {
        continue;
      }
      if matches!(module.exports_kind, ExportsKind::CommonJs) {
        stack.push(module.idx);
      }
      for rec in &module.import_records {
        if rec.kind == ImportKind::Require
          && let Some(target) = rec.resolved_module
          && target != runtime_idx
          && modules[target].is_normal()
        {
          stack.push(target);
        }
      }
    }
    let mut wrapped = FxHashSet::default();
    while let Some(idx) = stack.pop() {
      if idx == runtime_idx || !wrapped.insert(idx) {
        continue;
      }
      let Some(module) = modules[idx].as_normal() else { continue };
      for rec in &module.import_records {
        if let Some(target) = rec.resolved_module
          && target != runtime_idx
          && modules[target].is_normal()
        {
          stack.push(target);
        }
      }
    }
    wrapped
  }

  /// Computes per-importing-chunk static-import reachability once in a single forward pass.
  ///
  /// For any candidate `position`, a later static import runs new code at load iff
  /// `last_new_code_pos > Some(position)`. Any earlier chunk that cannot reach `chunk_idx` and
  /// cannot suspend at top-level `await` finishes synchronously before later imports run, so its
  /// entire transitive subgraph enters `sync_loaded` once (O(V_reachable + E_reachable) total).
  /// Chunks that can suspend at top-level `await` are never marked synchronously loaded, so a later
  /// static import reaching one still counts as new load-time work. `first_split_async_pos`
  /// records the earliest import reaching `ChunkGraph::split_async_group_chunks`.
  fn summarize_chunk_load(&self, chunk_idx: ChunkIdx) -> ChunkLoadSummary {
    let mut reaches_self = FxHashSet::default();
    if !self.reverse_static_imports[chunk_idx].is_empty() {
      reaches_self.insert(chunk_idx);
      let mut stack = vec![chunk_idx];
      while let Some(cur) = stack.pop() {
        for &importer in &self.reverse_static_imports[cur] {
          if reaches_self.insert(importer) {
            stack.push(importer);
          }
        }
      }
    }

    let static_imports = &self.chunk_graph.chunk_table[chunk_idx].static_imports;
    let mut chunk_positions = FxHashMap::default();
    let mut first_split_async_pos = None;
    let mut last_new_code_pos = None;
    let mut sync_loaded = FxHashSet::from_iter([chunk_idx]);
    let mut stack = vec![];

    for (index, &import) in static_imports.iter().enumerate() {
      match import {
        StaticImport::External(_) => {
          // Externals are never marked as already evaluated because an earlier chunk may import
          // an external only in the defer phase.
          last_new_code_pos = Some(index);
        }
        StaticImport::Chunk(dep) => {
          chunk_positions.entry(dep).or_insert(index);
          if self.can_suspend_at_load.contains(&dep) {
            if self.loads_split_async_group.contains(&dep) {
              first_split_async_pos.get_or_insert(index);
            }
            last_new_code_pos = Some(index);
            continue;
          }
          if reaches_self.contains(&dep) {
            if self.runs_code_at_load.contains(&dep) {
              last_new_code_pos = Some(index);
            }
            continue;
          }
          if sync_loaded.insert(dep) {
            let mut runs_new_code = false;
            stack.push(dep);
            while let Some(node) = stack.pop() {
              if !self.runs_only_declarations[node] {
                runs_new_code = true;
              }
              for &next_import in &self.chunk_graph.chunk_table[node].static_imports {
                match next_import {
                  StaticImport::External(_) => runs_new_code = true,
                  StaticImport::Chunk(next) => {
                    if sync_loaded.insert(next) {
                      stack.push(next);
                    }
                  }
                }
              }
            }
            if runs_new_code {
              last_new_code_pos = Some(index);
            }
          }
        }
      }
    }

    ChunkLoadSummary { chunk_positions, reaches_self, first_split_async_pos, last_new_code_pos }
  }

  /// The inits that the plan declines, when the call in the body runs the module too late. The
  /// plan declines an importer when a step before the module would not run before the init: an
  /// earlier import that runs code in the body, or an earlier module of the body. The call then
  /// stays in the body of the importer, after each import of the chunk. When a static import of
  /// the chunk after the place of the init runs code at load (`lazy_host_to_init`), that code then
  /// runs before the module, and native ESM runs it after the module.
  ///
  /// Here, the chunk initializes such a module at the place of the plan anyway, after the import of
  /// the host or of the last earlier import of the importer that runs at load. The build without
  /// `import defer` runs the module when its chunk loads, so also before the code of the body.
  /// Thus the init keeps the order of that build where the plan cannot give the native order. Each
  /// module of the body takes part, also after the first one, and so does each module that an
  /// import initializes through a module with no wrapper (a barrel).
  ///
  /// Some code in the body is there only because of `import defer`: the call of a deferred module
  /// in another chunk that gets no init, and the preparation of a deferred import
  /// (`__esmGather`). The build without `import defer` runs that module when the chunk loads its
  /// chunk. Thus an init at or after that import would run the other module first in the opposite
  /// order, and the chunk does not add it: the call stays in the body.
  /// See internal-docs/import-defer/implementation.md ("Declined inits").
  fn add_declined_inits(
    &self,
    chunk_idx: ChunkIdx,
    summary: &ChunkLoadSummary,
    inits: &mut Vec<(usize, LazyHostInit)>,
    moved_calls: &mut FxHashSet<(ModuleIdx, ModuleIdx)>,
  ) {
    let chunk_graph = self.chunk_graph;
    let link_output = self.link_output;
    let runtime_idx = link_output.runtime.id();
    let mut declined: Vec<DeclinedInit> = vec![];
    let mut stayed: Vec<StayedInBody> = vec![];
    let record_stayed = |importer_idx: ModuleIdx,
                         stmt_idx: StmtInfoIdx,
                         module_idx: ModuleIdx,
                         last_position: &mut Option<usize>,
                         stayed: &mut Vec<StayedInBody>| {
      let Some(module_chunk_idx) = chunk_graph.module_to_chunk[module_idx] else { return };
      if module_chunk_idx != chunk_idx {
        // A chunk that the chunk does not import runs nothing at load before the body.
        let chunk_pos = summary.chunk_positions.get(&module_chunk_idx).copied().unwrap_or(0);
        let effective_pos = summary
          .chunk_positions
          .get(&module_chunk_idx)
          .copied()
          .map_or(0, |position| last_position.map_or(position, |last| last.max(position)));
        stayed.push(StayedInBody { importer: importer_idx, stmt_idx, chunk_pos, effective_pos });
        *last_position = Some(last_position.map_or(effective_pos, |last| last.max(effective_pos)));
      }
    };
    for &importer_idx in &chunk_graph.chunk_table[chunk_idx].modules {
      let Some(importer) = link_output.module_table[importer_idx].as_normal() else {
        continue;
      };
      let importer_meta = &link_output.metas[importer_idx];
      if importer_idx == runtime_idx
        || !matches!(importer_meta.wrap_kind(), WrapKind::None)
        || self.order_state.is_consumer_local_reexport_route(importer_idx)
      {
        continue;
      }
      let keeps_call = self.order_state.has_order_wrapper(importer_idx);
      let mut last_position: Option<usize> = None;
      for (stmt_idx, stmt_info) in link_output.stmt_infos[importer_idx].iter_enumerated() {
        if !importer_meta.stmt_info_included.has_bit(stmt_idx) {
          for &rec_idx in &stmt_info.import_records {
            if let ImportLoadStep::AtLoad(position) =
              self.unkept_import_load_step(chunk_idx, summary, importer, rec_idx)
            {
              last_position = Some(last_position.map_or(position, |last| last.max(position)));
            }
          }
          continue;
        }
        for &rec_idx in &stmt_info.import_records {
          let rec = &importer.import_records[rec_idx];
          let Some(target_idx) = rec.resolved_module else { continue };
          if rec.kind != ImportKind::Import {
            continue;
          }
          if rec.is_defer_phase() {
            if self.deferred_import_has_preparation(target_idx) {
              record_stayed(importer_idx, stmt_idx, target_idx, &mut last_position, &mut stayed);
            }
            continue;
          }
          let forwarded = self.init_obligation_targets(chunk_idx, importer, rec_idx, target_idx);
          let is_forwarded = !forwarded.is_empty();
          let modules = if is_forwarded {
            forwarded
              .into_iter()
              .filter_map(|target| match target {
                WrappedEsmInitTarget::Module(module_idx) => Some(module_idx),
                WrappedEsmInitTarget::CjsCarrier(_)
                | WrappedEsmInitTarget::SharedDeferredEagerInit(_) => None,
              })
              .collect()
          } else {
            vec![target_idx]
          };
          let mut has_init = false;
          for module_idx in modules {
            // An init of the plan already runs the module at load.
            let has_plan_init = inits.iter().any(|(_, other)| other.module == module_idx);
            let has_own_declined_init = declined
              .iter()
              .any(|other| other.importer == importer_idx && other.init.module == module_idx);
            if let Some((init, position)) =
              self.lazy_host_to_init(chunk_idx, summary, module_idx, last_position, false).filter(
                |(init, _)| has_plan_init || self.ran_at_load_without_defer(module_idx, init.host),
              )
            {
              if !has_plan_init && !has_own_declined_init {
                let chunk_pos = summary.chunk_positions.get(&init.host).copied().unwrap_or(0);
                declined.push(DeclinedInit {
                  importer: importer_idx,
                  stmt_idx,
                  position,
                  chunk_pos,
                  init,
                  moved_call: (!keeps_call).then_some((importer_idx, module_idx)),
                });
              }
              last_position = Some(position);
              has_init = true;
            } else if !has_plan_init
              && !has_own_declined_init
              && !self.final_esm_init_metadata.init_is_noop(module_idx)
              && self.init_host(module_idx).is_some_and(|host_idx| {
                host_idx != chunk_idx && self.ran_at_load_without_defer(module_idx, host_idx)
              })
            {
              record_stayed(importer_idx, stmt_idx, module_idx, &mut last_position, &mut stayed);
            }
          }
          let step = if is_forwarded {
            // The module with no wrapper loads with its chunk. The importer calls the init
            // functions of the modules behind it.
            self.chunk_load_step(chunk_idx, summary, target_idx)
          } else if has_init {
            ImportLoadStep::NoCode
          } else {
            self.import_load_step(chunk_idx, summary, importer, rec_idx, target_idx)
          };
          if let ImportLoadStep::AtLoad(position) = step {
            last_position = Some(last_position.map_or(position, |last| last.max(position)));
          }
        }
      }
    }
    if declined.is_empty() {
      return;
    }
    let active = self.filter_declined_inits(chunk_idx, &declined, stayed);
    let mut committed: FxHashSet<ModuleIdx> = inits.iter().map(|(_, init)| init.module).collect();
    for (cand, is_active) in declined.into_iter().zip(active) {
      if is_active && committed.insert(cand.init.module) {
        inits.push((cand.position, cand.init));
        moved_calls.extend(cand.moved_call);
      }
    }
  }

  /// Filters candidate `declined` inits against `stayed` body imports to a fixed point.
  ///
  /// Within the same importer, a stayed-in-body module constrains candidates at or after its
  /// effective position. Across distinct importers, a stayed-in-body statement constrains a
  /// candidate at or after its raw `static_imports` position whenever that statement can execute
  /// before the candidate's import statement (`mark_non_leaf_blocked_candidates`). Tentative
  /// candidates never suppress constraints from earlier reachable statements; dropped candidates
  /// join `stayed` on the next pass until no more candidates are blocked.
  fn filter_declined_inits(
    &self,
    chunk_idx: ChunkIdx,
    declined: &[DeclinedInit],
    mut stayed: Vec<StayedInBody>,
  ) -> Vec<bool> {
    if stayed.is_empty() {
      return vec![true; declined.len()];
    }
    let first_imp = stayed[0].importer;
    if stayed.iter().all(|s| s.importer == first_imp)
      && declined.iter().all(|c| c.importer == first_imp)
    {
      let limit = stayed.iter().map(|s| s.effective_pos).min().unwrap_or(usize::MAX);
      return declined.iter().map(|c| c.position < limit).collect();
    }

    let (leaf_roots, non_leaf_roots) = self.partition_declined_init_chunk_roots(chunk_idx);
    let mut active = vec![true; declined.len()];
    let mut own_limits: FxHashMap<ModuleIdx, usize> = FxHashMap::default();
    let mut other_by_stmt: FxHashMap<(ModuleIdx, StmtInfoIdx), usize> = FxHashMap::default();
    let mut leaf_root_limits = OtherImporterMinPos::new();
    let mut pending_non_leaf: FxHashMap<(ModuleIdx, StmtInfoIdx), usize> = FxHashMap::default();
    let mut pending_non_leaf_limits = OtherImporterMinPos::new();
    let mut stayed_cursor = 0;
    loop {
      for entry in &stayed[stayed_cursor..] {
        own_limits
          .entry(entry.importer)
          .and_modify(|limit| *limit = (*limit).min(entry.effective_pos))
          .or_insert(entry.effective_pos);
        let key = (entry.importer, entry.stmt_idx);
        let prev = other_by_stmt.entry(key).or_insert(usize::MAX);
        if entry.chunk_pos < *prev {
          *prev = entry.chunk_pos;
          if leaf_roots.contains(&entry.importer) {
            leaf_root_limits.record(entry.importer, entry.chunk_pos);
          } else {
            pending_non_leaf.insert(key, entry.chunk_pos);
            pending_non_leaf_limits.record(entry.importer, entry.chunk_pos);
          }
        }
      }
      stayed_cursor = stayed.len();

      // Close same-importer and leaf-root constraints before walking non-leaf roots.
      let mut blocked_fast = false;
      for (idx, cand) in declined.iter().enumerate() {
        if !active[idx] {
          continue;
        }
        let own_limit = own_limits.get(&cand.importer).copied().unwrap_or(usize::MAX);
        if cand.position >= own_limit.min(leaf_root_limits.min_excluding(cand.importer)) {
          active[idx] = false;
          stayed.push(cand.as_stayed());
          blocked_fast = true;
        }
      }
      if blocked_fast {
        continue;
      }

      let needed_cands: Vec<usize> = declined
        .iter()
        .enumerate()
        .filter_map(|(idx, cand)| {
          (active[idx] && cand.position >= pending_non_leaf_limits.min_excluding(cand.importer))
            .then_some(idx)
        })
        .collect();
      if needed_cands.is_empty() {
        break;
      }

      self.mark_non_leaf_blocked_candidates(
        chunk_idx,
        &non_leaf_roots,
        declined,
        &needed_cands,
        &pending_non_leaf,
        &mut active,
      );
      pending_non_leaf.clear();
      pending_non_leaf_limits = OtherImporterMinPos::new();

      let mut changed = false;
      for &idx in &needed_cands {
        if !active[idx] {
          stayed.push(declined[idx].as_stayed());
          changed = true;
        }
      }
      if !changed {
        break;
      }
    }
    active
  }

  /// Partitions the roots of `chunk_idx` (entry modules, dynamically imported modules, or modules
  /// reachable from outside `chunk_idx` across tree-shaken barrels) into:
  /// - `leaf_roots`: roots with no intra-chunk or tree-shaken-barrel imports, which can never reach
  ///   any other module of `chunk_idx` and therefore always complete all statements before any
  ///   other importer;
  /// - `non_leaf_roots`: roots whose intra-chunk subtrees are walked by
  ///   `mark_non_leaf_blocked_candidates`.
  fn partition_declined_init_chunk_roots(
    &self,
    chunk_idx: ChunkIdx,
  ) -> (FxHashSet<ModuleIdx>, Vec<ModuleIdx>) {
    let chunk = &self.chunk_graph.chunk_table[chunk_idx];
    let entry_module = match chunk.kind {
      ChunkKind::EntryPoint { module, .. } => Some(module),
      ChunkKind::Common => None,
    };
    let mut leaf_roots = FxHashSet::default();
    let mut non_leaf_roots = vec![];
    for &module_idx in &chunk.modules {
      if self.module_is_declined_init_root(chunk_idx, entry_module, module_idx) {
        if self.is_leaf_root(chunk_idx, module_idx) {
          leaf_roots.insert(module_idx);
        } else {
          non_leaf_roots.push(module_idx);
        }
      }
    }
    (leaf_roots, non_leaf_roots)
  }

  fn intra_chunk_import_target(
    &self,
    chunk_idx: ChunkIdx,
    rec: &ResolvedImportRecord,
  ) -> Option<ModuleIdx> {
    if !matches!(rec.kind, ImportKind::Import | ImportKind::Require) {
      return None;
    }
    let target = rec.resolved_module?;
    (self.link_output.module_table[target].as_normal().is_some()
      && self.chunk_graph.module_to_chunk[target].is_none_or(|c| c == chunk_idx))
    .then_some(target)
  }

  fn is_leaf_root(&self, chunk_idx: ChunkIdx, module_idx: ModuleIdx) -> bool {
    let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
      return true;
    };
    !module.import_records.iter().any(|rec| {
      self.intra_chunk_import_target(chunk_idx, rec).is_some_and(|target| target != module_idx)
    })
  }

  fn module_is_declined_init_root(
    &self,
    chunk_idx: ChunkIdx,
    entry_module: Option<ModuleIdx>,
    module_idx: ModuleIdx,
  ) -> bool {
    let chunk_graph = self.chunk_graph;
    let link_output = self.link_output;
    let mut visited = FxHashSet::from_iter([module_idx]);
    let mut stack = vec![module_idx];
    while let Some(cur) = stack.pop() {
      if entry_module == Some(cur) || link_output.entries.contains_key(&cur) {
        return true;
      }
      let Some(module) = link_output.module_table[cur].as_normal() else {
        return true;
      };
      if !module.dynamic_importers_idx.is_empty() || module.importers_idx.is_empty() {
        return true;
      }
      for &imp in &module.importers_idx {
        match chunk_graph.module_to_chunk[imp] {
          Some(imp_chunk) if imp_chunk == chunk_idx => {}
          Some(_) => return true,
          None => {
            if visited.insert(imp) {
              stack.push(imp);
            }
          }
        }
      }
    }
    false
  }

  fn extend_intra_chunk_ancestors(
    &self,
    chunk_idx: ChunkIdx,
    seeds: impl IntoIterator<Item = ModuleIdx>,
    ancestors: &mut FxHashSet<ModuleIdx>,
  ) {
    let mut stack: Vec<ModuleIdx> = seeds.into_iter().filter(|&m| ancestors.insert(m)).collect();
    while let Some(cur) = stack.pop() {
      let Some(module) = self.link_output.module_table[cur].as_normal() else {
        continue;
      };
      for &imp in &module.importers_idx {
        if self.link_output.module_table[imp].as_normal().is_some()
          && self.chunk_graph.module_to_chunk[imp].is_none_or(|c| c == chunk_idx)
          && ancestors.insert(imp)
        {
          stack.push(imp);
        }
      }
    }
  }

  /// Streams each active root in `non_leaf_roots` once in native ESM depth-first order for the
  /// candidates in `needed_cands`, immediately folding stayed-statement constraints into `active`
  /// without retaining per-root maps across roots. Newly blocked candidates also propagate their
  /// `chunk_pos` within the sweep so same-root fixed-point chains collapse in one pass.
  fn mark_non_leaf_blocked_candidates(
    &self,
    chunk_idx: ChunkIdx,
    non_leaf_roots: &[ModuleIdx],
    declined: &[DeclinedInit],
    needed_cands: &[usize],
    other_by_stmt: &FxHashMap<(ModuleIdx, StmtInfoIdx), usize>,
    active: &mut [bool],
  ) {
    // Only roots that can reach a stayed statement in this pass can block any candidate.
    let mut tracked_ancestors = FxHashSet::default();
    self.extend_intra_chunk_ancestors(
      chunk_idx,
      other_by_stmt.keys().map(|&(importer, _)| importer),
      &mut tracked_ancestors,
    );
    let active_roots: Vec<ModuleIdx> =
      non_leaf_roots.iter().copied().filter(|r| tracked_ancestors.contains(r)).collect();
    if active_roots.is_empty() {
      return;
    }
    self.extend_intra_chunk_ancestors(
      chunk_idx,
      needed_cands.iter().map(|&idx| declined[idx].importer),
      &mut tracked_ancestors,
    );

    let mut tracked_by_module: FxHashMap<ModuleIdx, Vec<StmtInfoIdx>> = FxHashMap::default();
    let mut cands_by_stmt: FxHashMap<(ModuleIdx, StmtInfoIdx), Vec<usize>> = FxHashMap::default();
    for &(importer, stmt_idx) in other_by_stmt.keys() {
      tracked_by_module.entry(importer).or_default().push(stmt_idx);
    }
    for &cand_idx in needed_cands {
      let cand = &declined[cand_idx];
      tracked_by_module.entry(cand.importer).or_default().push(cand.stmt_idx);
      cands_by_stmt.entry((cand.importer, cand.stmt_idx)).or_default().push(cand_idx);
    }
    for stmts in tracked_by_module.values_mut() {
      stmts.sort_unstable();
      stmts.dedup();
    }

    // Sort descending by `position` so the unvisited-candidate pass breaks once `position < min`.
    let mut remaining_needed = needed_cands.to_vec();
    remaining_needed.sort_unstable_by(|&a, &b| declined[b].position.cmp(&declined[a].position));

    let mut visited = FxHashSet::default();
    let mut seen_stamp = vec![0usize; declined.len()];
    for (step, &root) in active_roots.iter().enumerate() {
      if remaining_needed.is_empty() {
        break;
      }
      visited.clear();
      let stamp = step + 1;
      let mut walk = RootOrderWalk {
        planner: self,
        chunk_idx,
        declined,
        other_by_stmt,
        cands_by_stmt: &cands_by_stmt,
        tracked_by_module: &tracked_by_module,
        tracked_ancestors: &tracked_ancestors,
        visited: &mut visited,
        active,
        seen_stamp: &mut seen_stamp,
        stamp,
        remaining_cands: remaining_needed.len(),
        min_pos: OtherImporterMinPos::new(),
        newly_blocked: false,
      };
      walk.visit(root);
      let mut newly_blocked = walk.newly_blocked;
      let min_all_stayed = walk.min_pos.min_all();
      if walk.remaining_cands > 0 && min_all_stayed < usize::MAX {
        for &cand_idx in &remaining_needed {
          if declined[cand_idx].position < min_all_stayed {
            break;
          }
          if active[cand_idx] && seen_stamp[cand_idx] != stamp {
            active[cand_idx] = false;
            newly_blocked = true;
          }
        }
      }
      if newly_blocked {
        remaining_needed.retain(|&cand_idx| active[cand_idx]);
      }
    }
  }

  /// The host of a deferred module (`ChunkGraph::deferred_init_host`). With
  /// `strictExecutionOrder`, a common chunk that holds a dynamic-only entry is not a host.
  /// `preserveModules` moves such an entry, for example a dynamic entry that another file also
  /// imports statically (`collapse_carries_trigger`), into a common chunk that does not run it at
  /// load, also without `import defer`. Its importers then keep the order of that build.
  fn init_host(&self, module_idx: ModuleIdx) -> Option<ChunkIdx> {
    let meta = &self.link_output.metas[module_idx];
    if meta.wrapped_by_import_defer && matches!(meta.wrap_kind(), WrapKind::Cjs) {
      let host_idx = self.chunk_graph.module_to_chunk[module_idx]?;
      return match self.options.format {
        OutputFormat::Esm => {
          // In ESM output, reuse the eager facade (`export default require_x();`) as the
          // initializer when the factory was split behind one (preserved CJS files and CJS
          // entry facades).
          self
            .chunk_graph
            .entry_module_to_entry_chunk
            .get(&module_idx)
            .is_some_and(|&entry_chunk| entry_chunk != host_idx)
            .then_some(host_idx)
        }
        OutputFormat::Cjs => {
          // In CJS output, `cjs.rs` calls `require_host.require_x();` right after requiring the
          // host whenever the host does not evaluate `module_idx` at load.
          (matches!(self.chunk_graph.chunk_table[host_idx].kind, ChunkKind::Common)
            || self.chunk_graph.lazy_dynamic_defer_host(module_idx, meta) == Some(host_idx))
          .then_some(host_idx)
        }
        OutputFormat::Iife | OutputFormat::Umd => None,
      };
    }
    let host_idx = self.chunk_graph.deferred_init_host(module_idx, meta)?;
    let collapsed_entry = self.options.is_strict_execution_order_enabled()
      && matches!(self.chunk_graph.chunk_table[host_idx].kind, ChunkKind::Common)
      // Public preserved entries have a facade specifically for deferral. Their
      // eager consumers still need the original evaluation point.
      && self.link_output.entries.get(&module_idx).is_some_and(|entries| {
        entries.iter().all(|entry| entry.kind.is_dynamic_import())
      });
    (!collapsed_entry).then_some(host_idx)
  }

  /// Whether `module_idx` would have evaluated at chunk load in the build without `import defer`.
  /// `add_declined_inits` only hoists modules that did, so it never moves an entry facade under
  /// `strictExecutionOrder` or an already-wrapped `require()` target ahead of earlier body code.
  fn ran_at_load_without_defer(&self, module_idx: ModuleIdx, host_idx: ChunkIdx) -> bool {
    let meta = &self.link_output.metas[module_idx];
    let host_is_common = matches!(self.chunk_graph.chunk_table[host_idx].kind, ChunkKind::Common);
    if matches!(meta.wrap_kind(), WrapKind::Cjs) {
      if self.options.is_strict_execution_order_enabled() {
        return false;
      }
      return match self.options.format {
        OutputFormat::Esm => self.options.preserve_modules,
        OutputFormat::Cjs => self
          .link_output
          .entries
          .get(&module_idx)
          .is_some_and(|entries| entries.iter().any(|entry| entry.kind.is_user_defined())),
        OutputFormat::Iife | OutputFormat::Umd => false,
      };
    }
    if self.options.is_strict_execution_order_enabled() {
      return !host_is_common || !self.link_output.entries.contains_key(&module_idx);
    }
    !(host_is_common && self.wrapped_without_defer.contains(&module_idx))
  }

  /// Whether `target_idx` is a valid non-noop lazy-host init candidate for `chunk_idx`, returning
  /// its host chunk.
  fn lazy_host_candidate(
    &self,
    chunk_idx: ChunkIdx,
    summary: &ChunkLoadSummary,
    target_idx: ModuleIdx,
  ) -> Option<ChunkIdx> {
    if self.final_esm_init_metadata.init_is_noop(target_idx) {
      return None;
    }
    let chunk_graph = self.chunk_graph;
    let link_output = self.link_output;
    let chunk = &chunk_graph.chunk_table[chunk_idx];
    let target_meta = &link_output.metas[target_idx];
    let host_idx = self.init_host(target_idx)?;
    if host_idx == chunk_idx || !summary.chunk_positions.contains_key(&host_idx) {
      return None;
    }
    // A default binding read by a cycle can already import the eager CommonJS facade directly.
    if self.options.format.is_esm()
      && matches!(target_meta.wrap_kind(), WrapKind::Cjs)
      && chunk_graph
        .entry_module_to_entry_chunk
        .get(&target_idx)
        .is_some_and(|facade| chunk.imports_from_other_chunks.contains_key(facade))
    {
      return None;
    }
    let symbol_db = &link_output.symbol_db;
    let wrapper_ref = symbol_db.canonical_ref_for(target_meta.wrapper_ref?);
    let imports_wrapper = chunk.imports_from_other_chunks.get(&host_idx).is_some_and(|items| {
      items.iter().any(|item| symbol_db.canonical_ref_for(item.import_ref) == wrapper_ref)
    });
    (imports_wrapper && !summary.reaches_self.contains(&host_idx)).then_some(host_idx)
  }

  fn is_tla_tainted_init(&self, module_idx: ModuleIdx) -> bool {
    self
      .order_state
      .esm_init_target(module_idx, &self.link_output.metas[module_idx])
      .is_some_and(|target| target.tla_tainted)
  }

  /// Updates the active earlier TLA antichains when an earlier `AtLoad` import runs. A
  /// synchronous module concatenated inside a TLA chunk runs only after that chunk's `await`
  /// settles, so later siblings must not run ahead of it.
  fn record_at_load_tla(
    &self,
    target_idx: ModuleIdx,
    earlier_tla_chunks: &mut ReachAntichain<ChunkIdx>,
    earlier_tla_inits: &mut ReachAntichain<ModuleIdx>,
  ) {
    let Some(target_chunk_idx) = self.chunk_graph.module_to_chunk[target_idx] else {
      return;
    };
    if !self.loads_tla_at_load.contains(&target_chunk_idx) {
      return;
    }
    if self.link_output.metas[target_idx].is_tla_or_contains_tla_dependency {
      earlier_tla_chunks.check_and_maybe_insert(target_chunk_idx, true, true, |cur, push| {
        for &import in &self.chunk_graph.chunk_table[cur].static_imports {
          if let StaticImport::Chunk(next) = import
            && self.loads_tla_at_load.contains(&next)
          {
            push(next);
          }
        }
      });
    } else {
      earlier_tla_chunks.clear();
      earlier_tla_inits.clear();
    }
  }

  /// Checks whether `target_idx` (in `host_idx`) must run in an init chunk so it starts
  /// concurrently while an earlier TLA chunk or planned TLA init is suspended, and replaces any
  /// pending TLA module inits covered by `target_idx` when `target_idx` itself is TLA-tainted.
  fn check_and_update_async_sibling_init(
    &self,
    host_idx: ChunkIdx,
    target_idx: ModuleIdx,
    earlier_tla_chunks: &mut ReachAntichain<ChunkIdx>,
    earlier_tla_inits: &mut ReachAntichain<ModuleIdx>,
  ) -> bool {
    let misses_chunk = !earlier_tla_chunks.is_empty()
      && earlier_tla_chunks.check_and_maybe_insert(
        host_idx,
        self.loads_tla_at_load.contains(&host_idx),
        false,
        |cur, push| {
          for &import in &self.chunk_graph.chunk_table[cur].static_imports {
            if let StaticImport::Chunk(next) = import
              && self.loads_tla_at_load.contains(&next)
            {
              push(next);
            }
          }
        },
      );
    let insert_init = self.is_tla_tainted_init(target_idx);
    let misses_init = if insert_init || (!misses_chunk && !earlier_tla_inits.is_empty()) {
      let modules = &self.link_output.module_table.modules;
      let metas = &self.link_output.metas;
      earlier_tla_inits.check_and_maybe_insert(
        target_idx,
        metas[target_idx].is_tla_or_contains_tla_dependency,
        insert_init,
        |cur, push| {
          let Some(module) = modules[cur].as_normal() else { return };
          for rec in &module.import_records {
            if !rec.kind.is_static() {
              continue;
            }
            let Some(next) = rec.resolved_module else { continue };
            if modules[next].is_normal() && metas[next].is_tla_or_contains_tla_dependency {
              push(next);
            }
          }
        },
      )
    } else {
      false
    };
    misses_chunk || misses_init
  }

  /// Single-pass simulation of `importer`'s load-time prefix to find the last eager lazy-host
  /// import that must start concurrently while an earlier TLA chunk or planned async lazy-host
  /// init is pending. Scheduling every lazy host up to that record preserves source order for
  /// preceding synchronous lazy hosts instead of dropping them into the body and blocking the
  /// concurrent async siblings behind them.
  fn last_concurrent_tla_target(
    &self,
    chunk_idx: ChunkIdx,
    summary: &ChunkLoadSummary,
    importer: &NormalModule,
  ) -> Option<(StmtInfoIdx, usize)> {
    let chunk = &self.chunk_graph.chunk_table[chunk_idx];
    let importer_meta = &self.link_output.metas[importer.idx];
    let excluded_init_targets = self.final_esm_init_metadata.transitive_init_targets(importer.idx);
    let mut last_position: Option<usize> = None;
    let mut earlier_tla_chunks: ReachAntichain<ChunkIdx> = ReachAntichain::default();
    let mut earlier_tla_inits: ReachAntichain<ModuleIdx> = ReachAntichain::default();
    let mut last_needed: Option<(StmtInfoIdx, usize)> = None;

    for (stmt_idx, stmt_info) in self.link_output.stmt_infos[importer.idx].iter_enumerated() {
      if !importer_meta.stmt_info_included.has_bit(stmt_idx) {
        if let Some(targets) =
          excluded_init_targets.and_then(|targets_by_stmt| targets_by_stmt.get(&stmt_idx))
        {
          for &target in targets {
            match target {
              WrappedEsmInitTarget::Module(target_idx) => {
                match self.chunk_load_step(chunk_idx, summary, target_idx) {
                  ImportLoadStep::AtLoad(position) => {
                    last_position = Some(last_position.map_or(position, |last| last.max(position)));
                    self.record_at_load_tla(
                      target_idx,
                      &mut earlier_tla_chunks,
                      &mut earlier_tla_inits,
                    );
                  }
                  ImportLoadStep::NoCode => {}
                  ImportLoadStep::InBody => return last_needed,
                }
              }
              WrappedEsmInitTarget::CjsCarrier(_)
              | WrappedEsmInitTarget::SharedDeferredEagerInit(_) => return last_needed,
            }
          }
        }
        for &rec_idx in &stmt_info.import_records {
          match self.unkept_import_load_step(chunk_idx, summary, importer, rec_idx) {
            ImportLoadStep::AtLoad(position) => {
              last_position = Some(last_position.map_or(position, |last| last.max(position)));
              if let Some(target_idx) = importer.import_records[rec_idx].resolved_module {
                self.record_at_load_tla(
                  target_idx,
                  &mut earlier_tla_chunks,
                  &mut earlier_tla_inits,
                );
              }
            }
            ImportLoadStep::NoCode => {}
            ImportLoadStep::InBody => return last_needed,
          }
        }
        continue;
      }
      for (rec_pos, &rec_idx) in stmt_info.import_records.iter().enumerate() {
        let rec = &importer.import_records[rec_idx];
        if rec.kind != ImportKind::Import {
          continue;
        }
        let Some(target_idx) = rec.resolved_module else { continue };
        if rec.is_defer_phase() {
          if self.deferred_import_has_preparation(target_idx) {
            return last_needed;
          }
          continue;
        }
        if let Some(host_idx) = self.lazy_host_candidate(chunk_idx, summary, target_idx) {
          let host_position = summary.chunk_positions[&host_idx];
          let position = last_position.map_or(host_position, |last| last.max(host_position));
          if !matches!(chunk.static_imports[position], StaticImport::Chunk(_)) {
            return last_needed;
          }
          if self.check_and_update_async_sibling_init(
            host_idx,
            target_idx,
            &mut earlier_tla_chunks,
            &mut earlier_tla_inits,
          ) {
            last_needed = Some((stmt_idx, rec_pos));
          }
          last_position = Some(position);
        } else {
          match self.import_load_step(chunk_idx, summary, importer, rec_idx, target_idx) {
            ImportLoadStep::AtLoad(position) => {
              last_position = Some(last_position.map_or(position, |last| last.max(position)));
              self.record_at_load_tla(target_idx, &mut earlier_tla_chunks, &mut earlier_tla_inits);
            }
            ImportLoadStep::NoCode => {}
            ImportLoadStep::InBody => return last_needed,
          }
        }
      }
    }
    last_needed
  }

  /// The init of `target_idx` and the position in the `static_imports` of the chunk of the import
  /// that the init follows, when the chunk can initialize the module there: the chunk imports
  /// `init_x` from the host (`init_host`), and the host does not import the chunk. The init
  /// follows the import of the host, or the last earlier import of the importer (`last_position`)
  /// when that import is a chunk after the host. A later import must run new code at load, an
  /// earlier import must load a split async group chunk, or `extra_trigger` must require a
  /// concurrent ESM sibling init boundary.
  fn lazy_host_to_init(
    &self,
    chunk_idx: ChunkIdx,
    summary: &ChunkLoadSummary,
    target_idx: ModuleIdx,
    last_position: Option<usize>,
    extra_trigger: bool,
  ) -> Option<(LazyHostInit, usize)> {
    let host_idx = self.lazy_host_candidate(chunk_idx, summary, target_idx)?;
    let chunk = &self.chunk_graph.chunk_table[chunk_idx];
    let host_position = summary.chunk_positions[&host_idx];
    let position = last_position.map_or(host_position, |last| last.max(host_position));
    let StaticImport::Chunk(after) = chunk.static_imports[position] else {
      return None;
    };
    let later_import_runs_code = summary.last_new_code_pos.is_some_and(|last| last > position);
    // A body following an async split group chunk would wait for its completion. An init chunk
    // after that import instead starts the sibling while the split group member is suspended.
    let earlier_async = summary.first_split_async_pos.is_some_and(|first| first <= position);
    (later_import_runs_code || earlier_async || extra_trigger)
      .then_some((LazyHostInit { after, host: host_idx, module: target_idx }, position))
  }

  /// Where the import `rec_idx` of the importer runs when the chunk loads, for an import with no
  /// kept statement. Tree shaking keeps such an import when its module is in `load_dependencies`,
  /// as for `import './x.js'` (`push_kept_static_importees`), and the body calls no init function
  /// for it.
  fn unkept_import_load_step(
    &self,
    chunk_idx: ChunkIdx,
    summary: &ChunkLoadSummary,
    importer: &NormalModule,
    rec_idx: ImportRecordIdx,
  ) -> ImportLoadStep {
    let link_output = self.link_output;
    let rec = &importer.import_records[rec_idx];
    let Some(target_idx) = rec.resolved_module else { return ImportLoadStep::NoCode };
    if rec.kind != ImportKind::Import
      || rec.is_defer_phase()
      || !link_output.metas[importer.idx].load_dependencies.contains(&target_idx)
      || link_output.module_table[target_idx]
        .as_normal()
        .is_some_and(|_| !matches!(link_output.metas[target_idx].wrap_kind(), WrapKind::None))
    {
      return ImportLoadStep::NoCode;
    }
    self.chunk_load_step(chunk_idx, summary, target_idx)
  }

  /// Where the import `rec_idx` of the importer runs, when the chunk loads. An import through
  /// which the importer calls init functions runs in the body (`init_obligation_targets`). Else
  /// the module runs where its chunk runs it (`chunk_load_step`).
  fn import_load_step(
    &self,
    chunk_idx: ChunkIdx,
    summary: &ChunkLoadSummary,
    importer: &NormalModule,
    rec_idx: ImportRecordIdx,
    target_idx: ModuleIdx,
  ) -> ImportLoadStep {
    if self.link_output.module_table[target_idx].as_normal().is_some()
      && !self.init_obligation_targets(chunk_idx, importer, rec_idx, target_idx).is_empty()
    {
      return ImportLoadStep::InBody;
    }
    self.chunk_load_step(chunk_idx, summary, target_idx)
  }

  /// Where the module `target_idx` runs, when the chunk `chunk_idx` loads. An external module and
  /// a module with no wrapper in another chunk run when their chunk loads. A wrapped module runs at
  /// load only through the tail of its own entry chunk (`runs_by_tail`), or when its common chunk
  /// runs it at load (`ChunkGraph::deferred_modules_run_at_load`). A no-op wrapped module runs no
  /// body code of its own, only its chunk at load when that chunk runs code. A module of the same
  /// chunk runs in the body.
  fn chunk_load_step(
    &self,
    chunk_idx: ChunkIdx,
    summary: &ChunkLoadSummary,
    target_idx: ModuleIdx,
  ) -> ImportLoadStep {
    let chunk_graph = self.chunk_graph;
    let link_output = self.link_output;
    if link_output.module_table[target_idx].as_normal().is_none() {
      return chunk_graph.chunk_table[chunk_idx]
        .static_imports
        .iter()
        .position(|item| *item == StaticImport::External(target_idx))
        .map_or(ImportLoadStep::NoCode, ImportLoadStep::AtLoad);
    }
    let Some(target_chunk_idx) = chunk_graph.module_to_chunk[target_idx] else {
      return ImportLoadStep::NoCode;
    };
    if target_chunk_idx == chunk_idx {
      return ImportLoadStep::InBody;
    }
    let meta = &link_output.metas[target_idx];
    let has_no_wrapper =
      matches!(meta.wrap_kind(), WrapKind::None) && !self.order_state.has_order_wrapper(target_idx);
    if has_no_wrapper
      || chunk_graph.deferred_modules_run_at_load.contains(&target_idx)
      || self.runs_by_tail(target_chunk_idx, target_idx)
    {
      summary
        .chunk_positions
        .get(&target_chunk_idx)
        .copied()
        .map_or(ImportLoadStep::NoCode, ImportLoadStep::AtLoad)
    } else if self.final_esm_init_metadata.init_is_noop(target_idx) {
      if self.runs_code_at_load.contains(&target_chunk_idx) {
        summary
          .chunk_positions
          .get(&target_chunk_idx)
          .copied()
          .map_or(ImportLoadStep::NoCode, ImportLoadStep::AtLoad)
      } else {
        ImportLoadStep::NoCode
      }
    } else {
      ImportLoadStep::InBody
    }
  }

  /// Whether the tail of the entry chunk of a wrapped module runs the module when the chunk loads
  /// (`render_wrapped_entry_chunk`). A lazy host has no tail. In `cjs` output, the tail of a
  /// CommonJS module in `Named` mode is a getter of `default`: the importer runs the module when
  /// it reads `default` in its body. A tail that calls the init functions of consumer-local
  /// re-exports does not call the init function of the module.
  fn runs_by_tail(&self, target_chunk_idx: ChunkIdx, target_idx: ModuleIdx) -> bool {
    let chunk_graph = self.chunk_graph;
    let target_chunk = &chunk_graph.chunk_table[target_chunk_idx];
    let meta = &self.link_output.metas[target_idx];
    if !matches!(target_chunk.kind, ChunkKind::EntryPoint { module, .. } if module == target_idx)
      || chunk_graph.lazy_dynamic_defer_host(target_idx, meta).is_some()
    {
      return false;
    }
    if matches!(meta.wrap_kind(), WrapKind::Cjs) {
      return !(matches!(self.options.format, OutputFormat::Cjs)
        && matches!(target_chunk.output_exports, OutputExports::Named));
    }
    self.order_state.consumer_local_namespace_targets(target_idx).is_none()
      && self.order_state.esm_init_target(target_idx, meta).is_some()
  }

  /// The init functions that the body calls for the import `rec_idx`: the importer reaches wrapped
  /// modules through an unwrapped module (`wrapped_esm_init_stmt_for_import_record`). Empty when
  /// the body calls none. The names of the chunk do not exist yet, so a wrapper of a module of the
  /// chunk and a wrapper that the chunk imports count as reachable in the chunk.
  fn init_obligation_targets(
    &self,
    chunk_idx: ChunkIdx,
    importer: &NormalModule,
    rec_idx: ImportRecordIdx,
    target_idx: ModuleIdx,
  ) -> Vec<WrappedEsmInitTarget> {
    let link_output = self.link_output;
    let options = self.options;
    let order_state = self.order_state;
    if !matches!(link_output.metas[target_idx].wrap_kind(), WrapKind::None)
      && !order_state.is_consumer_local_reexport_route(target_idx)
    {
      return vec![];
    }
    let rec = &importer.import_records[rec_idx];
    if !record_is_init_obligation(
      ObligationPurpose::Emit,
      order_state,
      importer,
      rec,
      rec_idx,
      true,
    ) {
      return vec![];
    }
    let symbol_db = &link_output.symbol_db;
    let module_to_chunk = &self.chunk_graph.module_to_chunk;
    let chunk = &self.chunk_graph.chunk_table[chunk_idx];
    let ctx = WrappedEsmInitTargetContext {
      importer,
      importer_meta: &link_output.metas[importer.idx],
      modules: &link_output.module_table.modules,
      metas: &link_output.metas,
      stmt_infos: &link_output.stmt_infos,
      symbol_db,
      constant_value_map: &link_output.global_constant_symbol_map,
      inline_const_mode: options.optimization.inline_const.map(|config| config.mode),
      order_wrap_state: order_state,
      strict_execution_order: options.is_strict_execution_order_enabled(),
    };
    collect_wrapped_esm_init_targets_for_import_record(
      &ctx,
      rec_idx,
      |symbol_ref| self.used_symbol_refs.contains(&symbol_ref),
      |wrapper_ref| {
        let wrapper_ref = symbol_db.canonical_ref_for(wrapper_ref);
        module_to_chunk[wrapper_ref.owner] == Some(chunk_idx)
          || chunk
            .imports_from_other_chunks
            .values()
            .flatten()
            .any(|item| symbol_db.canonical_ref_for(item.import_ref) == wrapper_ref)
      },
      |forwarding_module_idx| module_to_chunk[forwarding_module_idx] == Some(chunk_idx),
    )
  }

  /// Whether the importer prepares a deferred import of the module in its body:
  /// `__esmGather(init_x, ...) || await __esmGather()` (`deferred_import_preparation_stmt`). The
  /// preparation can evaluate modules with top-level await.
  fn deferred_import_has_preparation(&self, target_idx: ModuleIdx) -> bool {
    let meta = &self.link_output.metas[target_idx];
    matches!(meta.wrap_kind(), WrapKind::Esm)
      && meta.is_tla_or_contains_tla_dependency
      && meta.import_defer_tracked_deps.is_some()
  }

  /// Whether `chunk_idx` itself executes only declarations (no module body or tail runs when it
  /// loads), ignoring its static imports.
  fn compute_chunk_runs_only_declarations(&self, chunk_idx: ChunkIdx) -> bool {
    let chunk_graph = self.chunk_graph;
    let link_output = self.link_output;
    let chunk = &chunk_graph.chunk_table[chunk_idx];
    let runtime_idx = link_output.runtime.id();
    let is_lazy_host = matches!(chunk.kind, ChunkKind::EntryPoint { module, .. }
      if chunk_graph.lazy_dynamic_defer_host(module, &link_output.metas[module])
        == Some(chunk_idx));
    if let ChunkKind::EntryPoint { module: entry_id, .. } = chunk.kind
      && !is_lazy_host
      && (self.runs_by_tail(chunk_idx, entry_id)
        || self
          .order_state
          .consumer_local_namespace_targets(entry_id)
          .is_some_and(|targets| !targets.is_empty())
        || (chunk_graph.module_to_chunk[entry_id] != Some(chunk_idx)
          && !self.options.is_strict_execution_order_enabled()
          && !collect_entry_reexported_wrapper_inits(
            entry_id,
            &link_output.metas[entry_id],
            &link_output.metas,
            &link_output.module_table.modules,
            &link_output.symbol_db,
            None,
          )
          .is_empty()))
    {
      return false;
    }
    chunk.modules.iter().all(|&module_idx| {
      if module_idx == runtime_idx {
        return true;
      }
      let meta = &link_output.metas[module_idx];
      let is_wrapped = !matches!(meta.wrap_kind(), WrapKind::None)
        || self.order_state.has_order_wrapper(module_idx);
      if is_lazy_host {
        return is_wrapped;
      }
      matches!(chunk.kind, ChunkKind::Common)
        && is_wrapped
        && !chunk_graph.deferred_modules_run_at_load.contains(&module_idx)
    })
  }

  /// Whether loading `chunk_idx` itself can suspend at top-level `await` (ignoring its static
  /// imports, which are propagated by `precompute_chunk_load_facts`).
  fn chunk_suspends_at_load_directly(&self, chunk_idx: ChunkIdx) -> bool {
    let chunk_graph = self.chunk_graph;
    if chunk_graph.split_async_group_chunks.contains(&chunk_idx) {
      return true;
    }
    let chunk = &chunk_graph.chunk_table[chunk_idx];
    let link_output = self.link_output;
    if let ChunkKind::EntryPoint { module: entry_id, .. } = chunk.kind {
      let entry_meta = &link_output.metas[entry_id];
      if self.runs_by_tail(chunk_idx, entry_id)
        && self
          .order_state
          .esm_init_target(entry_id, entry_meta)
          .is_some_and(|target| target.tla_tainted)
      {
        return true;
      }
      if let Some(targets) = self.order_state.consumer_local_namespace_targets(entry_id)
        && targets.iter().any(|target| match *target {
          WrappedEsmInitTarget::Module(target) => self
            .order_state
            .esm_init_target(target, &link_output.metas[target])
            .is_some_and(|init| init.tla_tainted),
          WrappedEsmInitTarget::CjsCarrier(_) => false,
          WrappedEsmInitTarget::SharedDeferredEagerInit(target) => {
            link_output.metas[target].is_tla_or_contains_tla_dependency
          }
        })
      {
        return true;
      }
      if chunk_graph.module_to_chunk[entry_id] != Some(chunk_idx)
        && !self.options.is_strict_execution_order_enabled()
        && entry_meta.is_tla_or_contains_tla_dependency
        && collect_entry_reexported_wrapper_inits(
          entry_id,
          entry_meta,
          &link_output.metas,
          &link_output.module_table.modules,
          &link_output.symbol_db,
          None,
        )
        .iter()
        .any(|init| init.tla_tainted)
      {
        return true;
      }
    }
    let runtime_idx = link_output.runtime.id();
    chunk.modules.iter().any(|&module_idx| {
      if module_idx == runtime_idx {
        return false;
      }
      let meta = &link_output.metas[module_idx];
      if matches!(meta.wrap_kind(), WrapKind::None)
        || chunk_graph.deferred_modules_run_at_load.contains(&module_idx)
      {
        return meta.is_tla_or_contains_tla_dependency;
      }
      false
    })
  }
}
