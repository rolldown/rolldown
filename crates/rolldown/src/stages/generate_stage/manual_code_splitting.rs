use std::{
  borrow::Cow,
  cmp::{Ordering, Reverse},
  collections::BinaryHeap,
  path::Path,
  sync::Arc,
};

use arcstr::ArcStr;
use itertools::{Either, Itertools};
use oxc_index::IndexVec;
use rolldown_common::{
  Chunk, ChunkKind, ChunkingContext, EntryPoint, ManualCodeSplittingOptions, MatchGroup,
  MatchGroupName, Module, ModuleIdx, ModuleTable, ModuleTagBitSet, ModuleTagRegistry, NormalModule,
  UsedSymbolRefsBuilder,
};
use rolldown_error::BuildResult;
use rolldown_plugin::SharedPluginDriver;
use rolldown_utils::{BitSet, IndexBitSet, concat_string, xxhash::xxhash_with_base};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::utils::module_id_matcher::match_module_ids;
use crate::{
  SharedOptions, chunk_graph::ChunkGraph, stages::link_stage::LinkStageOutput,
  types::linking_metadata::LinkingMetadataVec,
};

use super::{
  GenerateStage,
  chunk_ext::{ChunkCreationReason, ChunkDebugExt},
  code_splitting::IndexSplittingInfo,
  dynamic_already_loaded::FoldWithoutGroups,
};

// `ModuleGroup` is a temporary representation of `Chunk`. A valid `ModuleGroup` would be converted to a `Chunk` in the end.
#[derive(Debug)]
struct ModuleGroup {
  name: ArcStr,
  match_group_index: usize,
  modules: FxHashSet<ModuleIdx>,
  priority: u32,
  sizes: f64,
  entries_aware_bits: Option<BitSet>,
}

/// Unique identity for each module group, used for deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ModuleGroupId {
  match_group_index: usize,
  name: ArcStr,
}

/// Lightweight representation used during entries_aware subgroup merge.
/// Contains only the fields needed for bitset-based merge operations.
#[derive(Clone)]
struct EntriesAwareSubgroup {
  bits: BitSet,
  modules: FxHashSet<ModuleIdx>,
  sizes: f64,
}

oxc_index::define_index_type! {
  struct ModuleGroupIdx = u32;
}

impl ModuleGroup {
  #[expect(clippy::cast_precision_loss)] // We consider `usize` to `f64` is safe here
  pub fn add_module(&mut self, module_idx: ModuleIdx, module_table: &ModuleTable) {
    if self.modules.insert(module_idx) {
      self.sizes += module_table[module_idx].size() as f64;
    }
  }

  #[expect(clippy::cast_precision_loss)] // We consider `usize` to `f64` is safe here
  pub fn remove_module(&mut self, module_idx: ModuleIdx, module_table: &ModuleTable) {
    if self.modules.remove(&module_idx) {
      self.sizes -= module_table[module_idx].size() as f64;
      self.sizes = f64::max(self.sizes, 0.0);
    }
  }
}

/// The chunks that the manual groups make, in the order they are emitted, decided before the
/// already-loaded fold. The fold sees each chunk in its cycle graph, and
/// `apply_manual_code_splitting` emits these chunks instead of deciding again, so the fold and the
/// groups agree on every module. See
/// internal-docs/code-splitting/implementation.md#dynamic-already-loaded-analysis.
pub struct ManualGroupPlan {
  groups: Vec<ModuleGroup>,
}

impl ManualGroupPlan {
  /// The index of the planned chunk that takes each module.
  pub(super) fn chunk_by_module(&self, module_count: usize) -> IndexVec<ModuleIdx, Option<usize>> {
    let mut chunk_by_module = oxc_index::index_vec![None; module_count];
    for (chunk, group) in self.groups.iter().enumerate() {
      for &module_idx in &group.modules {
        chunk_by_module[module_idx] = Some(chunk);
      }
    }
    chunk_by_module
  }

  pub(super) fn chunk_count(&self) -> usize {
    self.groups.len()
  }
}

/// The included normal modules that `keep` keeps, sorted by `stable_id` so that user-supplied
/// `test` and `name` functions are invoked in a deterministic order. Without this, a stateful
/// function would produce different chunk assignments across runs because `ModuleIdx` is assigned
/// in module-load completion order, which varies with parallel `resolveId`/`load`.
fn sorted_candidate_modules(
  link_output: &LinkStageOutput,
  keep: impl Fn(&NormalModule) -> bool,
) -> Vec<&NormalModule> {
  link_output
    .module_table
    .modules
    .iter()
    .filter_map(Module::as_normal)
    .filter(|module| link_output.metas[module.idx].is_included && keep(module))
    .sorted_unstable_by(|a, b| a.stable_id.cmp(&b.stable_id))
    .collect_vec()
}

async fn test_group(match_group: &MatchGroup, modules: &[&NormalModule]) -> BuildResult<Vec<bool>> {
  match &match_group.test {
    None => Ok(vec![true; modules.len()]),
    Some(test) => {
      let ids = modules.iter().map(|module| module.id.as_str()).collect_vec();
      match_module_ids(test, &ids, "a `codeSplitting` group `test` function").await
    }
  }
}

/// Decides which modules each group chunk takes, without creating chunks.
struct GroupPlanner<'a> {
  link_output: &'a LinkStageOutput,
  index_splitting_info: &'a IndexSplittingInfo,
  options: &'a SharedOptions,
  chunking_options: &'a ManualCodeSplittingOptions,
  match_groups: Vec<&'a MatchGroup>,
  /// Precomputed tag bitsets per match group (parallel to `match_groups`).
  /// `None` if the group has no `tags` filter.
  match_group_required_tags: Vec<Option<ModuleTagBitSet>>,
  plugin_driver: &'a SharedPluginDriver,
  /// The modules placed before the groups.
  module_to_assigned: &'a IndexBitSet<ModuleIdx>,
}

impl GroupPlanner<'_> {
  async fn plan(&self) -> BuildResult<ManualGroupPlan> {
    let (mut module_groups, entries_aware_groups) = self.build_module_groups().await?;

    if module_groups.iter().all(|group| group.modules.is_empty())
      && entries_aware_groups.iter().all(|group| group.modules.is_empty())
    {
      return Ok(ManualGroupPlan { groups: vec![] });
    }

    self.process_entries_aware_groups(entries_aware_groups, &mut module_groups);

    let module_groups = self.into_priority_sorted_groups(module_groups);
    Ok(ManualGroupPlan { groups: self.select_emitted_groups(module_groups) })
  }

  /// Runs the checks that sit between a group's `test` call and its `name` call.
  ///
  /// They read data that only Rust holds. That is why `test` and `name` need two calls.
  fn passes_static_filters(
    &self,
    match_group_index: usize,
    match_group: &MatchGroup,
    module: &NormalModule,
  ) -> bool {
    let splitting_info = &self.index_splitting_info[module.idx];

    // Filter by module tags. See internal-docs/module-tags/implementation.md
    if let Some(required_tags) = &self.match_group_required_tags[match_group_index] {
      if !splitting_info.tags_bit_set.contains_all(required_tags) {
        return false;
      }
    }

    let allow_min_module_size =
      match_group.min_module_size.map_or(self.chunking_options.min_module_size, Some);
    let allow_max_module_size =
      match_group.max_module_size.map_or(self.chunking_options.max_module_size, Some);

    let is_min_module_size_satisfied =
      allow_min_module_size.is_none_or(|min_module_size| module.size() >= min_module_size);
    let is_max_module_size_satisfied =
      allow_max_module_size.is_none_or(|max_module_size| module.size() <= max_module_size);

    if !is_min_module_size_satisfied || !is_max_module_size_satisfied {
      return false;
    }

    if let Some(allow_min_share_count) =
      match_group.min_share_count.map_or(self.chunking_options.min_share_count, Some)
    {
      if splitting_info.share_count < allow_min_share_count {
        return false;
      }
    }

    true
  }

  async fn build_module_groups(
    &self,
  ) -> BuildResult<(IndexVec<ModuleGroupIdx, ModuleGroup>, Vec<ModuleGroup>)> {
    let mut module_groups: IndexVec<ModuleGroupIdx, ModuleGroup> = IndexVec::default();
    let mut group_idx_by_id: FxHashMap<ModuleGroupId, ModuleGroupIdx> = FxHashMap::default();

    let mut entries_aware_groups: Vec<ModuleGroup> = Vec::new();
    let mut entries_aware_idx_by_id: FxHashMap<ModuleGroupId, usize> = FxHashMap::default();

    let candidate_modules = sorted_candidate_modules(self.link_output, |module| {
      !self.module_to_assigned.has_bit(module.idx)
    });

    // `test` and `name` are JS callbacks, so one call per module would cross the napi boundary
    // M * G times. One batched call per group replaces that.
    //
    // A group cannot narrow `candidate_modules` to what earlier groups left behind. Priority
    // resolves the overlap later, in `select_emitted_groups`. If this loop dropped matched
    // modules, a module would go to the first group in the list, not to the group with the
    // highest priority.
    let ctx = ChunkingContext::new(
      Arc::clone(&self.plugin_driver.module_infos),
      Arc::clone(&self.plugin_driver.module_side_effects_overrides),
    );

    for (match_group_index, match_group) in self.match_groups.iter().copied().enumerate() {
      let matched = test_group(match_group, &candidate_modules).await?;
      let captured = candidate_modules
        .iter()
        .copied()
        .zip(matched)
        .filter(|(module, is_matched)| {
          *is_matched && self.passes_static_filters(match_group_index, match_group, module)
        })
        .map(|(module, _)| module)
        .collect_vec();

      if captured.is_empty() {
        continue;
      }

      let names = match &match_group.name {
        MatchGroupName::Static(name) => vec![Some(Cow::Borrowed(name.as_str())); captured.len()],
        MatchGroupName::Dynamic(_) => {
          let module_ids = captured.iter().map(|module| module.id.to_string()).collect_vec();
          match_group.name.values(&ctx, module_ids).await?
        }
      };

      for (normal_module, group_name) in captured.into_iter().zip(names) {
        let Some(group_name) = group_name else {
          // Group which doesn't have a name will be ignored.
          continue;
        };
        let group_name = ArcStr::from(group_name.as_ref());

        let entries_aware = match_group.entries_aware.unwrap_or(false);
        let module_group_id = ModuleGroupId { match_group_index, name: group_name.clone() };

        let include_dependencies_recursively = match_group
          .include_dependencies_recursively
          .or(self.chunking_options.include_dependencies_recursively)
          .unwrap_or(true);

        let group: &mut ModuleGroup = if entries_aware {
          let idx = match entries_aware_idx_by_id.entry(module_group_id) {
            std::collections::hash_map::Entry::Occupied(occupied) => *occupied.get(),
            std::collections::hash_map::Entry::Vacant(vacant) => {
              let idx = entries_aware_groups.len();
              entries_aware_groups.push(ModuleGroup {
                modules: FxHashSet::default(),
                match_group_index,
                priority: match_group.priority.unwrap_or(0),
                name: group_name,
                sizes: 0.0,
                entries_aware_bits: None,
              });
              *vacant.insert(idx)
            }
          };
          &mut entries_aware_groups[idx]
        } else {
          let idx = match group_idx_by_id.entry(module_group_id) {
            std::collections::hash_map::Entry::Occupied(occupied) => *occupied.get(),
            std::collections::hash_map::Entry::Vacant(vacant) => {
              let idx = module_groups.push(ModuleGroup {
                modules: FxHashSet::default(),
                match_group_index,
                priority: match_group.priority.unwrap_or(0),
                name: group_name,
                sizes: 0.0,
                entries_aware_bits: None,
              });
              *vacant.insert(idx)
            }
          };
          &mut module_groups[idx]
        };

        add_module_and_dependencies_to_group_recursively(
          group,
          normal_module.idx,
          &self.link_output.metas,
          &self.link_output.module_table,
          self.module_to_assigned,
          include_dependencies_recursively,
        );
      }
    }

    Ok((module_groups, entries_aware_groups))
  }

  /// Post-process entries_aware groups: split each group's modules by bitset pattern,
  /// optionally merge small subgroups, then push finalized subgroups into module_groups.
  #[expect(clippy::cast_precision_loss)]
  fn process_entries_aware_groups(
    &self,
    entries_aware_groups: Vec<ModuleGroup>,
    module_groups: &mut IndexVec<ModuleGroupIdx, ModuleGroup>,
  ) {
    for group in entries_aware_groups {
      if group.modules.is_empty() {
        continue;
      }

      let match_group_index = group.match_group_index;
      let name = group.name.clone();
      let priority = group.priority;
      let merge_threshold =
        self.match_groups[match_group_index].entries_aware_merge_threshold.unwrap_or(0.0);
      let group_modules = group.modules.into_iter();
      // Merge ties use subgroup keys, so assign them in execution order.
      // See internal-docs/manual-code-splitting/implementation.md.
      let group_modules = if merge_threshold > 0.0 {
        Either::Left(
          group_modules
            .sorted_unstable_by_key(|idx| self.link_output.module_table[*idx].exec_order()),
        )
      } else {
        Either::Right(group_modules)
      };

      // Group modules by their bitset pattern into subgroups
      let mut bits_to_key: FxHashMap<BitSet, u32> = FxHashMap::default();
      let mut subgroups: FxHashMap<u32, EntriesAwareSubgroup> = FxHashMap::default();
      let mut next_key: u32 = 0;
      for module_idx in group_modules {
        let bits = &self.index_splitting_info[module_idx].bits;
        let key = match bits_to_key.entry(bits.clone()) {
          std::collections::hash_map::Entry::Occupied(occupied) => *occupied.get(),
          std::collections::hash_map::Entry::Vacant(vacant) => {
            let key = next_key;
            next_key = next_key.checked_add(1).expect("entries-aware subgroup key overflow");
            subgroups.insert(
              key,
              EntriesAwareSubgroup {
                bits: bits.clone(),
                modules: FxHashSet::default(),
                sizes: 0.0,
              },
            );
            *vacant.insert(key)
          }
        };
        let subgroup = subgroups.get_mut(&key).expect("subgroup key should exist");
        if subgroup.modules.insert(module_idx) {
          subgroup.sizes += self.link_output.module_table[module_idx].size() as f64;
        }
      }

      // Optionally merge small subgroups
      if merge_threshold > 0.0 && subgroups.len() > 1 {
        // Merging non-adjacent levels of the entry-set graph can make an entry load one of
        // its own importers. Preserve the original entry sets if this creates a cycle through
        // deferred initialization. See internal-docs/manual-code-splitting/implementation.md.
        let original = (self.options.experimental.is_import_defer_enabled()
          && subgroups.values().any(|g| {
            g.modules.iter().any(|&idx| self.link_output.metas[idx].wrapped_by_import_defer)
          }))
        .then(|| subgroups.clone());
        let keys: Vec<u32> = subgroups.keys().copied().collect();
        merge_entries_aware_subgroups(
          &mut subgroups,
          &keys,
          merge_threshold,
          &self.link_output.module_table,
        );
        if let Some(original) = original
          && self.subgroups_form_cycle(&subgroups)
        {
          subgroups = original;
        }
      }

      // Convert each subgroup into a ModuleGroup and push into the IndexVec
      for (_, subgroup) in subgroups {
        if subgroup.modules.is_empty() {
          continue;
        }
        module_groups.push(ModuleGroup {
          name: name.clone(),
          match_group_index,
          modules: subgroup.modules,
          priority,
          sizes: subgroup.sizes,
          entries_aware_bits: Some(subgroup.bits),
        });
      }
    }
  }

  fn subgroups_form_cycle(&self, subgroups: &FxHashMap<u32, EntriesAwareSubgroup>) -> bool {
    let owners: FxHashMap<_, _> = subgroups
      .iter()
      .flat_map(|(&key, group)| group.modules.iter().map(move |&module| (module, key)))
      .collect();
    let mut graph = petgraph::graphmap::DiGraphMap::<u32, ()>::new();
    for (&module, &key) in &owners {
      for dep in &self.link_output.metas[module].load_dependencies {
        if let Some(&other) = owners.get(dep)
          && other != key
        {
          graph.add_edge(key, other, ());
        }
      }
    }
    petgraph::algo::toposort(&graph, None).is_err()
  }

  fn into_priority_sorted_groups(
    &self,
    module_groups: IndexVec<ModuleGroupIdx, ModuleGroup>,
  ) -> Vec<ModuleGroup> {
    let mut module_groups =
      module_groups.into_iter().filter(|group| !group.modules.is_empty()).collect::<Vec<_>>();
    if module_groups.is_empty() {
      return module_groups;
    }

    // - Higher priority group goes first.
    // - If two groups have the same priority, the one with the lower index goes first.
    // - If two groups have the same priority and index, we use dictionary order to sort them.
    // Outer `Reverse` is due to we're gonna use `pop` consume the vector.
    module_groups.sort_by_cached_key(|item| {
      Reverse((Reverse(item.priority), item.match_group_index, item.name.clone()))
    });

    module_groups
  }

  /// Picks the groups that become chunks, in the order they are emitted. A picked group's modules
  /// leave the groups after it, which can then fall below `minSize`.
  fn select_emitted_groups(&self, mut module_groups: Vec<ModuleGroup>) -> Vec<ModuleGroup> {
    let mut emitted = vec![];
    while let Some(group) = module_groups.pop() {
      if group.modules.is_empty() {
        continue;
      }

      let allow_min_size = self.match_groups[group.match_group_index]
        .min_size
        .map_or(self.chunking_options.min_size, Some)
        .unwrap_or(0.0);

      if group.sizes < allow_min_size {
        continue;
      }

      if let Some(allow_max_size) = self.match_groups[group.match_group_index]
        .max_size
        .map_or(self.chunking_options.max_size, Some)
      {
        if group.sizes > allow_max_size {
          if let Some((left, right)) =
            self.try_split_oversized_group(&group, allow_min_size, allow_max_size)
          {
            module_groups.push(left);
            module_groups.push(right);
            continue;
          }
        }
      }

      for &module_idx in &group.modules {
        for remaining in &mut module_groups {
          remaining.remove_module(module_idx, &self.link_output.module_table);
        }
      }
      emitted.push(group);
    }
    emitted
  }

  fn try_split_oversized_group(
    &self,
    group: &ModuleGroup,
    min_size: f64,
    max_size: f64,
  ) -> Option<(ModuleGroup, ModuleGroup)> {
    if group.modules.len() < 2 {
      return None;
    }

    let mut modules = group.modules.iter().copied().collect::<Vec<_>>();
    // Split by lexical relevance first (stable module id), then by size constraints,
    // without introducing circular chunk dependencies.
    // See internal-docs/manual-code-splitting/implementation.md.
    modules.sort_unstable_by(|lhs, rhs| {
      let lhs_module = &self.link_output.module_table[*lhs];
      let rhs_module = &self.link_output.module_table[*rhs];
      lhs_module
        .stable_id()
        .cmp(rhs_module.stable_id())
        .then(lhs_module.exec_order().cmp(&rhs_module.exec_order()))
    });

    let pos_by_module: FxHashMap<ModuleIdx, usize> =
      modules.iter().enumerate().map(|(pos, &module_idx)| (module_idx, pos)).collect();
    let strict_order = self.options.is_strict_execution_order_enabled();
    let mut edges = Vec::new();
    for (src, &module_idx) in modules.iter().enumerate() {
      let meta = &self.link_output.metas[module_idx];
      let deps = meta
        .load_dependencies
        .iter()
        .chain(strict_order.then_some(&meta.dependencies).into_iter().flatten());
      for &dep in deps {
        if let Some(&dst) = pos_by_module.get(&dep)
          && src != dst
        {
          edges.push((src, dst));
        }
      }
    }

    let (left_indices, right_indices, left_size, right_size) = find_relevance_split_index(
      &modules,
      &self.link_output.module_table,
      &edges,
      min_size,
      max_size,
    )?;

    Some((
      ModuleGroup {
        name: group.name.clone(),
        match_group_index: group.match_group_index,
        modules: left_indices.into_iter().map(|idx| modules[idx]).collect(),
        priority: group.priority,
        sizes: left_size,
        entries_aware_bits: group.entries_aware_bits.clone(),
      },
      ModuleGroup {
        name: group.name.clone(),
        match_group_index: group.match_group_index,
        modules: right_indices.into_iter().map(|idx| modules[idx]).collect(),
        priority: group.priority,
        sizes: right_size,
        entries_aware_bits: group.entries_aware_bits.clone(),
      },
    ))
  }
}

struct GroupEmitter<'a> {
  link_output: &'a LinkStageOutput,
  index_splitting_info: &'a IndexSplittingInfo,
  options: &'a SharedOptions,
  match_groups: &'a [&'a MatchGroup],
  input_base: &'a ArcStr,
  chunk_graph: &'a mut ChunkGraph,
  module_to_assigned: &'a mut IndexBitSet<ModuleIdx>,
  flattened_entries: Vec<&'a EntryPoint>,
}

impl GroupEmitter<'_> {
  fn emit_chunk_from_group(&mut self, group: &ModuleGroup) {
    let first_module_bits =
      &self.index_splitting_info[group.modules.iter().next().copied().expect("must have one")].bits;

    let entries_aware = self.match_groups[group.match_group_index].entries_aware.unwrap_or(false);
    let chunk_bits = if entries_aware {
      group.entries_aware_bits.as_ref().unwrap_or(first_module_bits)
    } else {
      first_module_bits
    };

    let chunk_name = if entries_aware {
      derive_entries_aware_chunk_name(
        &group.name,
        chunk_bits,
        &self.flattened_entries,
        self.link_output,
      )
    } else {
      group.name.clone()
    };

    let mut chunk = Chunk::new(
      Some(chunk_name),
      None,
      chunk_bits.clone(),
      vec![],
      ChunkKind::Common,
      self.input_base.clone(),
      None,
    );
    chunk.add_creation_reason(
      ChunkCreationReason::ManualCodeSplittingGroup {
        name: &group.name,
        group_index: group.match_group_index.try_into().unwrap(),
        bits: if entries_aware { Some(chunk_bits) } else { None },
        link_output: self.link_output,
      },
      self.options,
    );

    let chunk_idx = self.chunk_graph.add_chunk(chunk);

    group.modules.iter().copied().for_each(|module_idx| {
      self.chunk_graph.chunk_table[chunk_idx]
        .bits
        .union(&self.index_splitting_info[module_idx].bits);
      self.chunk_graph.add_module_to_chunk(
        module_idx,
        chunk_idx,
        self.link_output.metas[module_idx].depended_runtime_helper,
      );
      self.module_to_assigned.set_bit(module_idx);
    });
  }
}

impl GenerateStage<'_> {
  /// `extract_standalone_runtime_chunk` places the runtime module before the groups, and nothing
  /// else.
  pub(super) fn modules_assigned_before_manual_groups(&self) -> IndexBitSet<ModuleIdx> {
    let mut module_to_assigned = IndexBitSet::new(self.link_output.module_table.modules.len());
    let runtime_module_idx = self.link_output.runtime.id();
    if !self.options.code_splitting.is_disabled()
      && self.link_output.metas[runtime_module_idx].is_included
    {
      module_to_assigned.set_bit(runtime_module_idx);
    }
    module_to_assigned
  }

  /// Plans the group chunks before the already-loaded fold, which must know which modules the
  /// groups take. The fold has work only with dynamic entries; without them, or without groups,
  /// this returns `None`, and `apply_manual_code_splitting` plans the chunks itself.
  ///
  /// The groups run after the fold, so they see the bits without the dynamic entries that the fold
  /// drops. The plan sees the same bits: `fold_without_groups` first writes the bits that the fold
  /// gives each module when its cycle graph has no group chunk, which is the fold that runs when
  /// the groups are decided after it. A group then counts the shares of a module and splits
  /// `entriesAware` chunks as it does after that fold. The fold against the plan starts from what
  /// `fold_without_groups` returns.
  pub(super) async fn plan_manual_groups_for_fold(
    &self,
    index_splitting_info: &mut IndexSplittingInfo,
    chunk_graph: &ChunkGraph,
    entries_len: u32,
    used_symbol_refs_builder: &UsedSymbolRefsBuilder,
    tag_registry: &ModuleTagRegistry,
  ) -> BuildResult<Option<(ManualGroupPlan, FoldWithoutGroups)>> {
    let has_dynamic_entries = self
      .link_output
      .entries
      .values()
      .flatten()
      .any(|entry_point| entry_point.kind.is_dynamic_import());
    if !has_dynamic_entries {
      return Ok(None);
    }
    let Some(chunking_options) = &self.options.manual_code_splitting else {
      return Ok(None);
    };
    let Some(match_groups) = chunking_options
      .groups
      .as_ref()
      .filter(|groups| !groups.is_empty())
      .map(|groups| groups.iter().collect::<Vec<_>>())
    else {
      return Ok(None);
    };
    let Some(fold) = self.fold_without_groups(
      index_splitting_info,
      chunk_graph,
      entries_len,
      used_symbol_refs_builder,
    ) else {
      return Ok(None);
    };
    let module_to_assigned = self.modules_assigned_before_manual_groups();
    let result = self
      .plan_manual_groups(
        chunking_options,
        match_groups,
        index_splitting_info,
        &module_to_assigned,
        tag_registry,
      )
      .await
      .map(|plan| (plan, fold));
    if result.is_err() {
      // `apply_manual_code_splitting` does not run, so release the JS module-info cache here.
      if let Some(invalidate_module_info_cache) =
        &chunking_options.internal_invalidate_module_info_cache
      {
        invalidate_module_info_cache.call().await?;
      }
    }
    result.map(Some)
  }

  async fn plan_manual_groups(
    &self,
    chunking_options: &ManualCodeSplittingOptions,
    match_groups: Vec<&MatchGroup>,
    index_splitting_info: &IndexSplittingInfo,
    module_to_assigned: &IndexBitSet<ModuleIdx>,
    tag_registry: &ModuleTagRegistry,
  ) -> BuildResult<ManualGroupPlan> {
    let match_group_required_tags: Vec<Option<ModuleTagBitSet>> = match_groups
      .iter()
      .map(|group| group.tags.as_ref().map(|tags| tag_registry.compile_tags_to_bit_set(tags)))
      .collect();
    GroupPlanner {
      link_output: self.link_output,
      index_splitting_info,
      options: self.options,
      chunking_options,
      match_groups,
      match_group_required_tags,
      plugin_driver: self.plugin_driver,
      module_to_assigned,
    }
    .plan()
    .await
  }

  pub async fn apply_manual_code_splitting(
    &self,
    plan: Option<ManualGroupPlan>,
    index_splitting_info: &IndexSplittingInfo,
    module_to_assigned: &mut IndexBitSet<ModuleIdx>,
    chunk_graph: &mut ChunkGraph,
    input_base: &ArcStr,
    tag_registry: &ModuleTagRegistry,
  ) -> BuildResult<()> {
    let Some(chunking_options) = &self.options.manual_code_splitting else {
      return Ok(());
    };

    let Some(match_groups) =
      chunking_options.groups.as_ref().map(|inner| inner.iter().collect::<Vec<_>>())
    else {
      return Ok(());
    };

    if match_groups.is_empty() {
      return Ok(());
    }

    let plan = match plan {
      Some(plan) => {
        debug_assert!({
          let expected = self.modules_assigned_before_manual_groups();
          (0..self.link_output.module_table.modules.len()).map(ModuleIdx::from_usize).all(
            |module_idx| expected.has_bit(module_idx) == module_to_assigned.has_bit(module_idx),
          )
        });
        Ok(plan)
      }
      None => {
        self
          .plan_manual_groups(
            chunking_options,
            match_groups.clone(),
            index_splitting_info,
            module_to_assigned,
            tag_registry,
          )
          .await
      }
    };
    let result = plan.map(|plan| {
      let mut emitter = GroupEmitter {
        link_output: self.link_output,
        index_splitting_info,
        options: self.options,
        match_groups: &match_groups,
        input_base,
        chunk_graph,
        module_to_assigned,
        flattened_entries: self
          .link_output
          .entries
          .iter()
          .flat_map(|(_idx, entries)| entries.iter())
          .collect(),
      };
      for group in &plan.groups {
        emitter.emit_chunk_from_group(group);
      }
    });
    // Release the JS module-info cache on both success and failure.
    // See internal-docs/manual-code-splitting/implementation.md.
    if let Some(invalidate_module_info_cache) =
      &chunking_options.internal_invalidate_module_info_cache
    {
      return result.and(invalidate_module_info_cache.call().await.map_err(Into::into));
    }
    result
  }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct OrderedSize(f64);

impl Eq for OrderedSize {}

impl PartialOrd for OrderedSize {
  fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
    Some(self.cmp(other))
  }
}

impl Ord for OrderedSize {
  fn cmp(&self, other: &Self) -> Ordering {
    self.0.total_cmp(&other.0)
  }
}

fn merge_entries_aware_subgroups(
  subgroups: &mut FxHashMap<u32, EntriesAwareSubgroup>,
  group_keys: &[u32],
  threshold: f64,
  module_table: &ModuleTable,
) {
  let mut version_by_key: FxHashMap<u32, u32> = FxHashMap::default();
  let mut unqualified_heap: BinaryHeap<Reverse<(OrderedSize, u32, u32)>> = BinaryHeap::new();

  for &group_key in group_keys {
    let Some(group) = subgroups.get(&group_key) else {
      continue;
    };
    if is_below_merge_threshold(group.sizes, threshold) && !group.modules.is_empty() {
      unqualified_heap.push(Reverse((
        OrderedSize(group.sizes),
        group_key,
        current_version(&version_by_key, group_key),
      )));
    }
  }

  while let Some(Reverse((_size, candidate_key, candidate_version))) = unqualified_heap.pop() {
    let Some(candidate_group) = subgroups.get(&candidate_key) else {
      continue;
    };
    if candidate_group.modules.is_empty()
      || candidate_version != current_version(&version_by_key, candidate_key)
      || !is_below_merge_threshold(candidate_group.sizes, threshold)
    {
      continue;
    }

    let candidate_bits = &candidate_group.bits;

    let mut best_target = None;
    for &target_key in group_keys {
      if target_key == candidate_key {
        continue;
      }

      let Some(target_group) = subgroups.get(&target_key) else {
        continue;
      };
      if target_group.modules.is_empty() {
        continue;
      }

      let score = (
        symmetric_difference_count(candidate_bits, &target_group.bits),
        OrderedSize(target_group.sizes),
        target_key,
      );
      if best_target.is_none_or(|best| score < best) {
        best_target = Some(score);
      }
    }

    let Some((_extra_count, _target_size, target_key)) = best_target else {
      continue;
    };

    merge_subgroups(subgroups, candidate_key, target_key, module_table);
    bump_version(&mut version_by_key, candidate_key);
    bump_version(&mut version_by_key, target_key);

    let Some(target_group) = subgroups.get(&target_key) else {
      continue;
    };
    if is_below_merge_threshold(target_group.sizes, threshold) && !target_group.modules.is_empty() {
      unqualified_heap.push(Reverse((
        OrderedSize(target_group.sizes),
        target_key,
        current_version(&version_by_key, target_key),
      )));
    }
  }
}

fn merge_subgroups(
  subgroups: &mut FxHashMap<u32, EntriesAwareSubgroup>,
  from_key: u32,
  to_key: u32,
  module_table: &ModuleTable,
) {
  if from_key == to_key {
    return;
  }

  let Some(mut from_group) = subgroups.remove(&from_key) else {
    return;
  };
  let Some(to_group) = subgroups.get_mut(&to_key) else {
    subgroups.insert(from_key, from_group);
    return;
  };

  to_group.modules.extend(from_group.modules.drain());
  to_group.sizes = sum_group_sizes(&to_group.modules, module_table);
  to_group.bits.union(&from_group.bits);
}

fn symmetric_difference_count(lhs: &BitSet, rhs: &BitSet) -> usize {
  let lhs_extra = lhs.index_of_one().filter(|bit| !rhs.has_bit(*bit)).count();
  let rhs_extra = rhs.index_of_one().filter(|bit| !lhs.has_bit(*bit)).count();
  lhs_extra + rhs_extra
}

fn is_below_merge_threshold(size: f64, threshold: f64) -> bool {
  size > 0.0 && size < threshold
}

fn current_version(version_by_key: &FxHashMap<u32, u32>, key: u32) -> u32 {
  version_by_key.get(&key).copied().unwrap_or(0)
}

fn bump_version(version_by_key: &mut FxHashMap<u32, u32>, key: u32) {
  let next_version = current_version(version_by_key, key).wrapping_add(1);
  version_by_key.insert(key, next_version);
}

#[expect(clippy::cast_precision_loss)] // We consider `usize` to `f64` is safe here.
fn sum_group_sizes(modules: &FxHashSet<ModuleIdx>, module_table: &ModuleTable) -> f64 {
  modules.iter().map(|module_idx| module_table[*module_idx].size() as f64).sum()
}

#[expect(clippy::cast_precision_loss)] // We consider `usize` to `f64` is safe here.
fn module_size(module_idx: ModuleIdx, module_table: &ModuleTable) -> f64 {
  module_table[module_idx].size() as f64
}

/// Similarity differences within this threshold are treated as insignificant ties,
/// allowing size-based criteria to decide. Value of 10 equals one character position's
/// max score, absorbing digit-level ASCII noise while preserving directory boundary signals.
const SIMILARITY_SIGNIFICANCE_THRESHOLD: i32 = 10;

fn stable_id_similarity(lhs: &str, rhs: &str) -> i32 {
  lhs.as_bytes().iter().zip(rhs.as_bytes()).fold(0, |acc, (lhs_char, rhs_char)| {
    acc + (10 - (i32::from(*lhs_char) - i32::from(*rhs_char)).abs()).max(0)
  })
}

fn find_relevance_split_index(
  modules: &[ModuleIdx],
  module_table: &ModuleTable,
  edges: &[(usize, usize)],
  min_size: f64,
  max_size: f64,
) -> Option<(Vec<usize>, Vec<usize>, f64, f64)> {
  if modules.len() < 2 {
    return None;
  }

  let keys = modules
    .iter()
    .map(|module_idx| module_table[*module_idx].stable_id().as_str())
    .collect::<Vec<_>>();
  let sizes =
    modules.iter().map(|module_idx| module_size(*module_idx, module_table)).collect::<Vec<_>>();
  pick_acyclic_relevance_split(&keys, &sizes, edges, min_size, max_size)
}

fn pick_acyclic_relevance_split(
  keys: &[&str],
  sizes: &[f64],
  edges: &[(usize, usize)],
  min_size: f64,
  max_size: f64,
) -> Option<(Vec<usize>, Vec<usize>, f64, f64)> {
  debug_assert_eq!(keys.len(), sizes.len());
  let len = keys.len();
  if len < 2 {
    return None;
  }

  if edges.is_empty() {
    let (split, left_size, right_size) =
      pick_relevance_split_index(keys, sizes, min_size, max_size, |_| true)?;
    return Some(((0..split).collect(), (split..len).collect(), left_size, right_size));
  }

  // A lexical cut at `k` creates a chunk cycle iff edges cross both `..k -> k..` and `k.. -> ..k`.
  let mut diff = vec![(0_isize, 0_isize); len + 1];
  for &(src, dst) in edges {
    debug_assert!(src < len && dst < len);
    if src < dst {
      diff[src + 1].0 += 1;
      diff[dst + 1].0 -= 1;
    } else if src > dst {
      diff[dst + 1].1 += 1;
      diff[src + 1].1 -= 1;
    }
  }
  let mut cyclic_split = vec![false; len];
  let (mut forward, mut backward) = (0_isize, 0_isize);
  for k in 1..len {
    forward += diff[k].0;
    backward += diff[k].1;
    cyclic_split[k] = forward > 0 && backward > 0;
  }

  if let Some((split, left_size, right_size)) =
    pick_relevance_split_index(keys, sizes, min_size, max_size, |k| !cyclic_split[k])
  {
    return Some(((0..split).collect(), (split..len).collect(), left_size, right_size));
  }

  pick_topological_scc_split(keys, sizes, edges, min_size, max_size)
}

fn pick_topological_scc_split(
  keys: &[&str],
  sizes: &[f64],
  edges: &[(usize, usize)],
  min_size: f64,
  max_size: f64,
) -> Option<(Vec<usize>, Vec<usize>, f64, f64)> {
  let len = keys.len();
  let mut graph = petgraph::graphmap::DiGraphMap::<usize, ()>::with_capacity(len, edges.len());
  for idx in 0..len {
    graph.add_node(idx);
  }
  for &(src, dst) in edges {
    if src != dst {
      graph.add_edge(src, dst, ());
    }
  }

  let sccs = rolldown_utils::tarjan_scc(&graph);
  let scc_count = sccs.len();
  if scc_count < 2 {
    return None;
  }

  let mut scc_of = vec![0_usize; len];
  let mut scc_min_pos = vec![usize::MAX; scc_count];
  let mut scc_sizes = vec![0.0_f64; scc_count];
  for (scc_id, members) in sccs.iter().enumerate() {
    for &idx in members {
      scc_of[idx] = scc_id;
      scc_min_pos[scc_id] = scc_min_pos[scc_id].min(idx);
      scc_sizes[scc_id] += sizes[idx];
    }
  }

  let scc_edges: FxHashSet<(usize, usize)> =
    edges.iter().map(|&(s, d)| (scc_of[s], scc_of[d])).filter(|(s, d)| s != d).collect();

  // Try dependency-first then importer-first order in case `min_size` only allows one direction.
  for reverse_edges in [true, false] {
    let mut adj = vec![Vec::new(); scc_count];
    let mut in_degree = vec![0_usize; scc_count];
    for &(src, dst) in &scc_edges {
      let (from, to) = if reverse_edges { (dst, src) } else { (src, dst) };
      adj[from].push(to);
      in_degree[to] += 1;
    }

    // Deterministic Kahn topological sort: each SCC's `scc_min_pos` is unique.
    let mut ready: BinaryHeap<Reverse<(usize, usize)>> = in_degree
      .iter()
      .enumerate()
      .filter_map(|(id, &deg)| (deg == 0).then_some(Reverse((scc_min_pos[id], id))))
      .collect();
    let mut order = Vec::with_capacity(scc_count);
    while let Some(Reverse((_, id))) = ready.pop() {
      order.push(id);
      for &next in &adj[id] {
        in_degree[next] -= 1;
        if in_degree[next] == 0 {
          ready.push(Reverse((scc_min_pos[next], next)));
        }
      }
    }
    debug_assert_eq!(order.len(), scc_count);

    let ordered_keys: Vec<&str> = order.iter().map(|&id| keys[scc_min_pos[id]]).collect();
    let ordered_sizes: Vec<f64> = order.iter().map(|&id| scc_sizes[id]).collect();
    if let Some((split, left_size, right_size)) =
      pick_relevance_split_index(&ordered_keys, &ordered_sizes, min_size, max_size, |_| true)
    {
      let left = order[..split].iter().flat_map(|&id| sccs[id].iter().copied()).collect();
      let right = order[split..].iter().flat_map(|&id| sccs[id].iter().copied()).collect();
      return Some((left, right, left_size, right_size));
    }
  }

  None
}

fn pick_relevance_split_index(
  keys: &[&str],
  sizes: &[f64],
  min_size: f64,
  max_size: f64,
  can_split: impl Fn(usize) -> bool,
) -> Option<(usize, f64, f64)> {
  debug_assert_eq!(keys.len(), sizes.len());
  if keys.len() < 2 || sizes.len() < 2 {
    return None;
  }

  let mut prefix_sizes = Vec::with_capacity(sizes.len() + 1);
  prefix_sizes.push(0.0);
  for size in sizes {
    let next_size = prefix_sizes.last().copied().unwrap_or_default() + *size;
    prefix_sizes.push(next_size);
  }

  let total_size = prefix_sizes.last().copied().unwrap_or_default();

  // Find the leftmost split point that can satisfy min_size for the left group.
  let mut left_bound = 1;
  while left_bound < sizes.len() && prefix_sizes[left_bound] < min_size {
    left_bound += 1;
  }

  // Find the rightmost split point that can satisfy min_size for the right group.
  let mut right_bound = sizes.len() - 1;
  while right_bound > 0 && total_size - prefix_sizes[right_bound] < min_size {
    right_bound -= 1;
  }

  if left_bound > right_bound {
    return None;
  }

  let mut best_split_index = None;
  let mut best_similarity = i32::MAX;
  let mut best_oversized_side_count = usize::MAX;
  let mut best_max_side_size = f64::INFINITY;

  for split_index in left_bound..=right_bound {
    if !can_split(split_index) {
      continue;
    }

    let left_size = prefix_sizes[split_index];
    let right_size = total_size - left_size;
    if left_size < min_size || right_size < min_size {
      continue;
    }

    let similarity = stable_id_similarity(keys[split_index - 1], keys[split_index]);
    let oversized_side_count =
      usize::from(left_size > max_size) + usize::from(right_size > max_size);
    let max_side_size = left_size.max(right_size);

    let is_better = if (best_similarity - similarity).abs() > SIMILARITY_SIGNIFICANCE_THRESHOLD {
      similarity < best_similarity
    } else if oversized_side_count != best_oversized_side_count {
      oversized_side_count < best_oversized_side_count
    } else {
      max_side_size < best_max_side_size
    };

    if is_better {
      best_split_index = Some(split_index);
      best_similarity = similarity;
      best_oversized_side_count = oversized_side_count;
      best_max_side_size = max_side_size;
    }
  }

  let split_index = best_split_index?;
  let left_size = prefix_sizes[split_index];
  let right_size = total_size - left_size;
  Some((split_index, left_size, right_size))
}

fn derive_entries_aware_chunk_name(
  group_name: &str,
  bits: &BitSet,
  flattened_entries: &[&EntryPoint],
  link_output: &crate::stages::link_stage::LinkStageOutput,
) -> ArcStr {
  const MAX_CHUNK_NAME_LEN: usize = 100;
  const HASH_DISPLAY_LEN: usize = 8;
  const TRUNCATED_LEN: usize = MAX_CHUNK_NAME_LEN - HASH_DISPLAY_LEN - 1; // 1 for the `~` separator

  let entry_names: Vec<String> = bits
    .index_of_one()
    .filter_map(|index| {
      let idx = index as usize;
      if idx < flattened_entries.len() {
        let entry_point = flattened_entries[idx];
        Some(entry_point.name.as_ref().map(ArcStr::to_string).unwrap_or_else(|| {
          let module = &link_output.module_table[entry_point.idx];
          let stable_id = module.stable_id().as_str();
          // The source phase marker and import attributes are not part of the file name.
          let stable_path =
            stable_id.strip_suffix(module.id().raw_id_suffix()).unwrap_or(stable_id);
          Path::new(stable_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| module.stable_id().to_string())
        }))
      } else {
        None
      }
    })
    .collect();

  let full_name = if entry_names.is_empty() {
    group_name.to_string()
  } else {
    // A separator in an entry name must not create a directory for the shared chunk.
    concat_string!(group_name, "~", entry_names.join("~").replace(['/', '\\'], "_"))
  };

  if full_name.len() > MAX_CHUNK_NAME_LEN {
    let hash = xxhash_with_base(full_name.as_bytes(), 36);
    let mut truncate_at = TRUNCATED_LEN;
    while !full_name.is_char_boundary(truncate_at) {
      truncate_at -= 1;
    }
    let truncated = &full_name[..truncate_at];
    ArcStr::from(concat_string!(truncated, "~", &hash[..HASH_DISPLAY_LEN]))
  } else {
    ArcStr::from(full_name)
  }
}

/// A module already in `module_group` is skipped with its dependencies. Whether a module joins
/// is decided only by the module itself, and a group's `recursively` never changes, so when it
/// joined, its dependencies were walked by that same rule and need no second walk. This also
/// ends cycles, because a module joins before its dependencies are walked. It replaces a fresh
/// `visited` set per matched module, which re-walked every shared dependency for each one.
fn add_module_and_dependencies_to_group_recursively(
  module_group: &mut ModuleGroup,
  module_idx: ModuleIdx,
  module_metas: &LinkingMetadataVec,
  module_table: &ModuleTable,
  module_to_assigned: &IndexBitSet<ModuleIdx>,
  recursively: bool,
) {
  if module_group.modules.contains(&module_idx) {
    return;
  }

  if !module_table[module_idx].is_normal() {
    return;
  }

  if module_to_assigned.has_bit(module_idx) {
    return;
  }

  if !module_metas[module_idx].is_included {
    return;
  }

  module_group.add_module(module_idx, module_table);
  if recursively {
    for dep in &module_metas[module_idx].dependencies {
      add_module_and_dependencies_to_group_recursively(
        module_group,
        *dep,
        module_metas,
        module_table,
        module_to_assigned,
        recursively,
      );
    }
  }
}

#[cfg(test)]
mod tests {
  use super::{pick_acyclic_relevance_split, pick_relevance_split_index, stable_id_similarity};

  struct SplitCase<'a> {
    keys: &'a [&'a str],
    sizes: &'a [f64],
    min_size: f64,
    max_size: f64,
    /// Expected (left_group, right_group) after splitting, or None if no valid split.
    expected: Option<(&'a [&'a str], &'a [&'a str])>,
  }

  fn assert_split(case: &SplitCase) {
    let similarities: Vec<i32> =
      case.keys.windows(2).map(|w| stable_id_similarity(w[0], w[1])).collect();
    let result =
      pick_relevance_split_index(case.keys, case.sizes, case.min_size, case.max_size, |_| true);
    match (result, case.expected) {
      (Some((split, _, _)), Some(expected)) => {
        let (left, right) = (&case.keys[..split], &case.keys[split..]);
        assert_eq!((left, right), expected, "similarities: {similarities:?}");
      }
      (None, None) => {}
      (Some((split, _, _)), None) => {
        panic!(
          "expected no split, but got split at {split}: ({:?}, {:?})\nsimilarities: {similarities:?}",
          &case.keys[..split],
          &case.keys[split..],
        );
      }
      (None, Some(expected)) => {
        panic!(
          "expected split ({:?}, {:?}), but got None\nsimilarities: {similarities:?}",
          expected.0, expected.1,
        );
      }
    }
  }

  #[test]
  fn similarity_prefers_low_stable_id_boundary() {
    assert_split(&SplitCase {
      keys: &[
        "src/components/button.js",
        "src/components/modal.js",
        "node_modules/react/index.js",
        "node_modules/react-dom/index.js",
      ],
      sizes: &[10.0, 10.0, 10.0, 10.0],
      min_size: 10.0,
      max_size: 100.0,
      expected: Some((
        &["src/components/button.js", "src/components/modal.js"],
        &["node_modules/react/index.js", "node_modules/react-dom/index.js"],
      )),
    });
  }

  #[test]
  fn threshold_prefers_size_over_insignificant_similarity_difference() {
    // Digit noise: gap=3 (<10), tie → size picks smaller max side.
    assert_split(&SplitCase {
      keys: &["size-15.js", "size-20.js", "size-41.js"],
      sizes: &[15.0, 20.0, 41.0],
      min_size: 0.0,
      max_size: 40.0,
      expected: Some((&["size-15.js", "size-20.js"], &["size-41.js"])),
    });
    // Lowest similarity at index 1, but gap=1 (<10) → size wins.
    assert_split(&SplitCase {
      keys: &["ab0.js", "aa9.js", "aa0.js"],
      sizes: &[10.0, 10.0, 30.0],
      min_size: 0.0,
      max_size: 25.0,
      expected: Some((&["ab0.js", "aa9.js"], &["aa0.js"])),
    });
  }

  #[test]
  fn significant_similarity_gap_still_wins_over_size() {
    // Directory boundary: gap=17 (>10), similarity wins despite worse size.
    assert_split(&SplitCase {
      keys: &["src/a.js", "lib/b.js", "lib/c.js"],
      sizes: &[10.0, 10.0, 30.0],
      min_size: 0.0,
      max_size: 25.0,
      expected: Some((&["src/a.js"], &["lib/b.js", "lib/c.js"])),
    });
  }

  #[test]
  fn min_size_prevents_split() {
    // Clear directory boundary exists, but any split would create a side < min_size.
    assert_split(&SplitCase {
      keys: &["src/a.js", "lib/b.js", "lib/c.js"],
      sizes: &[3.0, 3.0, 3.0],
      min_size: 5.0,
      max_size: 10.0,
      expected: None,
    });
  }

  #[test]
  fn acyclic_relevance_split_cases() {
    let check = |keys: &[&str],
                 sizes: &[f64],
                 edges: &[(usize, usize)],
                 min_size,
                 max_size,
                 expected: Option<(&[usize], &[usize])>| {
      let result = pick_acyclic_relevance_split(keys, sizes, edges, min_size, max_size);
      let Some((mut left, mut right, left_size, right_size)) = result else {
        assert!(expected.is_none(), "expected split {expected:?}, got None");
        return;
      };
      let mut in_left = vec![false; keys.len()];
      for &i in &left {
        in_left[i] = true;
      }
      assert!(
        !(edges.iter().any(|&(s, d)| in_left[s] && !in_left[d])
          && edges.iter().any(|&(s, d)| !in_left[s] && in_left[d])),
        "split introduced circular chunk dependency: edges={edges:?}",
      );
      assert_eq!(
        (left_size, right_size),
        (left.iter().map(|&i| sizes[i]).sum(), right.iter().map(|&i| sizes[i]).sum()),
      );
      left.sort_unstable();
      right.sort_unstable();
      assert_eq!(Some((left.as_slice(), right.as_slice())), expected);
    };

    let abc = ["a.js", "b.js", "c.js"];
    let abcd = ["a.js", "b.js", "c.js", "d.js"];
    let dirs = ["alpha/a.js", "alpha/b.js", "beta/a.js", "beta/b.js"];
    let edges_a_to_b = [(0, 1), (0, 2), (3, 2)];
    let edges_b_to_a = [(1, 0), (2, 3), (2, 0)];
    // Issue #12596 lexical cut, interleaved topological fallback, SCC preserved, single SCC
    // unsplit, directory boundaries (both directions), and min_size reversed topological order.
    check(&abc, &[55.0, 18.0, 57.0], &[(0, 2), (2, 1)], 0.0, 100.0, Some((&[0], &[1, 2])));
    check(&abcd, &[40.0; 4], &[(1, 3), (3, 0), (0, 2)], 0.0, 100.0, Some((&[0, 2], &[1, 3])));
    check(&abc, &[50.0; 3], &[(0, 2), (2, 0)], 0.0, 110.0, Some((&[0, 2], &[1])));
    check(&abc, &[50.0; 3], &[(0, 1), (1, 2), (2, 0)], 0.0, 100.0, None);
    check(&dirs, &[20.0; 4], &edges_a_to_b, 0.0, 50.0, Some((&[0, 1], &[2, 3])));
    check(&dirs, &[20.0; 4], &edges_b_to_a, 0.0, 50.0, Some((&[0, 1], &[2, 3])));
    check(&abc, &[30.0, 100.0, 30.0], &[(1, 0)], 50.0, 110.0, Some((&[1], &[0, 2])));
    check(&abc, &[30.0, 100.0, 30.0], &[(0, 1)], 50.0, 110.0, Some((&[1], &[0, 2])));
  }
}
