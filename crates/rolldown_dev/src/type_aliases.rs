use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use futures::channel::oneshot;
#[cfg(feature = "testing")]
use rustc_hash::FxHashSet;

#[cfg(feature = "testing")]
use super::types::schedule_build_return::ScheduleBuildReturn;
use super::types::{
  coordinator_msg::CoordinatorMsg, coordinator_state_snapshot::CoordinatorStateSnapshot,
  ensure_latest_bundle_output_return::EnsureLatestBundleOutputReturn,
};

// GetBuildStatus message
pub type GetStateSender = oneshot::Sender<CoordinatorStateSnapshot>;

// ScheduleBuild message
#[cfg(feature = "testing")]
pub type ScheduleBuildIfStaleSender = oneshot::Sender<Option<ScheduleBuildReturn>>;

// Coordinator channel
pub type CoordinatorSender = UnboundedSender<CoordinatorMsg>;
pub type CoordinatorReceiver = UnboundedReceiver<CoordinatorMsg>;

pub type EnsureLatestBundleOutputSender = oneshot::Sender<Option<EnsureLatestBundleOutputReturn>>;

// LazyCompiled message: answered once the coordinator watches the lazy scan's files
pub type LazyCompiledSender = oneshot::Sender<()>;

#[cfg(feature = "testing")]
pub type GetWatchedFilesSender = oneshot::Sender<FxHashSet<String>>;
