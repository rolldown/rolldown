use std::{
  future::Future,
  panic::AssertUnwindSafe,
  sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, AtomicU8, Ordering},
  },
};

use futures::FutureExt;
use rolldown_common::SharedNormalizedBundlerOptions;
use rolldown_plugin::SharedPluginDriver;
use rolldown_std_utils::{discard_panic_payload, panic_payload_message};

/// A lightweight handle to access bundle state after the `Bundle` has been consumed.
///
/// # Purpose
///
/// `BundleHandle` provides access to bundle configuration and state after the `Bundle` instance
/// has been consumed by operations like `write()`, `generate()`, or `scan()`. Since these methods
/// take ownership of the `Bundle` to prevent reuse, this handle enables:
///
/// - **Post-build cleanup**: Calling plugin lifecycle hooks like `close_bundle()` after the build completes
/// - **Watch file inspection**: Accessing the list of files that should trigger rebuilds in watch mode
/// - **Configuration access**: Reading bundler options used during the build
///
/// # Why This Exists
///
/// Rolldown's `Bundle` methods intentionally take ownership (`self`) to enforce single-use semantics
/// and prevent accidental reuse of consumed bundles. However, some operations need to access bundle
/// data after the build completes:
///
/// - `ClassicBundler` and `BundleFactory` store the last `BundleHandle` to call cleanup hooks
/// - The binding layer uses it to expose watch files to JavaScript via `get_watch_files()`
///
/// Without `BundleHandle`, these post-consumption operations would be impossible since the `Bundle`
/// has been moved and consumed.
///
/// # Usage Pattern
///
/// ```rust,ignore
/// let bundle = bundle_factory.create_bundle();
/// let handle = bundle.context(); // Extract handle before consuming
/// let output = bundle.write().await?; // Bundle consumed here
/// // Can still access data via handle:
/// let watch_files = handle.watch_files();
/// handle.plugin_driver().close_bundle().await?;
/// ```
#[derive(Clone)]
pub struct BundleHandle {
  pub(crate) options: SharedNormalizedBundlerOptions,
  pub(crate) plugin_driver: SharedPluginDriver,
  pub(crate) close_hooks_completed: Arc<AtomicBool>,
  /// Shared by every handle of the bundle.
  pub(crate) close_state: Arc<CloseState>,
}

#[derive(Default)]
pub struct CloseState {
  /// [`CLOSED`], [`CLOSING`] and [`FINISH_AFTER_CLOSE`].
  bits: AtomicU8,
  /// Whether the next build of the bundler started. See [`BundleHandle::clear_for_next_build`].
  superseded: Mutex<bool>,
}

/// `close` has started.
const CLOSED: u8 = 1;
/// The `closeBundle` hooks of `close` run.
const CLOSING: u8 = 2;
/// `finish` came while `CLOSING`, so `close` finishes the build when the hooks end.
const FINISH_AFTER_CLOSE: u8 = 4;

impl BundleHandle {
  /// Get the bundler options used in this bundle.
  pub fn options(&self) -> &SharedNormalizedBundlerOptions {
    &self.options
  }

  /// Get the watch files collected during this bundle.
  ///
  /// These files should trigger a rebuild in watch mode when modified.
  pub fn watch_files(&self) -> &Arc<rolldown_plugin::WatchFiles> {
    &self.plugin_driver.watch_files
  }

  /// Get the plugin driver used in this bundle.
  ///
  /// Primarily used to call cleanup hooks like `close_bundle()` after the build completes.
  pub fn plugin_driver(&self) -> &SharedPluginDriver {
    &self.plugin_driver
  }

  /// Whether build error handling already ran the `closeBundle` hooks.
  pub fn close_hooks_completed(&self) -> bool {
    self.close_hooks_completed.load(Ordering::SeqCst)
  }

  /// Run the `closeBundle` hooks unless build error handling already ran them.
  pub async fn run_close_bundle_hooks(&self) -> anyhow::Result<()> {
    if self.close_hooks_completed() {
      return Ok(());
    }
    match AssertUnwindSafe(self.plugin_driver.close_bundle(None)).catch_unwind().await {
      Ok(result) => result,
      Err(payload) => {
        let message = panic_payload_message(&*payload);
        // A hostile payload destructor can panic again; the shared helper
        // leaks only that nested payload, whose destructor is likewise untrusted.
        discard_panic_payload(payload);
        Err(anyhow::anyhow!("closeBundle hook panicked: {message}"))
      }
    }
  }

  /// Run the `closeBundle` hooks, then clear the driver, also when a hook fails. Only the first
  /// call does this. A later call returns at once, also while the first one runs: a `closeBundle`
  /// hook may await the close of its own result. The driver is not cleared when the next build
  /// started meanwhile: see [`Self::clear_for_next_build`].
  pub async fn close(&self) -> anyhow::Result<()> {
    match self.begin_close() {
      Some(closing) => closing.await,
      None => Ok(()),
    }
  }

  /// Starts [`Self::close`] unless a close started before, and returns the close to await. Starting
  /// it sets `CLOSED` and `CLOSING` in one step, so a [`Self::finish`] right after it waits for the
  /// `closeBundle` hooks, also when the caller runs the close on another task.
  pub fn begin_close(&self) -> Option<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let started = self
      .close_state
      .bits
      .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
        (state & CLOSED == 0).then_some(state | CLOSED | CLOSING)
      })
      .is_ok();
    let handle = self.clone();
    started.then_some(async move { handle.run_close().await })
  }

  async fn run_close(&self) -> anyhow::Result<()> {
    let result = self.run_close_bundle_hooks().await;
    // Held while clearing, so the next build cannot start between the check and the clear.
    let superseded = self.close_state.superseded.lock().unwrap_or_else(PoisonError::into_inner);
    if !*superseded {
      self.plugin_driver.clear();
    }
    drop(superseded);
    let state = self.close_state.bits.fetch_and(!(CLOSING | FINISH_AFTER_CLOSE), Ordering::SeqCst);
    if state & FINISH_AFTER_CLOSE != 0 {
      self.plugin_driver.finish();
    }
    crate::utils::build_activity::notify_memory_released();
    result
  }

  /// Makes a later `close` do nothing.
  #[cfg(feature = "experimental")]
  pub(crate) fn mark_closed(&self) {
    self.close_state.bits.fetch_or(CLOSED, Ordering::SeqCst);
  }

  /// Ends the build for what JS keeps, such as a plugin context, once no hook of it runs anymore:
  /// right away, or at the end of a running `close`. The owner calls it when it starts the next
  /// build or closes, after it closed this build. See
  /// internal-docs/bundler-data-lifecycle/implementation.md ("Build data that hooks get").
  pub fn finish(&self) {
    let deferred =
      self.close_state.bits.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
        (state & CLOSING != 0).then_some(state | FINISH_AFTER_CLOSE)
      });
    if deferred.is_err() {
      self.plugin_driver.finish();
    }
  }

  /// Clear the driver before the next build of the bundler starts. The driver shares the file
  /// emitter and the module infos with the next build, so a close of this build that ends later,
  /// such as one that Vite starts in `BUNDLE_END` and does not await, must not clear them again.
  pub fn clear_for_next_build(&self) {
    let mut superseded = self.close_state.superseded.lock().unwrap_or_else(PoisonError::into_inner);
    *superseded = true;
    self.plugin_driver.clear();
  }
}

#[cfg(test)]
mod tests {
  use crate::{BundleFactory, BundleFactoryOptions};
  use rolldown_common::BundleMode;
  use rolldown_plugin::{
    HookCloseBundleArgs, HookNoopReturn, HookUsage, Plugin, PluginContext, Pluginable,
  };
  use std::{
    borrow::Cow,
    sync::{
      Arc,
      atomic::{AtomicUsize, Ordering},
    },
  };

  /// Waits in `closeBundle` until released, and records whether its build was live there.
  #[derive(Debug)]
  struct WaitingClosePlugin {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    live_in_hook: Arc<AtomicUsize>,
  }

  impl Plugin for WaitingClosePlugin {
    fn name(&self) -> Cow<'static, str> {
      "waiting-close".into()
    }

    fn register_hook_usage(&self) -> HookUsage {
      HookUsage::CloseBundle
    }

    async fn close_bundle(
      &self,
      ctx: &PluginContext,
      _args: Option<&HookCloseBundleArgs<'_>>,
    ) -> HookNoopReturn {
      self.entered.notify_one();
      self.release.notified().await;
      if ctx.meta().scope().is_some() {
        self.live_in_hook.fetch_add(1, Ordering::SeqCst);
      }
      Ok(())
    }
  }

  #[tokio::test(flavor = "multi_thread")]
  async fn finish_during_close_waits_for_the_close_bundle_hooks() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let live_in_hook = Arc::new(AtomicUsize::new(0));
    let mut factory = BundleFactory::new(BundleFactoryOptions {
      plugins: vec![Pluginable::new_shared(WaitingClosePlugin {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        live_in_hook: Arc::clone(&live_in_hook),
      })],
      disable_tracing_setup: true,
      ..Default::default()
    })
    .expect("create bundle factory");
    let bundle = factory.create_bundle(BundleMode::FullBuild, None).expect("create bundle");
    let handle = bundle.context();
    let build = handle.plugin_driver().build_scope();

    let closing = tokio::spawn({
      let handle = handle.clone();
      async move { handle.close().await }
    });
    entered.notified().await;
    handle.finish();
    assert!(build.upgrade().is_some(), "the build ends after its closeBundle hooks");
    release.notify_one();
    closing.await.expect("join close").expect("close");
    assert_eq!(live_in_hook.load(Ordering::SeqCst), 1);
    assert!(build.upgrade().is_none(), "the close ends the build after its hooks");

    handle.close().await.expect("a second close is a no-op");
  }

  #[tokio::test(flavor = "multi_thread")]
  async fn close_during_close_returns_at_once() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let live_in_hook = Arc::new(AtomicUsize::new(0));
    let mut factory = BundleFactory::new(BundleFactoryOptions {
      plugins: vec![Pluginable::new_shared(WaitingClosePlugin {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        live_in_hook: Arc::clone(&live_in_hook),
      })],
      disable_tracing_setup: true,
      ..Default::default()
    })
    .expect("create bundle factory");
    let bundle = factory.create_bundle(BundleMode::FullBuild, None).expect("create bundle");
    let handle = bundle.context();

    let first = tokio::spawn({
      let handle = handle.clone();
      async move { handle.close().await }
    });
    entered.notified().await;
    handle.close().await.expect("returns at once");
    assert!(!first.is_finished(), "the first close still runs its hooks");
    release.notify_one();
    first.await.expect("join first close").expect("first close");
    assert_eq!(live_in_hook.load(Ordering::SeqCst), 1);
  }

  #[derive(Debug)]
  struct PanickingClosePlugin {
    calls: Arc<AtomicUsize>,
  }

  #[derive(Debug)]
  struct HostilePanicPayload {
    drops: Arc<AtomicUsize>,
  }

  impl Drop for HostilePanicPayload {
    fn drop(&mut self) {
      self.drops.fetch_add(1, Ordering::SeqCst);
      panic!("close panic payload destructor escaped");
    }
  }

  #[derive(Debug)]
  struct HostilePanickingClosePlugin {
    calls: Arc<AtomicUsize>,
    payload_drops: Arc<AtomicUsize>,
  }

  impl Plugin for HostilePanickingClosePlugin {
    fn name(&self) -> Cow<'static, str> {
      "hostile-panicking-close".into()
    }

    fn register_hook_usage(&self) -> HookUsage {
      HookUsage::CloseBundle
    }

    async fn close_bundle(
      &self,
      _ctx: &PluginContext,
      _args: Option<&HookCloseBundleArgs<'_>>,
    ) -> HookNoopReturn {
      self.calls.fetch_add(1, Ordering::SeqCst);
      std::panic::panic_any(HostilePanicPayload { drops: Arc::clone(&self.payload_drops) });
    }
  }

  impl Plugin for PanickingClosePlugin {
    fn name(&self) -> Cow<'static, str> {
      "panicking-close".into()
    }

    fn register_hook_usage(&self) -> HookUsage {
      HookUsage::CloseBundle
    }

    async fn close_bundle(
      &self,
      _ctx: &PluginContext,
      _args: Option<&HookCloseBundleArgs<'_>>,
    ) -> HookNoopReturn {
      self.calls.fetch_add(1, Ordering::SeqCst);
      panic!("native close panic");
    }
  }

  #[tokio::test(flavor = "multi_thread")]
  async fn close_after_the_next_build_started_does_not_clear_the_driver() {
    let mut factory = BundleFactory::new(BundleFactoryOptions {
      disable_tracing_setup: true,
      ..Default::default()
    })
    .expect("create bundle factory");
    let bundle = factory.create_bundle(BundleMode::FullBuild, None).expect("create bundle");
    let handle = bundle.context();

    handle.clear_for_next_build();
    // Stands for the state that the driver shares with the next build.
    handle.watch_files().insert("next-build.js".into());
    handle.close().await.expect("close");
    assert!(handle.watch_files().contains("next-build.js"), "the close must not clear it");
  }

  #[tokio::test(flavor = "multi_thread")]
  async fn close_contains_panics_and_clears_resources() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut factory = BundleFactory::new(BundleFactoryOptions {
      plugins: vec![Pluginable::new_shared(PanickingClosePlugin { calls: Arc::clone(&calls) })],
      disable_tracing_setup: true,
      ..Default::default()
    })
    .expect("create bundle factory");
    let bundle = factory.create_bundle(BundleMode::FullBuild, None).expect("create bundle");
    let handle = bundle.context();
    handle.watch_files().insert("retained.js".into());

    let error = handle.close().await.expect_err("panicking close must become an error");
    assert!(error.to_string().contains("closeBundle hook panicked: native close panic"));
    assert!(handle.watch_files().is_empty(), "cleanup must run after a hook panic");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    handle.close().await.expect("a second close is a no-op");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
  }

  #[tokio::test(flavor = "multi_thread")]
  async fn close_contains_a_panicking_payload_drop_and_clears_resources() {
    let calls = Arc::new(AtomicUsize::new(0));
    let payload_drops = Arc::new(AtomicUsize::new(0));
    let mut factory = BundleFactory::new(BundleFactoryOptions {
      plugins: vec![Pluginable::new_shared(HostilePanickingClosePlugin {
        calls: Arc::clone(&calls),
        payload_drops: Arc::clone(&payload_drops),
      })],
      disable_tracing_setup: true,
      ..Default::default()
    })
    .expect("create bundle factory");
    let bundle = factory.create_bundle(BundleMode::FullBuild, None).expect("create bundle");
    let handle = bundle.context();
    handle.watch_files().insert("retained.js".into());

    let error = handle.close().await.expect_err("panicking close must become an error");
    assert_eq!(error.to_string(), "closeBundle hook panicked: non-string panic payload");
    assert!(handle.watch_files().is_empty(), "cleanup must run after payload destruction panics");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(payload_drops.load(Ordering::SeqCst), 1);

    handle.close().await.expect("a second close is a no-op");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
  }
}
