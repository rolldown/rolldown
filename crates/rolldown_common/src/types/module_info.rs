use std::sync::Arc;

use arcstr::ArcStr;
use oxc_str::CompactStr;
use rolldown_utils::dashmap::FxDashMap;

use crate::{ExportsKind, ModuleId, side_effects::DeterminedSideEffects};

#[derive(Debug, Clone)]
pub struct ModuleInfo {
  pub code: Option<ArcStr>,
  pub id: ModuleId,
  pub is_entry: bool,
  pub importers: ModuleIdList,
  pub dynamic_importers: ModuleIdList,
  pub imported_ids: ModuleIdList,
  pub dynamically_imported_ids: ModuleIdList,
  pub exports: Vec<CompactStr>,
  pub input_format: ExportsKind,
  pub side_effects: Option<ModuleInfoSideEffects>,
}

/// The values behind `getModuleInfo().moduleSideEffects`. Both are declared values, not results of
/// the statement analysis. A value that a plugin wrote is kept apart, in
/// [`ModuleSideEffectsOverrides`](crate::ModuleSideEffectsOverrides), and replaces `decided` when
/// the info is read. See internal-docs/cache/implementation.md.
#[derive(Debug, Clone, Copy)]
pub struct ModuleInfoSideEffects {
  /// The last hook value, or the written value once it is applied. `None`: nothing decided, or a
  /// write of `null`, so the info shows `without_hook`.
  pub decided: Option<DeterminedSideEffects>,
  pub without_hook: SideEffectsWithoutHook,
}

/// The value `getModuleInfo().moduleSideEffects` shows when no hook decided.
#[derive(Debug, Clone, Copy)]
pub enum SideEffectsWithoutHook {
  Known(bool),
  /// `treeshake.moduleSideEffects` is a function. It runs for a module only when this value or
  /// the tree-shaking value without hooks is needed, and
  /// [`ModuleSideEffectsOverrides`](crate::ModuleSideEffectsOverrides) keeps its result. When it
  /// returns no boolean, the value is `fallback`.
  OptionFn {
    fallback: bool,
    external: bool,
  },
}

impl ModuleInfoSideEffects {
  /// The shown value. `None` only while it needs a `treeshake.moduleSideEffects` call that has not
  /// run yet.
  pub fn shown(&self) -> Option<DeterminedSideEffects> {
    self.decided.or(match self.without_hook {
      SideEffectsWithoutHook::Known(value) => Some(DeterminedSideEffects::UserDefined(value)),
      SideEffectsWithoutHook::OptionFn { .. } => None,
    })
  }
}

impl ModuleInfo {
  /// The info of a module whose task has not parsed it yet.
  pub fn placeholder(
    id: ModuleId,
    is_entry: bool,
    side_effects: Option<ModuleInfoSideEffects>,
  ) -> Self {
    Self {
      code: None,
      id,
      is_entry,
      importers: ModuleIdList::default(),
      dynamic_importers: ModuleIdList::default(),
      imported_ids: ModuleIdList::default(),
      dynamically_imported_ids: ModuleIdList::default(),
      exports: vec![],
      input_format: ExportsKind::None,
      side_effects,
    }
  }
}

/// Immutable module IDs shared by the scan graph and its plugin snapshots. Empty lists
/// have no shared allocation and incur no reference-count traffic across scanner threads.
#[derive(Debug, Clone, Default)]
pub struct ModuleIdList(Option<Arc<[ModuleId]>>);

impl std::ops::Deref for ModuleIdList {
  type Target = [ModuleId];

  fn deref(&self) -> &Self::Target {
    self.0.as_deref().unwrap_or_default()
  }
}

impl FromIterator<ModuleId> for ModuleIdList {
  fn from_iter<I: IntoIterator<Item = ModuleId>>(items: I) -> Self {
    let mut items = items.into_iter().peekable();
    Self(items.peek().is_some().then(|| items.collect()))
  }
}

#[derive(Debug, Default)]
pub struct ModuleInfoMap(FxDashMap<ArcStr, Arc<ModuleInfo>>);

impl std::ops::Deref for ModuleInfoMap {
  type Target = FxDashMap<ArcStr, Arc<ModuleInfo>>;

  fn deref(&self) -> &Self::Target {
    &self.0
  }
}

// Plugin contexts can outlive the build and keep this map until Node finalizes them.
// Only the last owner can release it. A finalizer can run on the JS thread, so its
// completion must be independent of workers that may be waiting for JS.
// See internal-docs/bundler-data-lifecycle/implementation.md.
#[cfg(not(target_family = "wasm"))]
impl Drop for ModuleInfoMap {
  fn drop(&mut self) {
    const MIN_MODULES: usize = 4096;
    const MAX_WORKERS: usize = 4;
    if self.0.len() < MIN_MODULES {
      return;
    }
    // Not `rayon::current_num_threads`: off a pool thread it would create Rayon's global pool.
    let workers =
      std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get).min(MAX_WORKERS);
    if workers == 1 {
      return;
    }
    let shards = self.0.shards_mut();
    let batch_size = shards.len().div_ceil(workers);
    std::thread::scope(|scope| {
      let mut batches = shards.chunks_mut(batch_size);
      let first = batches.next().expect("DashMap has at least one shard");
      for batch in batches {
        // If a worker cannot start, DashMap's ordinary drop releases its shard.
        let _ = std::thread::Builder::new().spawn_scoped(scope, move || {
          for shard in batch {
            shard.get_mut().clear();
          }
        });
      }
      for shard in first {
        shard.get_mut().clear();
      }
    });
  }
}
