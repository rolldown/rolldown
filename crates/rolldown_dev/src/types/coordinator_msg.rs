use std::sync::Arc;

use arcstr::ArcStr;
use rolldown_fs_watcher::FsEvent;
use rolldown_utils::dashmap::FxDashSet;

use crate::type_aliases::{EnsureLatestBundleOutputSender, GetStateSender, ModuleChangedSender};
#[cfg(feature = "testing")]
use crate::type_aliases::{GetWatchedFilesSender, ScheduleBuildIfStaleSender};
use crate::types::error_stage::ErrorStage;

/// Messages sent to the BundleCoordinator
#[derive(Debug)]
pub enum CoordinatorMsg {
  WatchEvent(Vec<FsEvent>),
  BundleCompleted {
    /// `None` on success; on error, identifies which stage produced it
    /// so the coordinator can pick the right recovery task variant on
    /// the next file change. See `internal-docs/dev-engine/implementation.md` §7.
    error_stage: Option<ErrorStage>,
    has_generated_bundle_output: bool,
    /// The watch list the task's HMR stage added its loaded files to, when the task's
    /// rebuild then replaced it with a new list. See `BundlingTask::rebuild`.
    hmr_stage_watch_files: Option<Arc<FxDashSet<ArcStr>>>,
  },
  #[cfg(feature = "testing")]
  ScheduleBuildIfStale {
    reply: ScheduleBuildIfStaleSender,
  },
  GetState {
    reply: GetStateSender,
  },
  EnsureLatestBundleOutput {
    reply: EnsureLatestBundleOutputSender,
  },
  TriggerFullBuild,
  #[cfg(feature = "testing")]
  GetWatchedFiles {
    reply: GetWatchedFilesSender,
  },
  /// Notify that a module has changed programmatically (e.g., lazy compilation executed)
  ModuleChanged {
    module_id: String,
    /// The watch list of the build the lazy compile ran against. It holds the files
    /// the compile loaded. See `DevEngine::compile_lazy_entry`.
    watch_files: Arc<FxDashSet<ArcStr>>,
    /// Whether a lost HMR update is pending. Then the coordinator queues a `Rebuild`, and the
    /// task upgrades it to a full build that reloads every client (`BundlingTask::run_inner`).
    rebuild: bool,
    /// Answered once the coordinator watches `watch_files`. `compile_lazy_entry` waits for it
    /// before it returns the code, because the page can edit the route as soon as it runs it.
    reply: ModuleChangedSender,
  },
  /// A pull found a lost HMR update. The coordinator queues the task that reloads every
  /// client onto a full build. See `DevEngine::render_patch`.
  RecoverLostHmrUpdate,
  Close,
}
