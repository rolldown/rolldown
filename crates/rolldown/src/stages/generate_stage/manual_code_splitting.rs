use std::{
  borrow::Cow,
  cmp::{Ordering, Reverse},
  collections::{BTreeSet, BinaryHeap},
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
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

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
        let keys: Vec<u32> = (0..next_key).collect();
        let mut dep_graph =
          SubgroupDependencyGraph::build(&subgroups, next_key as usize, &self.link_output.metas);
        merge_entries_aware_subgroups(
          &mut subgroups,
          &keys,
          merge_threshold,
          |idx| module_size(idx, &self.link_output.module_table),
          &mut dep_graph,
        );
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
          match self.try_split_oversized_group(&group, allow_min_size, allow_max_size) {
            Some(OversizedGroupSplit::Bisect(left, right)) => {
              module_groups.push(left);
              module_groups.push(right);
              continue;
            }
            Some(OversizedGroupSplit::Finalized(chunks)) => {
              for &module_idx in &group.modules {
                for remaining in &mut module_groups {
                  remaining.remove_module(module_idx, &self.link_output.module_table);
                }
              }
              emitted.extend(chunks);
              continue;
            }
            None => {}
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
  ) -> Option<OversizedGroupSplit> {
    let mut modules = group.modules.iter().copied().collect::<Vec<_>>();
    // Split by lexical relevance first (stable module id), then by size constraints.
    modules.sort_unstable_by(|lhs, rhs| {
      let lhs_module = &self.link_output.module_table[*lhs];
      let rhs_module = &self.link_output.module_table[*rhs];
      lhs_module
        .stable_id()
        .cmp(rhs_module.stable_id())
        .then(lhs_module.exec_order().cmp(&rhs_module.exec_order()))
    });

    let (split_index, left_size, right_size) =
      find_relevance_split_index(&modules, &self.link_output.module_table, min_size, max_size)?;

    // Gate cycle-safe topological fallback on `entriesAware` groups so non-`entriesAware` groups
    // keep their exact lexical split behavior with zero extra work. Removing the
    // `group.entries_aware_bits.is_some()` check extends this fallback globally.
    if group.entries_aware_bits.is_some()
      && split_creates_cycle(
        &modules[..split_index],
        &modules[split_index..],
        &self.link_output.metas,
      )
    {
      let pieces = split_oversized_topological_similarity(
        &modules,
        &self.link_output.module_table,
        &self.link_output.metas,
        min_size,
        max_size,
      )?;
      let finalized = pieces
        .into_iter()
        .map(|(chunk_modules, chunk_size)| ModuleGroup {
          name: group.name.clone(),
          match_group_index: group.match_group_index,
          modules: chunk_modules,
          priority: group.priority,
          sizes: chunk_size,
          entries_aware_bits: group.entries_aware_bits.clone(),
        })
        .collect();
      return Some(OversizedGroupSplit::Finalized(finalized));
    }

    Some(OversizedGroupSplit::Bisect(
      ModuleGroup {
        name: group.name.clone(),
        match_group_index: group.match_group_index,
        modules: modules[..split_index].iter().copied().collect(),
        priority: group.priority,
        sizes: left_size,
        entries_aware_bits: group.entries_aware_bits.clone(),
      },
      ModuleGroup {
        name: group.name.clone(),
        match_group_index: group.match_group_index,
        modules: modules[split_index..].iter().copied().collect(),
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

const NO_SOURCE: u32 = u32::MAX;

#[derive(Clone, Copy, Default)]
struct ReachMark {
  token: u32,
  first: u32,
  second: u32,
}

fn next_token(marks: &mut [u32], token: &mut u32) -> u32 {
  *token = token.wrapping_add(1);
  if *token == 0 {
    marks.fill(0);
    *token = 1;
  }
  *token
}

fn next_reach_token(marks: &mut [ReachMark], token: &mut u32) -> u32 {
  *token = token.wrapping_add(1);
  if *token == 0 {
    marks.fill(ReachMark::default());
    *token = 1;
  }
  *token
}

fn try_add_source(marks: &mut [ReachMark], token: u32, node: u32, source: u32) -> bool {
  let mark = &mut marks[node as usize];
  if mark.token != token {
    mark.token = token;
    mark.first = source;
    mark.second = NO_SOURCE;
    return true;
  }
  if mark.first == source || mark.second != NO_SOURCE {
    return false;
  }
  mark.second = source;
  true
}

/// Compact local graph of outside modules reachable from a single `entriesAware` group.
/// Keeps outside-path discovery proportional to the reachable outside subgraph instead of
/// allocating per-module buffers across the entire module table.
#[derive(Default)]
struct OutsideSubgraph {
  id_by_module: FxHashMap<ModuleIdx, u32>,
  modules: Vec<ModuleIdx>,
  fwd: Vec<Vec<u32>>,
  rev: Vec<Vec<u32>>,
  exits: Vec<Vec<u32>>,
  stack: Vec<u32>,
}

impl OutsideSubgraph {
  fn intern(&mut self, module_idx: ModuleIdx) -> u32 {
    match self.id_by_module.entry(module_idx) {
      std::collections::hash_map::Entry::Occupied(occupied) => *occupied.get(),
      std::collections::hash_map::Entry::Vacant(vacant) => {
        let id = u32::try_from(self.modules.len()).expect("outside module count overflow");
        self.modules.push(module_idx);
        self.fwd.push(Vec::new());
        self.rev.push(Vec::new());
        self.exits.push(Vec::new());
        self.stack.push(id);
        *vacant.insert(id)
      }
    }
  }
}

/// Directed dependency graph over `entriesAware` subgroups used to reject merges
/// that would introduce a chunk import cycle.
///
/// Each entry `outgoing[u][&v]` stores whether a `load_dependencies` path from `u` to `v`
/// passes through at least one module outside this `entriesAware` group. Contracting `u`
/// and `v` introduces a cycle iff either direction has a simple path through another
/// subgroup or through an outside module.
struct SubgroupDependencyGraph {
  outgoing: Vec<FxHashMap<u32, bool>>,
  incoming: Vec<FxHashSet<u32>>,
  fwd_reach: Vec<ReachMark>,
  fwd_token: u32,
  rev_reach: Vec<ReachMark>,
  rev_token: u32,
  stack: Vec<(u32, u32)>,
}

impl SubgroupDependencyGraph {
  fn new(subgroup_count: usize) -> Self {
    assert!(subgroup_count < NO_SOURCE as usize, "entries-aware subgroup count overflow");
    Self {
      outgoing: vec![FxHashMap::default(); subgroup_count],
      incoming: vec![FxHashSet::default(); subgroup_count],
      fwd_reach: vec![ReachMark::default(); subgroup_count],
      fwd_token: 0,
      rev_reach: vec![ReachMark::default(); subgroup_count],
      rev_token: 0,
      stack: Vec::new(),
    }
  }

  fn build(
    subgroups: &FxHashMap<u32, EntriesAwareSubgroup>,
    subgroup_count: usize,
    metas: &LinkingMetadataVec,
  ) -> Self {
    let mut graph = Self::new(subgroup_count);
    let total_modules: usize = subgroups.values().map(|group| group.modules.len()).sum();
    let mut owner_by_module = FxHashMap::with_capacity_and_hasher(total_modules, FxBuildHasher);
    for (&key, group) in subgroups {
      for &module_idx in &group.modules {
        owner_by_module.insert(module_idx, key);
      }
    }

    let mut subgroup_outside_seeds: Vec<(u32, ModuleIdx)> = Vec::new();
    for key in 0..u32::try_from(subgroup_count).expect("entries-aware subgroup count overflow") {
      let Some(group) = subgroups.get(&key) else {
        continue;
      };
      for &module_idx in &group.modules {
        for &dep in &metas[module_idx].load_dependencies {
          if let Some(&other) = owner_by_module.get(&dep) {
            graph.add_edge(key, other, false);
          } else if !metas[dep].load_dependencies.is_empty() {
            subgroup_outside_seeds.push((key, dep));
          }
        }
      }
    }

    if subgroup_outside_seeds.is_empty() {
      return graph;
    }

    // One forward pass over reachable outside modules assigns compact local IDs, finds all
    // outside nodes that can exit back into any subgroup (`border`), and builds reverse edges
    // for pruning.
    let mut outside = OutsideSubgraph::default();
    let mut seed_pairs: Vec<(u32, u32)> = Vec::with_capacity(subgroup_outside_seeds.len());
    for (key, seed) in subgroup_outside_seeds {
      let id = outside.intern(seed);
      seed_pairs.push((key, id));
    }

    let mut border: Vec<u32> = Vec::new();
    while let Some(u) = outside.stack.pop() {
      let outside_mod = outside.modules[u as usize];
      for &dep in &metas[outside_mod].load_dependencies {
        if let Some(&other) = owner_by_module.get(&dep) {
          outside.exits[u as usize].push(other);
        } else if !metas[dep].load_dependencies.is_empty() {
          let v = outside.intern(dep);
          outside.fwd[u as usize].push(v);
          outside.rev[v as usize].push(u);
        }
      }
      if !outside.exits[u as usize].is_empty() {
        border.push(u);
      }
    }

    if border.is_empty() {
      return graph;
    }

    let outside_count = outside.modules.len();
    let mut can_reach_subgroup = vec![false; outside_count];
    for u in border {
      if !can_reach_subgroup[u as usize] {
        can_reach_subgroup[u as usize] = true;
        outside.stack.push(u);
      }
    }

    while let Some(curr) = outside.stack.pop() {
      for &pred in &outside.rev[curr as usize] {
        if !can_reach_subgroup[pred as usize] {
          can_reach_subgroup[pred as usize] = true;
          outside.stack.push(pred);
        }
      }
    }

    let mut outside_visited = vec![0u32; outside_count];
    let mut outside_token: u32 = 0;

    for (key, seeds) in &seed_pairs.into_iter().chunk_by(|(key, _)| *key) {
      outside.stack.clear();
      let mut token: Option<u32> = None;

      for (_, seed_id) in seeds {
        if !can_reach_subgroup[seed_id as usize] {
          continue;
        }
        let tok =
          *token.get_or_insert_with(|| next_token(&mut outside_visited, &mut outside_token));
        if outside_visited[seed_id as usize] != tok {
          outside_visited[seed_id as usize] = tok;
          outside.stack.push(seed_id);
        }
      }

      let Some(tok) = token else {
        continue;
      };

      while let Some(u) = outside.stack.pop() {
        for &other in &outside.exits[u as usize] {
          graph.add_edge(key, other, true);
        }
        for &next in &outside.fwd[u as usize] {
          if can_reach_subgroup[next as usize] && outside_visited[next as usize] != tok {
            outside_visited[next as usize] = tok;
            outside.stack.push(next);
          }
        }
      }
    }

    graph
  }

  fn add_edge(&mut self, from: u32, to: u32, via_outside: bool) {
    if from == to {
      return;
    }
    let entry = self.outgoing[from as usize].entry(to).or_insert(false);
    *entry |= via_outside;
    self.incoming[to as usize].insert(from);
  }

  fn has_edge(&self, from: u32, to: u32) -> bool {
    self.outgoing[from as usize].contains_key(&to)
  }

  /// Precomputes forward and reverse 2-source reachability from `candidate` in O(K + E) so
  /// every target check against `candidate` resolves in strict O(1) with no fallback DFS.
  ///
  /// For any `target != candidate`, an indirect path `candidate -> w -> ... -> target`
  /// (with `w != target`, avoiding `candidate`) exists iff `target` is reachable in
  /// `G \ {candidate}` from some out-neighbor `w != target` of `candidate`. Recording up to
  /// two distinct source neighbors per node preserves that predicate exactly while visiting
  /// each node and edge at most twice. The reverse pass on `G^rev \ {candidate}` is symmetric.
  fn prepare_candidate(&mut self, candidate: u32) {
    let fwd_token = next_reach_token(&mut self.fwd_reach, &mut self.fwd_token);
    self.stack.clear();
    for &neighbor in self.outgoing[candidate as usize].keys() {
      if try_add_source(&mut self.fwd_reach, fwd_token, neighbor, neighbor) {
        self.stack.push((neighbor, neighbor));
      }
    }
    while let Some((curr, source)) = self.stack.pop() {
      for &next in self.outgoing[curr as usize].keys() {
        if next != candidate && try_add_source(&mut self.fwd_reach, fwd_token, next, source) {
          self.stack.push((next, source));
        }
      }
    }

    let rev_token = next_reach_token(&mut self.rev_reach, &mut self.rev_token);
    self.stack.clear();
    for &neighbor in &self.incoming[candidate as usize] {
      if try_add_source(&mut self.rev_reach, rev_token, neighbor, neighbor) {
        self.stack.push((neighbor, neighbor));
      }
    }
    while let Some((curr, source)) = self.stack.pop() {
      for &prev in &self.incoming[curr as usize] {
        if prev != candidate && try_add_source(&mut self.rev_reach, rev_token, prev, source) {
          self.stack.push((prev, source));
        }
      }
    }
  }

  fn would_create_cycle_for_prepared(&self, candidate: u32, target: u32) -> bool {
    debug_assert_ne!(candidate, target);
    let fwd = self.fwd_reach[target as usize];
    if fwd.token == self.fwd_token
      && (fwd.first != target
        || fwd.second != NO_SOURCE
        || self.outgoing[candidate as usize].get(&target).copied().unwrap_or(false))
    {
      return true;
    }

    let rev = self.rev_reach[target as usize];
    rev.token == self.rev_token
      && (rev.first != target
        || rev.second != NO_SOURCE
        || self.outgoing[target as usize].get(&candidate).copied().unwrap_or(false))
  }

  #[cfg(test)]
  fn would_create_cycle(&self, a: u32, b: u32) -> bool {
    self.has_indirect_path_reference(a, b) || self.has_indirect_path_reference(b, a)
  }

  #[cfg(test)]
  fn has_indirect_path_reference(&self, src: u32, dst: u32) -> bool {
    let src_edges = &self.outgoing[src as usize];
    if src_edges.is_empty() {
      return false;
    }
    if src_edges.get(&dst).copied().unwrap_or(false) {
      return true;
    }

    let mut visited = vec![false; self.outgoing.len()];
    // Mark `src` visited so paths cannot loop back through `src` to reach `dst`.
    visited[src as usize] = true;
    let mut stack = Vec::new();

    for &neighbor in src_edges.keys() {
      if neighbor == dst {
        continue;
      }
      if !visited[neighbor as usize] {
        visited[neighbor as usize] = true;
        stack.push(neighbor);
      }
    }

    while let Some(curr) = stack.pop() {
      for &next in self.outgoing[curr as usize].keys() {
        if next == dst {
          return true;
        }
        if !visited[next as usize] {
          visited[next as usize] = true;
          stack.push(next);
        }
      }
    }

    false
  }

  fn contract(&mut self, from: u32, to: u32) {
    if from == to {
      return;
    }

    let from_out = std::mem::take(&mut self.outgoing[from as usize]);
    for (dst, via_outside) in from_out {
      self.incoming[dst as usize].remove(&from);
      if dst != to {
        self.add_edge(to, dst, via_outside);
      }
    }

    let from_in = std::mem::take(&mut self.incoming[from as usize]);
    for src in from_in {
      let via_outside = self.outgoing[src as usize].remove(&from).unwrap_or(false);
      if src != to {
        self.add_edge(src, to, via_outside);
      }
    }
  }
}

fn merge_entries_aware_subgroups(
  subgroups: &mut FxHashMap<u32, EntriesAwareSubgroup>,
  group_keys: &[u32],
  threshold: f64,
  get_module_size: impl Fn(ModuleIdx) -> f64,
  dep_graph: &mut SubgroupDependencyGraph,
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

  let mut deferred_keys: Vec<u32> = Vec::new();
  loop {
    let mut collapsed_two_cycle = false;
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
      dep_graph.prepare_candidate(candidate_key);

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
        if best_target.is_none_or(|best| score < best)
          && !dep_graph.would_create_cycle_for_prepared(candidate_key, target_key)
        {
          best_target = Some(score);
        }
      }

      let Some((_extra_count, _target_size, target_key)) = best_target else {
        deferred_keys.push(candidate_key);
        continue;
      };

      collapsed_two_cycle |= dep_graph.has_edge(candidate_key, target_key)
        && dep_graph.has_edge(target_key, candidate_key);
      merge_subgroups(subgroups, candidate_key, target_key, &get_module_size);
      dep_graph.contract(candidate_key, target_key);
      bump_version(&mut version_by_key, candidate_key);
      bump_version(&mut version_by_key, target_key);

      let Some(target_group) = subgroups.get(&target_key) else {
        continue;
      };
      if is_below_merge_threshold(target_group.sizes, threshold) && !target_group.modules.is_empty()
      {
        unqualified_heap.push(Reverse((
          OrderedSize(target_group.sizes),
          target_key,
          current_version(&version_by_key, target_key),
        )));
      }
    }

    // A deferred candidate blocked by all active subgroups can only become mergeable
    // if another merge collapsed a preexisting 2-cycle whose two nodes were blocking it.
    if !collapsed_two_cycle || deferred_keys.is_empty() {
      break;
    }
    for key in deferred_keys.drain(..) {
      if let Some(group) = subgroups.get(&key)
        && is_below_merge_threshold(group.sizes, threshold)
        && !group.modules.is_empty()
      {
        unqualified_heap.push(Reverse((
          OrderedSize(group.sizes),
          key,
          current_version(&version_by_key, key),
        )));
      }
    }
  }
}

fn merge_subgroups(
  subgroups: &mut FxHashMap<u32, EntriesAwareSubgroup>,
  from_key: u32,
  to_key: u32,
  get_module_size: &impl Fn(ModuleIdx) -> f64,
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
  to_group.sizes = to_group.modules.iter().map(|idx| get_module_size(*idx)).sum();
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

/// Result of splitting an oversized `ModuleGroup` under `maxSize`.
enum OversizedGroupSplit {
  /// Standard binary split whose halves re-enter `select_emitted_groups` for further splitting.
  Bisect(ModuleGroup, ModuleGroup),
  /// Finalized chunks iteratively bisected along a fixed SCC topological order so splitting does
  /// not introduce new chunk cycles (preexisting source/cross-group SCCs remain atomic). Emitted
  /// directly so child slices never fall back to unconstrained lexical sorting.
  Finalized(Vec<ModuleGroup>),
}

/// Atomic group SCC in the condensed topological order used when `maxSize` splitting avoids
/// introducing new chunk cycles.
struct OrderedGroupScc<'a> {
  modules: Vec<ModuleIdx>,
  first_key: &'a str,
  last_key: &'a str,
  size: f64,
}

/// Returns `true` if any `load_dependencies` path starting from `starts` reaches `target_set`,
/// traversing through all modules outside `target_set` (including sibling slices and group-external
/// modules).
fn can_reach_target_set(
  starts: &[ModuleIdx],
  target_set: &FxHashSet<ModuleIdx>,
  metas: &LinkingMetadataVec,
) -> bool {
  let mut visited: FxHashSet<ModuleIdx> = FxHashSet::default();
  let mut stack: Vec<ModuleIdx> = Vec::with_capacity(starts.len());
  for &m in starts {
    if visited.insert(m) {
      stack.push(m);
    }
  }
  while let Some(curr) = stack.pop() {
    for &dep in &metas[curr].load_dependencies {
      if target_set.contains(&dep) {
        return true;
      }
      if !metas[dep].load_dependencies.is_empty() && visited.insert(dep) {
        stack.push(dep);
      }
    }
  }
  false
}

/// Returns `true` if splitting a group into `(left, right)` creates a bidirectional dependency
/// cycle between the two halves (directly or through outside/sibling modules).
fn split_creates_cycle(
  left: &[ModuleIdx],
  right: &[ModuleIdx],
  metas: &LinkingMetadataVec,
) -> bool {
  let right_set: FxHashSet<ModuleIdx> = right.iter().copied().collect();
  if !can_reach_target_set(left, &right_set, metas) {
    return false;
  }
  let left_set: FxHashSet<ModuleIdx> = left.iter().copied().collect();
  can_reach_target_set(right, &left_set, metas)
}

/// Iterative Tarjan SCC on `adj`. Deterministic for deterministic `adj` ordering and avoids
/// recursion-depth stack overflows on deep dependency chains.
fn compute_tarjan_sccs(adj: &[Vec<usize>]) -> (Vec<usize>, usize) {
  let n = adj.len();
  let mut index_of = vec![u32::MAX; n];
  let mut lowlink = vec![0u32; n];
  let mut on_stack = vec![false; n];
  let mut tarjan_stack: Vec<usize> = Vec::with_capacity(n);
  let mut call_stack: Vec<(usize, usize)> = Vec::new();
  let mut scc_of = vec![usize::MAX; n];
  let mut next_index = 0u32;
  let mut scc_count = 0usize;

  for start in 0..n {
    if index_of[start] != u32::MAX {
      continue;
    }
    index_of[start] = next_index;
    lowlink[start] = next_index;
    next_index += 1;
    tarjan_stack.push(start);
    on_stack[start] = true;
    call_stack.push((start, 0));

    while let Some((v, edge_pos)) = call_stack.last_mut() {
      let v = *v;
      if *edge_pos < adj[v].len() {
        let w = adj[v][*edge_pos];
        *edge_pos += 1;
        if index_of[w] == u32::MAX {
          index_of[w] = next_index;
          lowlink[w] = next_index;
          next_index += 1;
          tarjan_stack.push(w);
          on_stack[w] = true;
          call_stack.push((w, 0));
        } else if on_stack[w] {
          lowlink[v] = lowlink[v].min(index_of[w]);
        }
      } else {
        call_stack.pop();
        if let Some(&(parent, _)) = call_stack.last() {
          lowlink[parent] = lowlink[parent].min(lowlink[v]);
        }
        if lowlink[v] == index_of[v] {
          let scc_id = scc_count;
          scc_count += 1;
          while let Some(w) = tarjan_stack.pop() {
            on_stack[w] = false;
            scc_of[w] = scc_id;
            if w == v {
              break;
            }
          }
        }
      }
    }
  }
  (scc_of, scc_count)
}

/// Iteratively bisects a topologically ordered SCC slice strictly along SCC boundaries using an
/// explicit work stack (preventing call-stack overflow on degenerate `maxSize = 1` chains) until
/// every chunk fits within `max_size` or no further `min_size`-compliant SCC boundary exists.
/// Preserves left-to-right topological emission order.
fn split_ordered_sccs_iteratively(
  sccs: &[OrderedGroupScc<'_>],
  min_size: f64,
  max_size: f64,
  out: &mut Vec<(FxHashSet<ModuleIdx>, f64)>,
) {
  let mut work_stack: Vec<(usize, usize)> = vec![(0, sccs.len())];
  while let Some((start, end)) = work_stack.pop() {
    let slice = &sccs[start..end];
    let total_size: f64 = slice.iter().map(|scc| scc.size).sum();
    if total_size > max_size && slice.len() >= 2 {
      let first_keys: Vec<&str> = slice.iter().map(|scc| scc.first_key).collect();
      let last_keys: Vec<&str> = slice.iter().map(|scc| scc.last_key).collect();
      let sizes: Vec<f64> = slice.iter().map(|scc| scc.size).collect();
      if let Some((split_index, _left_size, _right_size)) =
        pick_relevance_split_index_by_bounds(&first_keys, &last_keys, &sizes, min_size, max_size)
      {
        debug_assert!(split_index > 0 && split_index < slice.len());
        let mid = start + split_index;
        // Push right half first so left half pops first (exact left-to-right emission order).
        work_stack.push((mid, end));
        work_stack.push((start, mid));
        continue;
      }
    }

    let mut modules = FxHashSet::default();
    for scc in slice {
      modules.extend(scc.modules.iter().copied());
    }
    out.push((modules, total_size));
  }
}

/// Builds the linear bridge dependency graph `G* = (V ∪ O_bridge)` for `sorted_modules` (`0..n`),
/// keeping only outside/sibling modules reachable from `V` that can route paths back into `V`.
/// All traversals follow `sorted_modules` and `FxIndexSet` insertion order (100% deterministic).
fn build_group_bridge_dep_graph(
  sorted_modules: &[ModuleIdx],
  metas: &LinkingMetadataVec,
) -> Vec<Vec<usize>> {
  let n = sorted_modules.len();
  let mut local_id_by_mod: FxHashMap<ModuleIdx, usize> =
    FxHashMap::with_capacity_and_hasher(n, FxBuildHasher);
  for (i, &m) in sorted_modules.iter().enumerate() {
    local_id_by_mod.insert(m, i);
  }

  let mut outside = OutsideSubgraph::default();
  let mut group_to_outside_seeds: Vec<(usize, u32)> = Vec::new();
  for (u, &m) in sorted_modules.iter().enumerate() {
    for &dep in &metas[m].load_dependencies {
      if !local_id_by_mod.contains_key(&dep) && !metas[dep].load_dependencies.is_empty() {
        let oid = outside.intern(dep);
        group_to_outside_seeds.push((u, oid));
      }
    }
  }

  let mut border: Vec<u32> = Vec::new();
  while let Some(o) = outside.stack.pop() {
    let o_mod = outside.modules[o as usize];
    for &dep in &metas[o_mod].load_dependencies {
      if let Some(&target_local) = local_id_by_mod.get(&dep) {
        outside.exits[o as usize].push(u32::try_from(target_local).expect("group size overflow"));
      } else if !metas[dep].load_dependencies.is_empty() {
        let next_o = outside.intern(dep);
        outside.fwd[o as usize].push(next_o);
        outside.rev[next_o as usize].push(o);
      }
    }
    if !outside.exits[o as usize].is_empty() {
      border.push(o);
    }
  }

  let outside_count = outside.modules.len();
  let mut can_reach_group = vec![false; outside_count];
  for o in border {
    if !can_reach_group[o as usize] {
      can_reach_group[o as usize] = true;
      outside.stack.push(o);
    }
  }
  while let Some(curr) = outside.stack.pop() {
    for &pred in &outside.rev[curr as usize] {
      if !can_reach_group[pred as usize] {
        can_reach_group[pred as usize] = true;
        outside.stack.push(pred);
      }
    }
  }

  let mut bridge_node_id = vec![usize::MAX; outside_count];
  let mut total_nodes = n;
  for o in 0..outside_count {
    if can_reach_group[o] {
      bridge_node_id[o] = total_nodes;
      total_nodes += 1;
    }
  }

  let mut dep_adj: Vec<Vec<usize>> = vec![Vec::new(); total_nodes];
  for (u, &m) in sorted_modules.iter().enumerate() {
    for &dep in &metas[m].load_dependencies {
      if let Some(&v) = local_id_by_mod.get(&dep)
        && v != u
      {
        dep_adj[u].push(v);
      }
    }
  }
  for (u, oid) in group_to_outside_seeds {
    let b = bridge_node_id[oid as usize];
    if b != usize::MAX {
      dep_adj[u].push(b);
    }
  }
  for o in 0..outside_count {
    let b = bridge_node_id[o];
    if b == usize::MAX {
      continue;
    }
    for &exit_local in &outside.exits[o] {
      dep_adj[b].push(exit_local as usize);
    }
    for &next_o in &outside.fwd[o] {
      let next_b = bridge_node_id[next_o as usize];
      if next_b != usize::MAX && next_b != b {
        dep_adj[b].push(next_b);
      }
    }
  }
  dep_adj
}

/// Builds the linear bridge graph `G* = V ∪ O_bridge` (including outside and sibling modules that
/// can route paths back into `V`), contracts it into SCCs, orders the group SCCs bottom-up with
/// `O(S log S)` `BTreeSet` immediate-neighbor similarity tie-breaking, and iteratively bisects the
/// resulting topological sequence strictly at SCC boundaries.
///
/// Splitting along this SCC topological order does not introduce new chunk cycles: any preexisting
/// source or cross-group SCC (including cycles involving `O_bridge`) stays atomic and is not split
/// apart, while any preexisting cycle between such an SCC and outside modules inherently remains.
///
/// Returns `None` if the group collapses into a single SCC or no SCC boundary satisfies `min_size`
/// (caller emits the group unsplit to avoid introducing new chunk cycles while honoring `min_size`).
fn split_oversized_topological_similarity_with<'a>(
  sorted_modules: &[ModuleIdx],
  metas: &LinkingMetadataVec,
  get_key: impl Fn(ModuleIdx) -> &'a str,
  get_exec_order: impl Fn(ModuleIdx) -> u32,
  get_size: impl Fn(ModuleIdx) -> f64,
  min_size: f64,
  max_size: f64,
) -> Option<Vec<(FxHashSet<ModuleIdx>, f64)>> {
  if sorted_modules.len() < 2 {
    return None;
  }

  let dep_adj = build_group_bridge_dep_graph(sorted_modules, metas);

  // Contract `G*` into SCCs. Scanning `0..n` keeps each SCC's group modules sorted by
  // `(stable_id, exec_order)`. Any `V` members sharing a preexisting source/cross-group SCC with
  // `O_bridge` nodes stay grouped as one atomic block so splitting never tears that SCC apart.
  let (scc_of, scc_count) = compute_tarjan_sccs(&dep_adj);

  let mut scc_modules: Vec<Vec<ModuleIdx>> = vec![Vec::new(); scc_count];
  let mut scc_sizes: Vec<f64> = vec![0.0; scc_count];
  let mut scc_min_exec: Vec<u32> = vec![u32::MAX; scc_count];
  for (u, &m) in sorted_modules.iter().enumerate() {
    let c = scc_of[u];
    scc_modules[c].push(m);
    scc_sizes[c] += get_size(m);
    scc_min_exec[c] = scc_min_exec[c].min(get_exec_order(m));
  }

  let group_scc_count = scc_modules.iter().filter(|mods| !mods.is_empty()).count();
  if group_scc_count < 2 {
    return None;
  }

  // Build bottom-up condensed SCC DAG (`importee -> importer`, so dependencies appear before their
  // importers, matching `exec_order`).
  let mut raw_edges_by_src: Vec<Vec<usize>> = vec![Vec::new(); scc_count];
  for (u, neighbors) in dep_adj.iter().enumerate() {
    let cu = scc_of[u];
    for &v in neighbors {
      let cv = scc_of[v];
      if cu != cv {
        raw_edges_by_src[cv].push(cu);
      }
    }
  }
  let mut scc_adj: Vec<Vec<usize>> = vec![Vec::new(); scc_count];
  let mut in_degree: Vec<usize> = vec![0; scc_count];
  let mut seen_mark = vec![usize::MAX; scc_count];
  for (src, targets) in raw_edges_by_src.into_iter().enumerate() {
    for dst in targets {
      if seen_mark[dst] != src {
        seen_mark[dst] = src;
        scc_adj[src].push(dst);
        in_degree[dst] += 1;
      }
    }
  }

  // Similarity-preserving Kahn topological sort via `BTreeSet` immediate neighbors. Pure
  // outside-bridge SCCs are drained immediately so only group SCCs compete for ordering.
  let mut outside_ready: Vec<usize> = Vec::new();
  let mut group_ready: BTreeSet<(&'a str, u32, usize)> = BTreeSet::new();
  for c in 0..scc_count {
    if in_degree[c] == 0 {
      if scc_modules[c].is_empty() {
        outside_ready.push(c);
      } else {
        let first_key = get_key(scc_modules[c][0]);
        group_ready.insert((first_key, scc_min_exec[c], c));
      }
    }
  }

  let mut ordered_scc_ids: Vec<usize> = Vec::with_capacity(group_scc_count);
  let mut last_emitted_key: Option<&'a str> = None;

  loop {
    while let Some(oc) = outside_ready.pop() {
      for &next in &scc_adj[oc] {
        in_degree[next] -= 1;
        if in_degree[next] == 0 {
          if scc_modules[next].is_empty() {
            outside_ready.push(next);
          } else {
            let first_key = get_key(scc_modules[next][0]);
            group_ready.insert((first_key, scc_min_exec[next], next));
          }
        }
      }
    }

    if group_ready.is_empty() {
      break;
    }

    let chosen = if let Some(prev_key) = last_emitted_key {
      let pred = group_ready.range(..(prev_key, 0, 0)).next_back().copied();
      let succ = group_ready.range((prev_key, 0, 0)..).next().copied();
      match (pred, succ) {
        (Some(p), Some(s)) => {
          let sim_p = stable_id_similarity(prev_key, p.0);
          let sim_s = stable_id_similarity(prev_key, s.0);
          if sim_s > sim_p { s } else { p }
        }
        (Some(p), None) => p,
        (None, Some(s)) => s,
        (None, None) => unreachable!(),
      }
    } else {
      group_ready.first().copied().expect("group_ready is non-empty")
    };

    group_ready.remove(&chosen);
    let c = chosen.2;
    ordered_scc_ids.push(c);
    last_emitted_key = Some(get_key(*scc_modules[c].last().expect("group SCC non-empty")));

    for &next in &scc_adj[c] {
      in_degree[next] -= 1;
      if in_degree[next] == 0 {
        if scc_modules[next].is_empty() {
          outside_ready.push(next);
        } else {
          let first_key = get_key(scc_modules[next][0]);
          group_ready.insert((first_key, scc_min_exec[next], next));
        }
      }
    }
  }

  debug_assert_eq!(ordered_scc_ids.len(), group_scc_count);

  // Iteratively bisect along the fixed topological SCC sequence so cuts only land between
  // distinct SCCs (never introducing new chunk cycles while leaving preexisting SCCs intact).
  let ordered_sccs: Vec<OrderedGroupScc<'a>> = ordered_scc_ids
    .into_iter()
    .map(|c| {
      let mods = std::mem::take(&mut scc_modules[c]);
      let first_key = get_key(mods[0]);
      let last_key = get_key(*mods.last().expect("group SCC non-empty"));
      OrderedGroupScc { modules: mods, first_key, last_key, size: scc_sizes[c] }
    })
    .collect();

  let mut pieces: Vec<(FxHashSet<ModuleIdx>, f64)> = Vec::new();
  split_ordered_sccs_iteratively(&ordered_sccs, min_size, max_size, &mut pieces);
  if pieces.len() < 2 { None } else { Some(pieces) }
}

fn split_oversized_topological_similarity(
  sorted_modules: &[ModuleIdx],
  module_table: &ModuleTable,
  metas: &LinkingMetadataVec,
  min_size: f64,
  max_size: f64,
) -> Option<Vec<(FxHashSet<ModuleIdx>, f64)>> {
  split_oversized_topological_similarity_with(
    sorted_modules,
    metas,
    |idx| module_table[idx].stable_id().as_str(),
    |idx| module_table[idx].exec_order(),
    |idx| module_size(idx, module_table),
    min_size,
    max_size,
  )
}

fn find_relevance_split_index(
  modules: &[ModuleIdx],
  module_table: &ModuleTable,
  min_size: f64,
  max_size: f64,
) -> Option<(usize, f64, f64)> {
  if modules.len() < 2 {
    return None;
  }

  let keys = modules
    .iter()
    .map(|module_idx| module_table[*module_idx].stable_id().as_str())
    .collect::<Vec<_>>();
  let sizes =
    modules.iter().map(|module_idx| module_size(*module_idx, module_table)).collect::<Vec<_>>();
  pick_relevance_split_index(&keys, &sizes, min_size, max_size)
}

fn pick_relevance_split_index(
  keys: &[&str],
  sizes: &[f64],
  min_size: f64,
  max_size: f64,
) -> Option<(usize, f64, f64)> {
  pick_relevance_split_index_by_bounds(keys, keys, sizes, min_size, max_size)
}

fn pick_relevance_split_index_by_bounds(
  first_keys: &[&str],
  last_keys: &[&str],
  sizes: &[f64],
  min_size: f64,
  max_size: f64,
) -> Option<(usize, f64, f64)> {
  debug_assert_eq!(first_keys.len(), sizes.len());
  debug_assert_eq!(last_keys.len(), sizes.len());
  if first_keys.len() < 2 || sizes.len() < 2 {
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
    let left_size = prefix_sizes[split_index];
    let right_size = total_size - left_size;
    if left_size < min_size || right_size < min_size {
      continue;
    }

    let similarity = stable_id_similarity(last_keys[split_index - 1], first_keys[split_index]);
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
    concat_string!(group_name, "~", entry_names.join("~"))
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
  use oxc_index::IndexVec;
  use rolldown_common::ModuleIdx;
  use rolldown_utils::BitSet;
  use rustc_hash::{FxHashMap, FxHashSet};

  use crate::types::linking_metadata::LinkingMetadata;

  use super::{
    EntriesAwareSubgroup, SubgroupDependencyGraph, merge_entries_aware_subgroups,
    pick_relevance_split_index, stable_id_similarity,
  };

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
    let result = pick_relevance_split_index(case.keys, case.sizes, case.min_size, case.max_size);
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
  fn subgroup_dep_graph_rejects_merge_across_intermediate_subgroup() {
    // a(0) -> b(1) -> c(2)
    let mut graph = SubgroupDependencyGraph::new(3);
    graph.add_edge(0, 1, false);
    graph.add_edge(1, 2, false);

    assert!(!graph.would_create_cycle(0, 1));
    assert!(!graph.would_create_cycle(1, 2));
    assert!(graph.would_create_cycle(0, 2));
    assert!(graph.would_create_cycle(2, 0));

    // Even with a direct shortcut 0 -> 2, merging 0 and 2 still cycles through 1.
    graph.add_edge(0, 2, false);
    assert!(graph.would_create_cycle(0, 2));
    assert!(!graph.would_create_cycle(0, 1));
    assert!(!graph.would_create_cycle(1, 2));
  }

  #[test]
  fn subgroup_dep_graph_rejects_merge_across_outside_module() {
    let mut graph = SubgroupDependencyGraph::new(3);
    graph.add_edge(0, 1, true);
    graph.add_edge(1, 2, false);

    assert!(graph.would_create_cycle(0, 1));
    assert!(graph.would_create_cycle(0, 2));
    assert!(!graph.would_create_cycle(1, 2));

    // Contracting 1 -> 2 must preserve the via_outside flag on 0 -> 2.
    graph.contract(1, 2);
    assert!(graph.would_create_cycle(0, 2));
  }

  #[test]
  fn subgroup_dep_graph_tracks_paths_induced_by_contraction() {
    // Two disjoint chains: 0 -> 1 and 2 -> 3.
    let mut graph = SubgroupDependencyGraph::new(4);
    graph.add_edge(0, 1, false);
    graph.add_edge(2, 3, false);

    assert!(!graph.would_create_cycle(0, 3));
    assert!(!graph.would_create_cycle(1, 2));

    // Contracting 1 into 2 produces 0 -> 2 -> 3, so 0 and 3 can no longer merge.
    graph.contract(1, 2);
    assert!(graph.would_create_cycle(0, 3));
    assert!(!graph.would_create_cycle(0, 2));
    assert!(!graph.would_create_cycle(2, 3));
  }

  #[test]
  fn subgroup_dep_graph_does_not_revisit_source_in_preexisting_cycle() {
    // 0 <-> 1, 0 -> 2 (1 does not reach 2 directly).
    let mut graph = SubgroupDependencyGraph::new(3);
    graph.add_edge(0, 1, false);
    graph.add_edge(1, 0, false);
    graph.add_edge(0, 2, false);

    // 0 -> 1 -> 0 -> 2 is not a simple path; merging 0 and 2 does not pull 2 into 1's cycle.
    assert!(!graph.would_create_cycle(0, 2));
    // Merging 1 and 2 would create 12 -> 0 -> 12 across 0.
    assert!(graph.would_create_cycle(1, 2));
    // Collapsing an existing 2-cycle is allowed.
    assert!(!graph.would_create_cycle(0, 1));
  }

  #[test]
  fn subgroup_dep_graph_prepared_check_matches_direct_check() {
    // Mix direct edges, shortcuts, via_outside edges, and a 2-cycle.
    let mut graph = SubgroupDependencyGraph::new(6);
    graph.add_edge(0, 1, false);
    graph.add_edge(1, 2, false);
    graph.add_edge(0, 2, false);
    graph.add_edge(2, 3, true);
    graph.add_edge(3, 4, false);
    graph.add_edge(4, 3, false);
    graph.add_edge(3, 5, false);

    for candidate in 0..6u32 {
      graph.prepare_candidate(candidate);
      for target in 0..6u32 {
        if candidate == target {
          continue;
        }
        assert_eq!(
          graph.would_create_cycle_for_prepared(candidate, target),
          graph.would_create_cycle(candidate, target),
          "mismatch for ({candidate}, {target})",
        );
      }
    }
  }

  #[test]
  fn subgroup_dep_graph_build_multi_hop_outside_and_dead_branch_pruning() {
    // Modules:
    //   0 -> subgroup 0
    //   1 -> subgroup 1
    //   2 -> subgroup 2
    //   3, 4 -> outside chain: 0 -> 3 -> 4 -> 1
    //   5, 6 -> dead outside branch: 0 -> 5 -> 6 (never reaches any subgroup)
    //   7, 8 -> outside cycle reaching subgroup 2: 1 -> 7 <-> 8 -> 2
    let mut metas: IndexVec<ModuleIdx, LinkingMetadata> =
      (0..9).map(|_| LinkingMetadata::default()).collect();
    metas[ModuleIdx::new(0)].load_dependencies.extend([ModuleIdx::new(3), ModuleIdx::new(5)]);
    metas[ModuleIdx::new(3)].load_dependencies.insert(ModuleIdx::new(4));
    metas[ModuleIdx::new(4)].load_dependencies.insert(ModuleIdx::new(1));
    metas[ModuleIdx::new(5)].load_dependencies.insert(ModuleIdx::new(6));
    metas[ModuleIdx::new(1)].load_dependencies.insert(ModuleIdx::new(7));
    metas[ModuleIdx::new(7)].load_dependencies.insert(ModuleIdx::new(8));
    metas[ModuleIdx::new(8)].load_dependencies.extend([ModuleIdx::new(7), ModuleIdx::new(2)]);

    let mut subgroups = FxHashMap::default();
    for key in 0..3u32 {
      let mut bits = BitSet::new(3);
      bits.set_bit(key);
      subgroups.insert(
        key,
        EntriesAwareSubgroup {
          bits,
          modules: FxHashSet::from_iter([ModuleIdx::new(key as usize)]),
          sizes: 10.0,
        },
      );
    }

    let graph = SubgroupDependencyGraph::build(&subgroups, 3, &metas);
    assert!(graph.would_create_cycle(0, 1));
    assert!(graph.would_create_cycle(1, 2));
    assert!(graph.would_create_cycle(0, 2));
  }

  #[test]
  fn merge_retries_deferred_candidate_after_two_cycle_collapse() {
    // Subgroup 0 (size 10) -> 2-cycle (subgroup 1 size 60 <-> subgroup 2 size 60).
    // With threshold 100:
    //   1. Candidate 0 pops first: both 1 (via 0->2->1) and 2 (via 0->1->2) are blocked, so 0 is deferred.
    //   2. Candidate 1 pops next and collapses the 2-cycle into 2 (size becomes 120 >= 100).
    //   3. Collapsing the 2-cycle unlocks deferred candidate 0, which now merges into 2.
    let sizes = [10.0, 60.0, 60.0];
    let mut subgroups = FxHashMap::default();
    for (idx, &size) in sizes.iter().enumerate() {
      let key = u32::try_from(idx).unwrap();
      let mut bits = BitSet::new(3);
      bits.set_bit(key);
      subgroups.insert(
        key,
        EntriesAwareSubgroup {
          bits,
          modules: FxHashSet::from_iter([ModuleIdx::new(idx)]),
          sizes: size,
        },
      );
    }

    let mut dep_graph = SubgroupDependencyGraph::new(3);
    dep_graph.add_edge(0, 1, false);
    dep_graph.add_edge(0, 2, false);
    dep_graph.add_edge(1, 2, false);
    dep_graph.add_edge(2, 1, false);

    let keys = [0, 1, 2];
    merge_entries_aware_subgroups(
      &mut subgroups,
      &keys,
      100.0,
      |idx| sizes[idx.index()],
      &mut dep_graph,
    );

    assert_eq!(subgroups.len(), 1);
    let merged = subgroups.values().next().unwrap();
    assert_eq!(merged.modules.len(), 3);
  }

  #[test]
  fn subgroup_dep_graph_prepared_matches_reference_on_random_graphs() {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || {
      state ^= state << 13;
      state ^= state >> 7;
      state ^= state << 17;
      state
    };

    for case in 0..500u32 {
      let n = usize::try_from(3 + (next_u64() % 8)).unwrap();
      let edge_pct = 15 + (next_u64() % 70);
      let mut graph = SubgroupDependencyGraph::new(n);

      for u in 0..u32::try_from(n).unwrap() {
        for v in 0..u32::try_from(n).unwrap() {
          if u != v && (next_u64() % 100) < edge_pct {
            let via_outside = (next_u64() % 5) == 0;
            graph.add_edge(u, v, via_outside);
          }
        }
      }

      let mut active: Vec<u32> = (0..u32::try_from(n).unwrap()).collect();
      for step in 0..3 {
        for &candidate in &active {
          graph.prepare_candidate(candidate);
          for &target in &active {
            if candidate == target {
              continue;
            }
            assert_eq!(
              graph.would_create_cycle_for_prepared(candidate, target),
              graph.would_create_cycle(candidate, target),
              "mismatch on random graph {case} step {step} pair ({candidate}, {target})",
            );
          }
        }

        if active.len() <= 2 {
          break;
        }
        let from_pos = usize::try_from(next_u64()).unwrap() % active.len();
        let from = active.swap_remove(from_pos);
        let to = active[usize::try_from(next_u64()).unwrap() % active.len()];
        graph.contract(from, to);
      }
    }
  }

  #[test]
  fn subgroup_dep_graph_build_handles_many_small_groups_sparsely() {
    let mut metas: IndexVec<ModuleIdx, LinkingMetadata> =
      (0..4_000).map(|_| LinkingMetadata::default()).collect();
    for g in 0..50usize {
      let base = g * 5;
      // subgroup 0 (base) -> outside (base+3) -> subgroup 1 (base+1) -> subgroup 2 (base+2)
      // subgroup 0 (base) -> dead outside leaf (base+4)
      metas[ModuleIdx::new(base)]
        .load_dependencies
        .extend([ModuleIdx::new(base + 3), ModuleIdx::new(base + 4)]);
      metas[ModuleIdx::new(base + 3)].load_dependencies.insert(ModuleIdx::new(base + 1));
      metas[ModuleIdx::new(base + 1)].load_dependencies.insert(ModuleIdx::new(base + 2));
    }

    for g in 0..50usize {
      let base = g * 5;
      let mut subgroups = FxHashMap::default();
      for key in 0..3u32 {
        let mut bits = BitSet::new(3);
        bits.set_bit(key);
        subgroups.insert(
          key,
          EntriesAwareSubgroup {
            bits,
            modules: FxHashSet::from_iter([ModuleIdx::new(base + key as usize)]),
            sizes: 10.0,
          },
        );
      }

      let graph = SubgroupDependencyGraph::build(&subgroups, 3, &metas);
      assert!(graph.would_create_cycle(0, 1));
      assert!(graph.would_create_cycle(0, 2));
      assert!(!graph.would_create_cycle(1, 2));
    }
  }

  #[test]
  fn merge_handles_dense_direct_edge_dag_without_creating_cycles() {
    let k = 40u32;
    let keys: Vec<u32> = (0..k).collect();
    let mut subgroups = FxHashMap::default();
    let mut graph = SubgroupDependencyGraph::new(k as usize);
    for i in 0..k {
      let mut bits = BitSet::new(2);
      bits.set_bit(i % 2);
      subgroups.insert(
        i,
        EntriesAwareSubgroup {
          bits,
          modules: FxHashSet::from_iter([ModuleIdx::new(i as usize)]),
          sizes: 10.0,
        },
      );
      for j in (i + 1)..k {
        // Adjacent edges cross an outside module; non-adjacent edges are direct shortcuts
        // with indirect paths through intermediate nodes, so no pair may merge.
        graph.add_edge(i, j, j == i + 1);
      }
    }

    merge_entries_aware_subgroups(&mut subgroups, &keys, 100.0, |_| 10.0, &mut graph);
    assert_eq!(subgroups.len(), k as usize);
  }

  fn has_chunk_cycle(
    chunks: &[Vec<ModuleIdx>],
    metas: &IndexVec<ModuleIdx, LinkingMetadata>,
  ) -> bool {
    let mut owner: FxHashMap<ModuleIdx, usize> = FxHashMap::default();
    for (ci, mods) in chunks.iter().enumerate() {
      for &m in mods {
        owner.insert(m, ci);
      }
    }
    let k = chunks.len();
    let mut adj: Vec<FxHashSet<usize>> = vec![FxHashSet::default(); k];
    for (ci, mods) in chunks.iter().enumerate() {
      for &m in mods {
        for &dep in &metas[m].load_dependencies {
          if let Some(&cj) = owner.get(&dep)
            && cj != ci
          {
            adj[ci].insert(cj);
          }
        }
      }
    }
    let mut indeg = vec![0usize; k];
    for edges in &adj {
      for &v in edges {
        indeg[v] += 1;
      }
    }
    let mut stack: Vec<usize> = (0..k).filter(|&i| indeg[i] == 0).collect();
    let mut visited = 0usize;
    while let Some(u) = stack.pop() {
      visited += 1;
      for &v in &adj[u] {
        indeg[v] -= 1;
        if indeg[v] == 0 {
          stack.push(v);
        }
      }
    }
    visited < k
  }

  fn split_entries_aware_for_test(
    initial_groups: Vec<Vec<ModuleIdx>>,
    keys: &[String],
    sizes: &[f64],
    metas: &IndexVec<ModuleIdx, LinkingMetadata>,
    min_size: f64,
    max_size: f64,
  ) -> Vec<Vec<ModuleIdx>> {
    let mut stack: Vec<(Vec<ModuleIdx>, f64)> = initial_groups
      .into_iter()
      .map(|mods| {
        let sz: f64 = mods.iter().map(|m| sizes[m.index()]).sum();
        (mods, sz)
      })
      .collect();
    let mut emitted: Vec<Vec<ModuleIdx>> = Vec::new();
    while let Some((mut mods, sz)) = stack.pop() {
      if mods.is_empty() || sz < min_size {
        continue;
      }
      if sz > max_size && mods.len() >= 2 {
        mods.sort_unstable_by(|a, b| {
          keys[a.index()].cmp(&keys[b.index()]).then(a.index().cmp(&b.index()))
        });
        let lex_keys: Vec<&str> = mods.iter().map(|m| keys[m.index()].as_str()).collect();
        let lex_sizes: Vec<f64> = mods.iter().map(|m| sizes[m.index()]).collect();
        if let Some((idx, ls, rs)) =
          pick_relevance_split_index(&lex_keys, &lex_sizes, min_size, max_size)
        {
          if super::split_creates_cycle(&mods[..idx], &mods[idx..], metas) {
            if let Some(pieces) = super::split_oversized_topological_similarity_with(
              &mods,
              metas,
              |m| keys[m.index()].as_str(),
              |m| u32::try_from(m.index()).unwrap(),
              |m| sizes[m.index()],
              min_size,
              max_size,
            ) {
              for (piece_mods, _) in pieces {
                emitted.push(piece_mods.into_iter().collect());
              }
              continue;
            }
          } else {
            stack.push((mods[..idx].to_vec(), ls));
            stack.push((mods[idx..].to_vec(), rs));
            continue;
          }
        }
      }
      emitted.push(mods);
    }
    emitted
  }

  #[test]
  fn max_size_lexical_fast_path_preserves_vendor_clustering_when_acyclic() {
    // Interleaved packages with acyclic intra-package deps:
    //   date-fns/format -> date-fns/parseISO
    //   react/jsx-runtime -> react/index
    let keys: Vec<String> = [
      "node_modules/date-fns/format.js",
      "node_modules/date-fns/parseISO.js",
      "node_modules/react/index.js",
      "node_modules/react/jsx-runtime.js",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let sizes = [50.0, 50.0, 50.0, 50.0];
    let mut metas: IndexVec<ModuleIdx, LinkingMetadata> =
      (0..4).map(|_| LinkingMetadata::default()).collect();
    metas[ModuleIdx::new(0)].load_dependencies.insert(ModuleIdx::new(1));
    metas[ModuleIdx::new(3)].load_dependencies.insert(ModuleIdx::new(2));

    let mods: Vec<ModuleIdx> = (0..4).map(ModuleIdx::new).collect();
    // Lexical split separates date-fns/* and react/* with zero cross-chunk cycle -> fast path.
    assert!(!super::split_creates_cycle(&mods[..2], &mods[2..], &metas));
    let mut chunks = split_entries_aware_for_test(vec![mods], &keys, &sizes, &metas, 0.0, 120.0);
    for c in &mut chunks {
      c.sort_by_key(|m| m.index());
    }
    chunks.sort_by_key(|c| c[0].index());
    assert_eq!(
      chunks,
      vec![vec![ModuleIdx::new(0), ModuleIdx::new(1)], vec![ModuleIdx::new(2), ModuleIdx::new(3)]]
    );
  }

  #[test]
  fn max_size_topological_fallback_avoids_direct_and_outside_bridge_cycles() {
    // Case 1 (direct cycle shape): e(2) -> d(1) -> g(3) -> b(0)
    // Lexical split picks [b, d, e] | [g], creating cycle {b,d,e} <-> {g}.
    // Topological fallback splits into {b} and {d, e, g} (acyclic).
    let keys: Vec<String> = ["shared/b.js", "shared/d.js", "shared/e.js", "shared/g.js"]
      .into_iter()
      .map(String::from)
      .collect();
    let sizes = [5657.0, 61.0, 61.0, 18611.0];
    let mut metas: IndexVec<ModuleIdx, LinkingMetadata> =
      (0..4).map(|_| LinkingMetadata::default()).collect();
    metas[ModuleIdx::new(2)].load_dependencies.insert(ModuleIdx::new(1));
    metas[ModuleIdx::new(1)].load_dependencies.insert(ModuleIdx::new(3));
    metas[ModuleIdx::new(3)].load_dependencies.insert(ModuleIdx::new(0));

    let mods: Vec<ModuleIdx> = (0..4).map(ModuleIdx::new).collect();
    assert!(super::split_creates_cycle(&mods[..3], &mods[3..], &metas));
    let chunks = split_entries_aware_for_test(vec![mods], &keys, &sizes, &metas, 0.0, 24_000.0);
    assert_eq!(chunks.len(), 2);
    assert!(!has_chunk_cycle(&chunks, &metas));

    // Case 2 (outside-bridge cycle shape): a(0) -> out(3) -> c(2) -> b(1)
    // Lexical split picks [a, b] | [c], creating cycle {a,b} -> out -> {c} -> {a,b}.
    // Bridge-aware topological fallback splits into {a} and {b, c} (acyclic with `out`).
    let keys2: Vec<String> = ["shared/a.js", "shared/b.js", "shared/c.js", "lib/out.js"]
      .into_iter()
      .map(String::from)
      .collect();
    let sizes2 = [200.0, 200.0, 300.0, 50.0];
    let mut metas2: IndexVec<ModuleIdx, LinkingMetadata> =
      (0..4).map(|_| LinkingMetadata::default()).collect();
    metas2[ModuleIdx::new(0)].load_dependencies.insert(ModuleIdx::new(3));
    metas2[ModuleIdx::new(3)].load_dependencies.insert(ModuleIdx::new(2));
    metas2[ModuleIdx::new(2)].load_dependencies.insert(ModuleIdx::new(1));

    let group2 = vec![ModuleIdx::new(0), ModuleIdx::new(1), ModuleIdx::new(2)];
    assert!(super::split_creates_cycle(&group2[..2], &group2[2..], &metas2));
    let mut chunks2 =
      split_entries_aware_for_test(vec![group2], &keys2, &sizes2, &metas2, 0.0, 480.0);
    assert!(chunks2.len() >= 2);
    chunks2.push(vec![ModuleIdx::new(3)]);
    assert!(!has_chunk_cycle(&chunks2, &metas2));
  }

  #[test]
  fn max_size_topological_fallback_terminates_on_single_scc_and_min_size_block() {
    // 1) Whole group is a single native SCC: a(0) <-> b(1).
    let keys = vec!["shared/a.js".to_string(), "shared/b.js".to_string()];
    let sizes = [200.0, 200.0];
    let mut metas: IndexVec<ModuleIdx, LinkingMetadata> =
      (0..2).map(|_| LinkingMetadata::default()).collect();
    metas[ModuleIdx::new(0)].load_dependencies.insert(ModuleIdx::new(1));
    metas[ModuleIdx::new(1)].load_dependencies.insert(ModuleIdx::new(0));
    let mods = vec![ModuleIdx::new(0), ModuleIdx::new(1)];
    assert!(
      super::split_oversized_topological_similarity_with(
        &mods,
        &metas,
        |m| keys[m.index()].as_str(),
        |m| u32::try_from(m.index()).unwrap(),
        |m| sizes[m.index()],
        0.0,
        250.0,
      )
      .is_none()
    );
    let emitted = split_entries_aware_for_test(vec![mods], &keys, &sizes, &metas, 0.0, 250.0);
    assert_eq!(emitted.len(), 1);

    // 2) Acyclic chain a(9) -> c(9) -> d(3) -> b(3) with min_size = 12, max_size = 15:
    // Lexical [a, b](12) | [c, d](12) would cycle, while the unique topological order
    // [b(3), d(3), c(9), a(9)] has no split with both sides >= 12. Must terminate without cycling.
    let keys2: Vec<String> = ["shared/a.js", "shared/b.js", "shared/c.js", "shared/d.js"]
      .into_iter()
      .map(String::from)
      .collect();
    let sizes2 = [9.0, 3.0, 9.0, 3.0];
    let mut metas2: IndexVec<ModuleIdx, LinkingMetadata> =
      (0..4).map(|_| LinkingMetadata::default()).collect();
    metas2[ModuleIdx::new(0)].load_dependencies.insert(ModuleIdx::new(2));
    metas2[ModuleIdx::new(2)].load_dependencies.insert(ModuleIdx::new(3));
    metas2[ModuleIdx::new(3)].load_dependencies.insert(ModuleIdx::new(1));
    let mods2: Vec<ModuleIdx> = (0..4).map(ModuleIdx::new).collect();
    let emitted2 = split_entries_aware_for_test(vec![mods2], &keys2, &sizes2, &metas2, 12.0, 15.0);
    assert_eq!(emitted2.len(), 1);
    assert!(!has_chunk_cycle(&emitted2, &metas2));
  }

  #[test]
  fn max_size_entries_aware_merge_and_split_never_introduces_cycles_on_random_dags() {
    let mut state: u64 = 0xD1B5_4A32_D192_ED03;
    let mut next_u64 = || {
      state ^= state << 13;
      state ^= state >> 7;
      state ^= state << 17;
      state
    };
    let dirs = ["shared", "pkg-a", "pkg-b", "vendor/react", "vendor/date-fns"];

    for case in 0..200usize {
      let n = usize::try_from(8 + (next_u64() % 18)).unwrap();
      let num_entries = u32::try_from(2 + (next_u64() % 4)).unwrap();
      let edge_pct = 20 + (next_u64() % 40);
      let include_recursively = (next_u64() % 3) == 0;

      let mut metas: IndexVec<ModuleIdx, LinkingMetadata> =
        (0..n).map(|_| LinkingMetadata::default()).collect();
      for u in 0..n {
        for v in (u + 1)..n {
          if (next_u64() % 100) < edge_pct {
            metas[ModuleIdx::new(u)].load_dependencies.insert(ModuleIdx::new(v));
          }
        }
      }

      let mut bits: Vec<BitSet> = (0..n).map(|_| BitSet::new(num_entries)).collect();
      for e in 0..num_entries {
        let roots = 1 + usize::try_from(next_u64() % 3).unwrap();
        for _ in 0..roots {
          let root = usize::try_from(next_u64()).unwrap() % n;
          let mut stack = vec![root];
          while let Some(u) = stack.pop() {
            if !bits[u].has_bit(e) {
              bits[u].set_bit(e);
              for &dep in &metas[ModuleIdx::new(u)].load_dependencies {
                stack.push(dep.index());
              }
            }
          }
        }
      }
      for u in 0..n {
        if bits[u].is_empty() {
          let e = u32::try_from(next_u64() % u64::from(num_entries)).unwrap();
          let mut stack = vec![u];
          while let Some(cur) = stack.pop() {
            if !bits[cur].has_bit(e) {
              bits[cur].set_bit(e);
              for &dep in &metas[ModuleIdx::new(cur)].load_dependencies {
                stack.push(dep.index());
              }
            }
          }
        }
      }

      let mut keys: Vec<String> = Vec::with_capacity(n);
      let mut sizes: Vec<f64> = Vec::with_capacity(n);
      for _ in 0..n {
        let d = dirs[usize::try_from(next_u64()).unwrap() % dirs.len()];
        let tag = next_u64() % 10_000;
        keys.push(format!("{d}/m_{tag:04}.js"));
        let sz = if (next_u64() % 4) == 0 {
          5_000 + (next_u64() % 15_000)
        } else {
          50 + (next_u64() % 2_000)
        };
        #[expect(clippy::cast_precision_loss)]
        sizes.push(sz as f64);
      }

      let mut in_group = vec![false; n];
      for slot in &mut in_group {
        if (next_u64() % 100) < 65 {
          *slot = true;
        }
      }
      if include_recursively {
        let mut stack: Vec<usize> = (0..n).filter(|&u| in_group[u]).collect();
        while let Some(u) = stack.pop() {
          for &dep in &metas[ModuleIdx::new(u)].load_dependencies {
            if !in_group[dep.index()] {
              in_group[dep.index()] = true;
              stack.push(dep.index());
            }
          }
        }
      }
      let group_mods: Vec<ModuleIdx> =
        (0..n).filter(|&u| in_group[u]).map(ModuleIdx::new).collect();
      if group_mods.len() < 3 {
        continue;
      }

      let mut bits_to_key: FxHashMap<BitSet, u32> = FxHashMap::default();
      let mut subgroups: FxHashMap<u32, EntriesAwareSubgroup> = FxHashMap::default();
      let mut next_key: u32 = 0;
      for &m in &group_mods {
        let b = &bits[m.index()];
        let key = *bits_to_key.entry(b.clone()).or_insert_with(|| {
          let k = next_key;
          next_key += 1;
          subgroups.insert(
            k,
            EntriesAwareSubgroup { bits: b.clone(), modules: FxHashSet::default(), sizes: 0.0 },
          );
          k
        });
        let sg = subgroups.get_mut(&key).unwrap();
        if sg.modules.insert(m) {
          sg.sizes += sizes[m.index()];
        }
      }
      if subgroups.len() > 1 {
        let key_list: Vec<u32> = (0..next_key).collect();
        let mut dep_graph = SubgroupDependencyGraph::build(&subgroups, next_key as usize, &metas);
        merge_entries_aware_subgroups(
          &mut subgroups,
          &key_list,
          100_000.0,
          |m| sizes[m.index()],
          &mut dep_graph,
        );
      }

      let initial_groups: Vec<Vec<ModuleIdx>> = subgroups
        .into_values()
        .filter(|sg| !sg.modules.is_empty())
        .map(|sg| sg.modules.into_iter().collect())
        .collect();
      let outside_chunks: Vec<Vec<ModuleIdx>> =
        (0..n).filter(|&u| !in_group[u]).map(|u| vec![ModuleIdx::new(u)]).collect();

      let mut pre_chunks = initial_groups.clone();
      pre_chunks.extend(outside_chunks.clone());
      let pre_cyclic = has_chunk_cycle(&pre_chunks, &metas);

      let total_group_size: f64 = group_mods.iter().map(|m| sizes[m.index()]).sum();
      let max_size = (total_group_size * 0.30).max(300.0);
      let min_size = if (next_u64() % 3) == 0 { 100.0 } else { 0.0 };

      let mut emitted =
        split_entries_aware_for_test(initial_groups, &keys, &sizes, &metas, min_size, max_size);
      emitted.extend(outside_chunks);
      assert!(
        pre_cyclic || !has_chunk_cycle(&emitted, &metas),
        "maxSize split introduced a chunk cycle on random DAG case {case}",
      );
    }
  }
}
