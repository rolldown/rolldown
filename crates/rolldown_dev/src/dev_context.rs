use std::{
  future::Future,
  pin::Pin,
  sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
  },
};

use event_listener::Event;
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
  /// Counts the patch and lazy requests that reached the engine. A task that pushed an update
  /// waits until it stops changing before its rebuild (`BundlingTask::wait_for_pulls`).
  pub pull_requests: AtomicU64,
  is_closed: AtomicBool,
  close_event: Event,
}

impl DevContext {
  /// Both lazy compilation and HMR flush files after the scan. As in a failed build,
  /// report the other warnings but keep the check errors if a log handler throws.
  pub async fn emit_asset_warnings(
    output: &mut crate::BundleOutput,
    options: &rolldown::NormalizedBundlerOptions,
  ) -> rolldown_error::BuildResult<()> {
    let errors = options.take_check_errors(&mut output.warnings);
    let logged = rolldown::emit_warnings(&output.warnings, options).await;
    if errors.is_empty() { logged.map_err(Into::into) } else { Err(errors.into()) }
  }

  pub fn new(options: NormalizedDevOptions, coordinator_tx: CoordinatorSender) -> Self {
    Self {
      options,
      coordinator_tx,
      last_task_errored: AtomicBool::new(false),
      output_generation: AtomicU64::new(u64::MAX),
      pull_requests: AtomicU64::new(0),
      is_closed: AtomicBool::new(false),
      close_event: Event::new(),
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

  pub fn is_closed(&self) -> bool {
    self.is_closed.load(Ordering::SeqCst)
  }

  /// Returns `false` when the engine was already closed.
  pub fn mark_closed(&self) -> bool {
    if self.is_closed.swap(true, Ordering::SeqCst) {
      return false;
    }
    self.close_event.notify(usize::MAX);
    true
  }

  /// Ends when the engine is closed.
  pub async fn closed(&self) {
    // `Event` stores no notification, so listen before the check.
    let listener = self.close_event.listen();
    if self.is_closed() {
      return;
    }
    listener.await;
  }
}
