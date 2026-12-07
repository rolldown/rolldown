use napi_async_runtime::{
  BindingRuntimeFlavor, RuntimeFlavor, RuntimeOptions, install_exact,
  max_async_runtime_worker_threads, parse_thread_count, resolve_thread_count, set_worker_exit_hook,
};
use napi_derive::napi;

// The backend and the CurrentThread host exports are napi-async-runtime's; see
// internal-docs/async-runtime/implementation.md, "Backend adapter".

/// Called from the main thread's `process` `exit` event. The native runtime then skips its
/// shutdown at environment teardown and leaves its workers parked for the process exit to end.
#[napi]
pub fn mark_process_exiting() {
  napi_async_runtime::mark_process_exiting();
}

// See internal-docs/async-runtime/implementation.md, "Configuration".

/// Which target family this binding was compiled for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedRuntimeTarget {
  Native,
  /// `wasm32-wasip1`: threadless wasm (no atomics).
  Wasi,
  /// `wasm32-wasip1-threads`: wasm with real OS threads (atomics).
  WasiThreads,
}

/// Raw environment values consumed by the resolver. `from_process` is the
/// ONLY place the process environment is read for runtime configuration.
#[derive(Debug, Clone, Default)]
pub struct RuntimeEnv {
  /// `ROLLDOWN_RUNTIME` -- flavor override.
  pub runtime: Option<String>,
  /// `ROLLDOWN_WORKER_THREADS`.
  pub worker_threads: Option<String>,
  /// `TOKIO_WORKER_THREADS`: the native fallback when `worker_threads` is not a
  /// positive integer.
  pub tokio_worker_threads: Option<String>,
}

impl RuntimeEnv {
  fn from_process() -> Self {
    Self {
      runtime: std::env::var("ROLLDOWN_RUNTIME").ok(),
      worker_threads: std::env::var("ROLLDOWN_WORKER_THREADS").ok(),
      tokio_worker_threads: std::env::var("TOKIO_WORKER_THREADS").ok(),
    }
  }
}

/// The effective values the runtime is built from. CurrentThread is normalized to one
/// worker, MultiThread to a minimum of two, before either reaches the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedRuntimeConfig {
  pub target: ResolvedRuntimeTarget,
  pub flavor: RuntimeFlavor,
  pub worker_threads: usize,
  pub max_blocking_tasks: usize,
  /// Workers that may run futures and blocking closures at once; `None` means all of them.
  pub async_lanes: Option<usize>,
}

const fn compiled_target() -> ResolvedRuntimeTarget {
  // See build.rs: only the cargo TARGET distinguishes the two WASI targets.
  if cfg!(not(target_family = "wasm")) {
    ResolvedRuntimeTarget::Native
  } else if cfg!(rolldown_wasi_threads) {
    ResolvedRuntimeTarget::WasiThreads
  } else {
    ResolvedRuntimeTarget::Wasi
  }
}

/// Parse a raw `ROLLDOWN_RUNTIME` value; unknown / unset values keep
/// `default`, Rolldown's per-target flavor chosen in `resolve_runtime_config_for`.
fn resolve_runtime_flavor(raw: Option<&str>, default: RuntimeFlavor) -> RuntimeFlavor {
  match raw {
    Some("current" | "current-thread" | "single" | "single-thread") => RuntimeFlavor::CurrentThread,
    Some("multi" | "multi-thread") => RuntimeFlavor::MultiThread,
    _ => default,
  }
}

/// One worker per CPU this process can use. On Linux this is the smaller of the
/// affinity mask and the cgroup quota. File reads run on their own reader threads.
fn detected_native_parallelism() -> usize {
  std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

const MACOS_ASYNC_LANES: usize = 8;

/// How many workers run module tasks on native. On macOS, module tasks make the
/// resolver's `lstat` calls, and those contend in the kernel with the readers' `open`
/// calls. Eight lanes keep the reads, the scan's critical path, fast while the Rayon
/// stages still use every worker. Linux builds got slower with any cap. The reader
/// count does not change it. See internal-docs/async-runtime/design.md.
fn native_async_lanes(worker_threads: usize, is_macos: bool) -> Option<usize> {
  (is_macos && worker_threads > MACOS_ASYNC_LANES).then_some(MACOS_ASYNC_LANES)
}

/// Blocking closures may take every async lane but one, which stays free for futures.
/// Source reads do not use them: they run on the reader threads that
/// `ROLLDOWN_MAX_BLOCKING_THREADS` caps.
fn shared_blocking_tasks(
  flavor: RuntimeFlavor,
  worker_threads: usize,
  async_lanes: Option<usize>,
) -> usize {
  match flavor {
    RuntimeFlavor::CurrentThread => 1,
    RuntimeFlavor::MultiThread => {
      async_lanes.unwrap_or(worker_threads).min(worker_threads).saturating_sub(1).max(1)
    }
  }
}

/// The pure per-target resolution table. Parameterized on the compile-time
/// facts so every arm is unit-testable on any host; the process entry point
/// is [`resolved_runtime_config`].
fn resolve_runtime_config_for(
  target: ResolvedRuntimeTarget,
  env: &RuntimeEnv,
) -> ResolvedRuntimeConfig {
  let native = matches!(target, ResolvedRuntimeTarget::Native);
  let threads = matches!(target, ResolvedRuntimeTarget::WasiThreads);
  // Each artifact has one flavor except wasm32-wasip1-threads, where `ROLLDOWN_RUNTIME=single`
  // selects CurrentThread over the MultiThread default. Native is forced to MultiThread (no
  // host-driven timers back `watch()` on CurrentThread) and threadless wasm32-wasip1 to
  // CurrentThread (no threads), so an inherited `ROLLDOWN_RUNTIME` cannot reach `configure`.
  //
  // wasm32-wasip1-threads clamps `ROLLDOWN_WORKER_THREADS` to [2, 4], default 2: every thread
  // allocates through wasi-libc dlmalloc, whose global lock spins with `sched_yield`. On macOS,
  // 4 workers built faster than 2; 8 used 2.3x the CPU of 4 and were slower than 4. The default
  // 2 keeps CPU and memory low.
  // MultiThread is safe there only with napi's heap-sync workaround:
  // https://github.com/napi-rs/napi-rs/blob/main/cli/docs/wasi-heap-sync-design.md
  let default_flavor =
    if native || threads { RuntimeFlavor::MultiThread } else { RuntimeFlavor::CurrentThread };
  let flavor = if threads {
    resolve_runtime_flavor(env.runtime.as_deref(), default_flavor)
  } else {
    default_flavor
  };
  let requested_worker_threads = if threads {
    resolve_thread_count(env.worker_threads.clone(), 2, max_async_runtime_worker_threads().min(4))
  } else if native {
    // Deployments that size Rolldown with Tokio's variable keep working; a zero or
    // malformed `ROLLDOWN_WORKER_THREADS` falls through to it.
    let raw = env
      .worker_threads
      .clone()
      .filter(|value| parse_thread_count(value).is_some())
      .or_else(|| env.tokio_worker_threads.clone());
    resolve_thread_count(raw, detected_native_parallelism(), max_async_runtime_worker_threads())
  } else {
    // `ROLLDOWN_WORKER_THREADS` does not apply on threadless wasm, and the flavor
    // above is forced to CurrentThread there, so this value is never read.
    1
  };
  let worker_threads = match flavor {
    RuntimeFlavor::CurrentThread => 1,
    RuntimeFlavor::MultiThread => requested_worker_threads.max(2),
  };
  let async_lanes =
    if native { native_async_lanes(worker_threads, cfg!(target_os = "macos")) } else { None };
  let max_blocking_tasks = shared_blocking_tasks(flavor, worker_threads, async_lanes);
  ResolvedRuntimeConfig { target, flavor, worker_threads, max_blocking_tasks, async_lanes }
}

/// The per-process resolved runtime-config snapshot. lib.rs `init` forces it at module
/// load, when the WASI loader sizes its async work pool, so a later env change cannot make
/// the report diverge from the pool that already runs.
pub fn resolved_runtime_config() -> &'static ResolvedRuntimeConfig {
  static RESOLVED_RUNTIME_CONFIG: std::sync::OnceLock<ResolvedRuntimeConfig> =
    std::sync::OnceLock::new();
  RESOLVED_RUNTIME_CONFIG
    .get_or_init(|| resolve_runtime_config_for(compiled_target(), &RuntimeEnv::from_process()))
}

#[napi_derive::module_init]
fn install_async_runtime_backend() {
  // The same resolved snapshot `get_runtime_capabilities` reports from.
  let resolved = resolved_runtime_config();
  // Workers exit together at shutdown; see `collect_exiting_thread`.
  set_worker_exit_hook(crate::memory_reclaim::collect_exiting_thread);
  #[cfg(not(target_family = "wasm"))]
  rolldown_utils::futures::init_io_pool(crate::memory_reclaim::collect_exiting_thread);
  let options = RuntimeOptions {
    flavor: resolved.flavor,
    worker_threads: resolved.worker_threads,
    max_blocking_tasks: resolved.max_blocking_tasks,
    async_lanes: resolved.async_lanes,
    park_deadline: None,
    drain_linger: std::time::Duration::from_micros(napi_async_runtime::DEFAULT_DRAIN_LINGER_MICROS),
    // Linux keeps 15 bytes of a thread name; see internal-docs/async-runtime/implementation.md.
    thread_name_prefix: "rolldown-rt".to_string(),
  };
  install_exact(options).expect("Failed to configure the Rolldown async runtime");
}

/// Stop the real shared scheduler so the next N-API future submission is
/// rejected. Exported only by the dedicated async-runtime integration build.
#[cfg(all(feature = "runtime-submission-failure-test", not(target_family = "wasm")))]
#[napi(js_name = "__rolldownTestStopAsyncRuntime")]
pub fn stop_async_runtime_for_submission_failure_test() -> napi::Result<()> {
  napi_async_runtime::shutdown().map_err(|error| napi::Error::from_reason(error.to_string()))
}

/// Restart the scheduler after `__rolldownTestStopAsyncRuntime`.
#[cfg(all(feature = "runtime-submission-failure-test", not(target_family = "wasm")))]
#[napi(js_name = "__rolldownTestStartAsyncRuntime")]
pub fn start_async_runtime_for_submission_failure_test() -> napi::Result<()> {
  napi_async_runtime::start().map_err(|error| napi::Error::from_reason(error.to_string()))
}

/// What this binding is -- flavor, target -- and the capabilities that follow
/// from it. Frozen at binding load; never re-read from the environment.
// Independent capability flags on a napi object consumed from JS, not state to model.
#[expect(clippy::struct_excessive_bools)]
#[napi(object)]
pub struct BindingRuntimeCapabilities {
  /// The executor flavor in effect.
  pub flavor: BindingRuntimeFlavor,
  /// The compile target: 'native', 'wasi' (threadless `wasm32-wasip1`) or
  /// 'wasi-threads' (`wasm32-wasip1-threads`).
  #[napi(ts_type = "'native' | 'wasi' | 'wasi-threads'")]
  pub target: String,
  /// The binding is a WebAssembly/WASI artifact (`target !== 'native'`).
  pub wasi: bool,
  /// The scheduler spreads its work over several executor threads (`flavor
  /// === 'MultiThread'`). Native is always MultiThread; its data-parallel
  /// work runs on the executor's own Rayon pool, where spawned futures are
  /// polled. `false` only on threadless WASI and on threaded WASI under
  /// `ROLLDOWN_RUNTIME=single`.
  pub threads: bool,
  /// Dev mode is supported by this runtime: true on MultiThread, false on
  /// CurrentThread.
  pub dev_supported: bool,
  /// Watch mode is supported by this runtime: true on MultiThread, false on
  /// CurrentThread.
  pub watch_supported: bool,
}

#[napi]
/// Report the loaded binding's runtime capabilities.
pub fn get_runtime_capabilities() -> BindingRuntimeCapabilities {
  let resolved = resolved_runtime_config();
  let target = match resolved.target {
    ResolvedRuntimeTarget::Native => "native",
    ResolvedRuntimeTarget::Wasi => "wasi",
    ResolvedRuntimeTarget::WasiThreads => "wasi-threads",
  };
  let wasi = !matches!(resolved.target, ResolvedRuntimeTarget::Native);
  let flavor: BindingRuntimeFlavor = resolved.flavor.into();
  let threads = matches!(flavor, BindingRuntimeFlavor::MultiThread);
  BindingRuntimeCapabilities {
    flavor,
    target: target.to_string(),
    wasi,
    threads,
    dev_supported: threads,
    // The watch debounce sleeps on the MultiThread timer heap; CurrentThread
    // has no timer driver.
    watch_supported: threads,
  }
}

#[cfg(test)]
mod tests {
  use napi_async_runtime::max_async_runtime_worker_threads;

  use super::{
    ResolvedRuntimeTarget, RuntimeEnv, RuntimeFlavor, native_async_lanes,
    resolve_runtime_config_for,
  };

  fn env() -> RuntimeEnv {
    RuntimeEnv::default()
  }

  fn resolve(target: ResolvedRuntimeTarget, env: &RuntimeEnv) -> super::ResolvedRuntimeConfig {
    resolve_runtime_config_for(target, env)
  }

  #[test]
  fn native_async_lanes_cap_only_macos() {
    // macOS: eight lanes, only when that is below the pool size.
    assert_eq!(native_async_lanes(36, true), Some(8));
    assert_eq!(native_async_lanes(14, true), Some(8));
    assert_eq!(native_async_lanes(8, true), None);
    assert_eq!(native_async_lanes(4, true), None);
    // Elsewhere every worker runs module tasks.
    assert_eq!(native_async_lanes(32, false), None);
    assert_eq!(native_async_lanes(64, false), None);
  }

  #[test]
  fn shared_native_defaults_reserve_one_runnable_lane() {
    let resolved = resolve(ResolvedRuntimeTarget::Native, &env());
    assert_eq!(resolved.flavor, RuntimeFlavor::MultiThread);
    assert_eq!(
      resolved.worker_threads,
      super::detected_native_parallelism().min(max_async_runtime_worker_threads()).max(2)
    );
    let lanes = resolved.async_lanes.unwrap_or(resolved.worker_threads);
    assert!(lanes <= resolved.worker_threads);
    assert_eq!(
      resolved.max_blocking_tasks,
      lanes.saturating_sub(1).max(1),
      "blocking admission must preserve one runnable execution lane"
    );
  }

  #[test]
  fn native_macos_caps_lanes_only() {
    let resolved = resolve(
      ResolvedRuntimeTarget::Native,
      &RuntimeEnv { worker_threads: Some("16".to_string()), ..RuntimeEnv::default() },
    );
    let (lanes, blocking) = if cfg!(target_os = "macos") { (Some(8), 7) } else { (None, 15) };
    assert_eq!(
      (resolved.worker_threads, resolved.async_lanes, resolved.max_blocking_tasks),
      (16, lanes, blocking)
    );
    // The WASI artifacts never cap their lanes.
    let threaded = resolve(
      ResolvedRuntimeTarget::WasiThreads,
      &RuntimeEnv { worker_threads: Some("4".to_string()), ..RuntimeEnv::default() },
    );
    assert_eq!((threaded.worker_threads, threaded.async_lanes), (4, None));
  }

  #[test]
  fn shared_native_env_overrides_and_flavor_selection() {
    // The blocking default follows the RESOLVED worker count, then reserves
    // one lane: with workers overridden to 7 the blocking cap is 6.
    let resolved = resolve(
      ResolvedRuntimeTarget::Native,
      &RuntimeEnv { worker_threads: Some("7".to_string()), ..RuntimeEnv::default() },
    );
    assert_eq!((resolved.worker_threads, resolved.max_blocking_tasks), (7, 6));

    // Native runs MultiThread only: an inherited `ROLLDOWN_RUNTIME` is ignored.
    for raw in ["single", "current-thread", "multi", "turbo"] {
      let resolved = resolve(
        ResolvedRuntimeTarget::Native,
        &RuntimeEnv { runtime: Some(raw.to_string()), ..RuntimeEnv::default() },
      );
      assert_eq!(resolved.flavor, RuntimeFlavor::MultiThread, "ROLLDOWN_RUNTIME={raw}");
    }

    for (raw, expected) in [
      ("single", RuntimeFlavor::CurrentThread),
      ("single-thread", RuntimeFlavor::CurrentThread),
      ("current", RuntimeFlavor::CurrentThread),
      ("current-thread", RuntimeFlavor::CurrentThread),
      ("multi", RuntimeFlavor::MultiThread),
      ("multi-thread", RuntimeFlavor::MultiThread),
      // Unknown values keep the per-target default (MultiThread on wasm32-wasip1-threads).
      ("turbo", RuntimeFlavor::MultiThread),
    ] {
      let resolved = resolve(
        ResolvedRuntimeTarget::WasiThreads,
        &RuntimeEnv { runtime: Some(raw.to_string()), ..RuntimeEnv::default() },
      );
      assert_eq!(resolved.flavor, expected, "ROLLDOWN_RUNTIME={raw}");
    }
  }

  #[test]
  fn native_worker_threads_fall_back_to_tokio_worker_threads() {
    let workers = |rolldown: Option<&str>, tokio: Option<&str>| {
      resolve(
        ResolvedRuntimeTarget::Native,
        &RuntimeEnv {
          worker_threads: rolldown.map(str::to_string),
          tokio_worker_threads: tokio.map(str::to_string),
          ..RuntimeEnv::default()
        },
      )
      .worker_threads
    };
    assert_eq!(workers(None, Some("5")), 5);
    assert_eq!(workers(Some("3"), Some("5")), 3);
    for invalid in ["", "0", "-1", "1.5", "invalid"] {
      assert_eq!(workers(Some(invalid), Some("5")), 5, "ROLLDOWN_WORKER_THREADS={invalid:?}");
    }
    // The fallback is native-only: threaded wasm keeps its own default.
    let threaded = resolve(
      ResolvedRuntimeTarget::WasiThreads,
      &RuntimeEnv { tokio_worker_threads: Some("3".to_string()), ..RuntimeEnv::default() },
    );
    assert_eq!(threaded.worker_threads, 2);
  }

  #[test]
  fn shared_multi_thread_one_worker_override_reports_effective_two_worker_minimum() {
    let resolved = resolve(
      ResolvedRuntimeTarget::Native,
      &RuntimeEnv { worker_threads: Some("1".to_string()), ..RuntimeEnv::default() },
    );
    assert_eq!(resolved.flavor, RuntimeFlavor::MultiThread);
    assert_eq!(
      (resolved.worker_threads, resolved.max_blocking_tasks),
      (2, 1),
      "the resolved snapshot must match the physical pool the controller will create"
    );
  }

  #[test]
  fn shared_wasi_defaults_follow_each_artifact_thread_support() {
    // Threadless wasm32-wasip1 has one execution lane: CurrentThread.
    let threadless = resolve(ResolvedRuntimeTarget::Wasi, &env());
    assert_eq!(threadless.target, ResolvedRuntimeTarget::Wasi);
    assert_eq!(
      (threadless.flavor, threadless.worker_threads, threadless.max_blocking_tasks),
      (RuntimeFlavor::CurrentThread, 1, 1),
      "threadless wasm defaults to CurrentThread and reports its single lane"
    );

    // wasm32-wasip1-threads defaults to MultiThread with two workers; blocking
    // admission keeps one runnable lane.
    let threaded = resolve(ResolvedRuntimeTarget::WasiThreads, &env());
    assert_eq!(threaded.target, ResolvedRuntimeTarget::WasiThreads);
    assert_eq!(
      (threaded.flavor, threaded.worker_threads, threaded.max_blocking_tasks),
      (RuntimeFlavor::MultiThread, 2, 1),
      "threaded wasm defaults to MultiThread with two workers"
    );
  }

  #[test]
  fn wasi_single_runtime_env_selects_current_thread_on_both_targets() {
    // `ROLLDOWN_RUNTIME=single` is the opt-out on wasm32-wasip1-threads and keeps the
    // same one-lane shape on threadless wasm32-wasip1; a worker count is ignored.
    for target in [ResolvedRuntimeTarget::Wasi, ResolvedRuntimeTarget::WasiThreads] {
      for raw in ["single", "single-thread", "current", "current-thread"] {
        let single = resolve(
          target,
          &RuntimeEnv {
            runtime: Some(raw.to_string()),
            worker_threads: Some("9".to_string()),
            ..RuntimeEnv::default()
          },
        );
        assert_eq!(
          (single.flavor, single.worker_threads, single.max_blocking_tasks),
          (RuntimeFlavor::CurrentThread, 1, 1),
          "{target:?} ROLLDOWN_RUNTIME={raw}"
        );
      }
    }
  }

  #[test]
  fn threadless_wasi_normalizes_an_inherited_multi_thread_request() {
    // `ROLLDOWN_WORKER_THREADS` does not apply on threadless wasm, and an inherited
    // `ROLLDOWN_RUNTIME=multi` must be normalized before module init: threadless
    // wasm32-wasip1 `configure` would reject it and panic while loading the addon.
    let overridden = resolve(
      ResolvedRuntimeTarget::Wasi,
      &RuntimeEnv {
        runtime: Some("multi".to_string()),
        worker_threads: Some("9".to_string()),
        tokio_worker_threads: None,
      },
    );
    assert_eq!(overridden.flavor, RuntimeFlavor::CurrentThread);
    assert_eq!(overridden.worker_threads, 1);
    assert_eq!(overridden.max_blocking_tasks, 1);
  }

  #[test]
  fn threaded_wasi_runs_multi_thread_by_default_within_two_to_four_workers() {
    // `ROLLDOWN_RUNTIME` unset, `multi`, or unknown all give the MultiThread default.
    for runtime in [None, Some("multi"), Some("multi-thread"), Some("turbo")] {
      let resolve_threads = |worker_threads: Option<&str>| {
        resolve(
          ResolvedRuntimeTarget::WasiThreads,
          &RuntimeEnv {
            runtime: runtime.map(str::to_string),
            worker_threads: worker_threads.map(str::to_string),
            tokio_worker_threads: None,
          },
        )
      };

      // Clamped to the 4-worker ceiling; blocking admission keeps one runnable lane.
      let wide = resolve_threads(Some("9"));
      assert_eq!(wide.target, ResolvedRuntimeTarget::WasiThreads);
      assert_eq!(wide.flavor, RuntimeFlavor::MultiThread, "ROLLDOWN_RUNTIME={runtime:?}");
      assert_eq!((wide.worker_threads, wide.max_blocking_tasks), (4, 3));

      // Unset defaults to two workers, the MultiThread minimum.
      let unset = resolve_threads(None);
      assert_eq!(
        (unset.flavor, unset.worker_threads, unset.max_blocking_tasks),
        (RuntimeFlavor::MultiThread, 2, 1),
        "ROLLDOWN_RUNTIME={runtime:?}"
      );

      // Values inside the range pass through; below it rises to the minimum.
      assert_eq!(resolve_threads(Some("3")).worker_threads, 3);
      assert_eq!(resolve_threads(Some("1")).worker_threads, 2);
    }
  }
}
