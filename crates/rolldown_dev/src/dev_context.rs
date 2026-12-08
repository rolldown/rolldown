use std::{
  future::Future,
  pin::Pin,
  sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
  },
};

use futures::future::Shared;

use crate::{NormalizedDevOptions, type_aliases::CoordinatorSender};

pub type SharedDevContext = Arc<DevContext>;

pub type PinBoxSendStaticFuture<T = ()> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

// The future represents an ongoing `BundlingTask`
pub type BundlingFuture = Shared<PinBoxSendStaticFuture<()>>;

pub struct DevContext {
  pub options: NormalizedDevOptions,
  pub coordinator_tx: CoordinatorSender,
  /// Whether the previous bundling task errored. The next HMR compute passes it
  /// as `last_build_errored` to disable the unchanged-output suppression, so a
  /// byte-identical recovery still reaches clients stuck on that error. The next
  /// task also reads it to clear the resolver cache
  /// (`BundlingTask::should_clear_resolver_cache`). Written at the end of every
  /// task; tasks are serialized by the coordinator.
  pub last_task_errored: AtomicBool,
  /// See `output_generation`. `u64::MAX` until the first successful build.
  output_generation: AtomicU64,
}

impl DevContext {
  pub fn new(options: NormalizedDevOptions, coordinator_tx: CoordinatorSender) -> Self {
    Self {
      options,
      coordinator_tx,
      last_task_errored: AtomicBool::new(false),
      output_generation: AtomicU64::new(u64::MAX),
    }
  }

  /// The HMR generation of the last successful build's output. A pull that has no `g` gets
  /// it (see `ClientHave::parse_query`).
  pub fn output_generation(&self) -> Option<u32> {
    u32::try_from(self.output_generation.load(Ordering::SeqCst)).ok()
  }

  pub fn set_output_generation(&self, generation: u32) {
    self.output_generation.store(u64::from(generation), Ordering::SeqCst);
  }
}
