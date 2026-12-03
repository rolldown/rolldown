/// `ClassicBundler` is specifically designed to satisfy the Rollup API compatibility requirements for `RolldownBuild`.
///
/// # Purpose & Use Case
///
/// `ClassicBundler` exists to bridge the architectural mismatch between Rollup's API design and Rolldown's internal requirements:
/// - **Rollup's API**: Two-step process where `rollup(inputOptions)` returns a bundle, then `bundle.write(outputOptions)` uses it
/// - **Rolldown's Reality**: Requires both `InputOptions` and `OutputOptions` together to finish a build process
/// - **ClassicBundler's Solution**: Creates a fresh `BundleFactory` and `Bundle` on each `create_bundle()` call with complete options
///
/// This design makes `ClassicBundler` suitable for one-time builds that need Rollup compatibility, but unsuitable for
/// long-running processes like watch mode or dev mode that require incremental builds and HMR.
///
/// # The Rollup API Compatibility Problem
///
/// Rollup's two-step API allows creating a bundle with only input options, then calling `write(..)`/`generate(..)` multiple
/// times with different output options:
/// ```javascript
/// const bundle = await rollup({ input: 'src/index.js' });  // Step 1: Input options only
/// await bundle.write({ dir: 'dist/esm', format: 'esm' });  // Step 2: Output options
/// await bundle.write({ dir: 'dist/cjs', format: 'cjs' });  // Can call multiple times
/// ```
///
/// However, Rolldown's architecture requires both input and output options together to create a `Bundle`. To maintain
/// Rollup compatibility, `RolldownBuild` stores the input options and merges them with output options on each
/// `generate(..)`/`write(..)` call, then uses `ClassicBundler` to create a completely fresh build each time.
///
/// # Key Architectural Differences from Core `Bundler`
///
/// `ClassicBundler` and the core `Bundler` (in `crates/rolldown/src/bundler/`) serve fundamentally different purposes:
///
/// ## BundleFactory Usage
/// - **ClassicBundler**: Creates a fresh `BundleFactory` on every `create_bundle()` call, discarding it afterwards
/// - **Core Bundler**: Creates `BundleFactory` once in constructor, reuses it across all builds
///
/// ## Cache & Incremental Builds
/// - **ClassicBundler**: No cache - every build performs a full scan from scratch
/// - **Core Bundler**: Maintains `ScanStageCache` that persists module graph, resolved paths, and symbol tables between builds
///
/// ## Build Independence
/// - **ClassicBundler**: Each `create_bundle()` call is completely independent with no shared state
/// - **Core Bundler**: Builds share factory, cache, and resolver state for incremental compilation
///
/// # Why Two Bundlers Are Needed
///
/// - **ClassicBundler**: Provides Rollup API compatibility by creating fresh builds, but cannot support incremental builds or HMR
/// - **Core Bundler**: Supports incremental builds and HMR through state persistence, but cannot satisfy Rollup's two-step API pattern
///
/// Each bundler makes different architectural trade-offs optimized for its specific use case.
///
/// # Additional Architectural Benefits
///
/// Having two bundlers with the correct mental model of state separation provides a key development benefit:
///
/// With bundler-level state (factory, cache, session) properly separated from build-level state (the `Bundle` instance),
/// new features can be developed at the `Bundle` struct level and automatically work correctly for both bundlers without
/// negative side effects. This proper abstraction layer ensures that:
///
/// - Features added to `Bundle` are isolated from bundler lifecycle concerns
/// - Both `ClassicBundler` and core `Bundler` benefit from `Bundle` improvements
/// - The codebase maintains clear separation of concerns, preventing the wrong mental model that caused bugs previously
/// - Development is more maintainable as changes are made at the appropriate abstraction level
use rolldown::{Bundle, BundleFactory, BundleFactoryOptions, BundleHandle, BundlerOptions};
use rolldown_common::BundleMode;
use rolldown_error::{BuildDiagnostic, BuildResult};
use rolldown_plugin::__inner::SharedPluginable;
use rolldown_std_utils::{discard_panic_payload, panic_payload_message};
use rolldown_utils::futures::spawn_blocking;
use std::{panic::AssertUnwindSafe, sync::Arc};

use futures::FutureExt;

pub struct ClassicBundler {
  session_id: Arc<str>,
  debug_tracer: Option<rolldown_devtools::DebugTracer>,
  session: rolldown_devtools::Session,
  closed: bool,
  last_bundle_handle: Option<BundleHandle>,
}

impl ClassicBundler {
  pub fn new() -> Self {
    let session_id = rolldown_devtools::generate_session_id();
    Self {
      session_id,
      debug_tracer: None,
      session: rolldown_devtools::Session::dummy(),
      closed: false,
      last_bundle_handle: None,
    }
  }

  pub fn create_bundle(
    &mut self,
    bundler_options: BundlerOptions,
    plugins: Vec<SharedPluginable>,
  ) -> BuildResult<Bundle> {
    if self.closed {
      return Err(rolldown_error::BuildDiagnostic::already_closed().into());
    }
    self.enable_debug_tracing_if_needed(&bundler_options)?;

    let mut bundle_factory = BundleFactory::new(BundleFactoryOptions {
      bundler_options,
      plugins,
      session: Some(self.session.clone()),
      disable_tracing_setup: true,
    })?;

    let bundle = bundle_factory.create_bundle(BundleMode::FullBuild, None)?;

    self.last_bundle_handle = Some(bundle.context());

    Ok(bundle)
  }

  #[must_use = "Future must be awaited to do the actual cleanup work"]
  pub fn close(&mut self) -> impl Future<Output = anyhow::Result<()>> + Send + 'static {
    if !self.closed {
      self.closed = true;
    }
    // Release the handle with the first close rather than retaining it until the N-API
    // finalizer, which may never run on threadless WASI. A later close finds no handle,
    // so `closeBundle` runs once.
    let last_bundle_handle = self.last_bundle_handle.take();
    // When devtools is active, ask the writer thread to drain this session and
    // receive an ack. Consumers rely on "files are readable after
    // `bundle.close()` resolves" — see `internal-docs/devtools/implementation.md`.
    let devtools_flush_rx = self
      .debug_tracer
      .as_ref()
      .map(|_| rolldown_devtools::flush_session(self.session_id.as_ref().to_string()));
    // - The code is written in a non-intuitive way to satisfy the rustc and the upper usage of `BindingBundler#close`.
    // - We need the future to be `Send + 'static` for napi-rs, so we can't use `async fn` directly here.
    // - Read `BindingBundler#close` in `crates/rolldown_binding/src/binding_bundler.rs` for more details.
    async move {
      if let Some(handle) = last_bundle_handle {
        match AssertUnwindSafe(handle.plugin_driver().close_bundle(None)).catch_unwind().await {
          Ok(result) => result?,
          Err(payload) => {
            let message = panic_payload_message(&*payload);
            discard_panic_payload(payload);
            return Err(anyhow::anyhow!("closeBundle hook panicked: {message}"));
          }
        }
        // No later build uses this resolver. Clear its cache off the JS thread, which otherwise
        // frees it when V8 finalizes the plugin contexts, for the CLI at exit.
        let resolver = Arc::clone(&handle.plugin_driver().resolver);
        rolldown::spawn_deferred_job(move || resolver.clear_cache());
        rolldown::notify_memory_released();
      }
      if let Some(rx) = devtools_flush_rx {
        // Block on the writer-thread ack in a blocking task so we don't stall
        // a runtime worker. Bounded wait so a hung writer thread (e.g. stalled
        // fs I/O on an NFS disconnect) can't wedge `bundle.close()` forever.
        // All three failure modes (timeout, writer disconnected, blocking task
        // panicked) are surfaced as errors so the documented "logs readable
        // after close()" contract does not silently break.
        let join_result =
          spawn_blocking(move || rx.recv_timeout(std::time::Duration::from_secs(30)))
            .await
            .map_err(|err| anyhow::anyhow!("devtools flush task failed to join: {err}"))?;
        match join_result {
          Ok(()) => {}
          Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            return Err(anyhow::anyhow!(
              "devtools writer did not acknowledge session flush within 30s; \
               node_modules/.rolldown log files may be truncated"
            ));
          }
          Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            return Err(anyhow::anyhow!(
              "devtools writer thread disconnected before acknowledging flush; \
               node_modules/.rolldown log files may be truncated"
            ));
          }
        }
      }
      Ok(())
    }
  }

  pub fn closed(&self) -> bool {
    self.closed
  }

  fn enable_debug_tracing_if_needed(&mut self, options: &BundlerOptions) -> BuildResult<()> {
    check_devtools_mode(options)?;
    if self.debug_tracer.is_none() && self.configure_devtools_session_id(options)? {
      // Mirrors the `cwd` default in `prepare_build_context`; the wasm binding always supplies one because it has no process working directory.
      let cwd = options
        .cwd
        .clone()
        .unwrap_or_else(|| std::env::current_dir().expect("Failed to get current dir"));
      // Report mode: one folder per build output. A bundler opens one report, so its first
      // output picks the folder.
      let report_dir = options
        .devtools
        .as_ref()
        .is_some_and(|devtools| devtools.mode.as_deref() == Some("report"))
        .then(|| {
          rolldown_devtools::report_dir_for(&cwd, options.dir.as_deref(), options.file.as_deref())
        });
      self.debug_tracer =
        Some(rolldown_devtools::DebugTracer::init(Arc::clone(&self.session_id), cwd));
      // Caveat: `Span` must be created after initialization of `DebugTracer`, we need it to inject data to the tracking system.
      let session_span =
        tracing::debug_span!("session", CONTEXT_session_id = self.session_id.as_ref());
      // Update the `session` with the actual session span
      self.session = rolldown_devtools::Session::new(Arc::clone(&self.session_id), session_span);

      // Report mode: aggregate the event stream in-memory and emit an agent-readable report
      // instead of the JSON-lines log. Registered before the build emits any events.
      if let Some(report_dir) = report_dir {
        let config = rolldown_devtools::MetricsConfig::new(report_dir);
        rolldown_devtools::open_metrics_session(self.session_id.as_ref().to_string(), config);
      }
    }
    Ok(())
  }

  /// Returns whether devtools is enabled. When it is, a requested `devtools.sessionId` replaces the generated id.
  fn configure_devtools_session_id(&mut self, options: &BundlerOptions) -> BuildResult<bool> {
    let Some(devtools) = options.devtools.as_ref() else {
      return Ok(false);
    };
    let session_id: Arc<str> = if let Some(session_id) = devtools.session_id.as_deref() {
      // Uppercasing folds ſ and ß; lowercasing first also handles K and ẞ.
      if session_id
        .to_lowercase()
        .to_uppercase()
        .eq_ignore_ascii_case(rolldown_devtools::DEFAULT_SESSION_ID)
      {
        return Err(
          invalid_session_id(format!(
            "{session_id:?} is reserved for devtools events without a session context"
          ))
          .into(),
        );
      }
      // The id names the `node_modules/.rolldown/{session_id}` directory.
      if matches!(session_id, "" | "." | "..") || session_id.contains(['/', '\\', '\0']) {
        return Err(
          invalid_session_id(format!(
            "{session_id:?} must be one path segment: not empty, not \".\" or \"..\", and without \"/\", \"\\\" or NUL"
          ))
          .into(),
        );
      }
      Arc::from(session_id)
    } else {
      Arc::clone(&self.session_id)
    };
    self.session_id = session_id;
    Ok(true)
  }
}

/// Any `devtools.mode` other than `"full"` or `"report"` would silently fall back to the full
/// JSON-lines log, which can be several GB. The TS validator only warns, so Rust rejects it.
fn check_devtools_mode(options: &BundlerOptions) -> BuildResult<()> {
  let Some(mode) = options.devtools.as_ref().and_then(|devtools| devtools.mode.as_deref()) else {
    return Ok(());
  };
  if matches!(mode, "full" | "report") {
    return Ok(());
  }
  Err(
    BuildDiagnostic::bundler_initialize_error(
      format!(
        "Invalid value for option \"devtools.mode\" - expected \"full\" or \"report\", got {mode:?}."
      ),
      None,
    )
    .into(),
  )
}

fn invalid_session_id(reason: String) -> BuildDiagnostic {
  BuildDiagnostic::bundler_initialize_error(
    format!("Invalid value for option \"devtools.sessionId\" - {reason}."),
    None,
  )
}

#[cfg(test)]
mod tests {
  use std::{
    borrow::Cow,
    sync::atomic::{AtomicUsize, Ordering},
  };

  use rolldown_plugin::{
    HookCloseBundleArgs, HookNoopReturn, HookUsage, Plugin, PluginContext, Pluginable,
  };

  use super::*;

  #[test]
  fn devtools_session_id_uses_the_requested_value_or_generated_fallback() {
    let mut bundler = ClassicBundler::new();
    let generated_session_id = Arc::clone(&bundler.session_id);

    let disabled_options = BundlerOptions::default();
    assert!(!bundler.configure_devtools_session_id(&disabled_options).unwrap());
    assert!(Arc::ptr_eq(&bundler.session_id, &generated_session_id));

    let fallback_options =
      BundlerOptions { devtools: Some(rolldown::DevtoolsOptions::default()), ..Default::default() };
    assert!(bundler.configure_devtools_session_id(&fallback_options).unwrap());
    assert!(Arc::ptr_eq(&bundler.session_id, &generated_session_id));

    let requested_options = BundlerOptions {
      devtools: Some(rolldown::DevtoolsOptions {
        session_id: Some("requested-session".to_string()),
        ..Default::default()
      }),
      ..Default::default()
    };
    assert!(bundler.configure_devtools_session_id(&requested_options).unwrap());
    assert_eq!(bundler.session_id.as_ref(), "requested-session");
  }

  fn options_with_session_id(session_id: &str) -> BundlerOptions {
    BundlerOptions {
      devtools: Some(rolldown::DevtoolsOptions {
        session_id: Some(session_id.to_string()),
        ..Default::default()
      }),
      ..Default::default()
    }
  }

  fn configure_error(bundler: &mut ClassicBundler, session_id: &str) -> String {
    let err =
      bundler.configure_devtools_session_id(&options_with_session_id(session_id)).unwrap_err();
    err.iter().map(|e| e.to_diagnostic().to_string()).collect()
  }

  #[test]
  fn devtools_session_id_must_be_one_path_segment() {
    let mut bundler = ClassicBundler::new();
    let generated_session_id = Arc::clone(&bundler.session_id);
    for session_id in ["", ".", "..", "../x", "a/b", "a\\b", "a\0b"] {
      let message = configure_error(&mut bundler, session_id);
      assert!(message.contains("\"devtools.sessionId\""), "{message}");
      assert!(message.contains("must be one path segment"), "{message}");
    }
    assert!(Arc::ptr_eq(&bundler.session_id, &generated_session_id));
  }

  fn options_with_mode(mode: Option<&str>) -> BundlerOptions {
    BundlerOptions {
      devtools: Some(rolldown::DevtoolsOptions {
        mode: mode.map(str::to_string),
        ..Default::default()
      }),
      ..Default::default()
    }
  }

  #[test]
  fn devtools_mode_must_be_full_or_report() {
    check_devtools_mode(&BundlerOptions::default()).unwrap();
    for mode in [None, Some("full"), Some("report")] {
      check_devtools_mode(&options_with_mode(mode)).unwrap();
    }
    // `"metrics"` was the old name of `"report"`.
    for mode in ["metrics", "Report", "markdown", ""] {
      let err = check_devtools_mode(&options_with_mode(Some(mode))).unwrap_err();
      let message: String = err.iter().map(|e| e.to_diagnostic().to_string()).collect();
      assert!(message.contains("\"devtools.mode\""), "{message}");
      assert!(message.contains(&format!("got {mode:?}")), "{message}");
    }
  }

  #[test]
  #[expect(clippy::unicode_not_nfc)]
  fn devtools_session_id_cannot_use_the_fallback_id() {
    let mut bundler = ClassicBundler::new();
    for session_id in [
      rolldown_devtools::DEFAULT_SESSION_ID,
      "UNKNOWN-SESSION",
      "unKnown-session",
      "unknown-ſession",
      "unknown-seßion",
      "unknown-seẞion",
    ] {
      let message = configure_error(&mut bundler, session_id);
      assert!(message.contains("\"devtools.sessionId\""), "{message}");
      assert!(
        message.contains("is reserved for devtools events without a session context"),
        "{message}"
      );
    }
  }

  #[derive(Debug)]
  struct CountingClosePlugin {
    calls: Arc<AtomicUsize>,
  }

  impl Plugin for CountingClosePlugin {
    fn name(&self) -> Cow<'static, str> {
      "counting-close".into()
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
      Ok(())
    }
  }

  #[test]
  fn second_close_finds_no_handle_and_skips_close_bundle() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut bundler = ClassicBundler::new();
    let _bundle = bundler
      .create_bundle(
        BundlerOptions::default(),
        vec![Pluginable::new_shared(CountingClosePlugin { calls: Arc::clone(&calls) })],
      )
      .unwrap_or_else(|_| panic!("create bundle"));

    futures::executor::block_on(bundler.close()).expect("first close");
    futures::executor::block_on(bundler.close()).expect("second close");

    assert!(bundler.closed());
    assert!(bundler.last_bundle_handle.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
  }
}
