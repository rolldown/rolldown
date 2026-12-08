use napi_async_runtime::{
  RuntimeFlavor, max_async_runtime_worker_threads, parse_thread_count, resolve_thread_count,
};

// The binding's runtime configuration table; the binding picks the target and installs the
// result. See internal-docs/async-runtime/implementation.md, "Configuration".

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
  pub fn from_process() -> Self {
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

const MACOS_ASYNC_LANES: usize = 6;

/// How many workers run futures and blocking closures on native; Rayon work still uses
/// every worker. Only macOS caps. Why 6: internal-docs/async-runtime/design.md, "Sizing".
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
/// facts so every arm is unit-testable on any host.
pub fn resolve_runtime_config_for(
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
    // macOS: six lanes, only when that is below the pool size.
    assert_eq!(native_async_lanes(36, true), Some(6));
    assert_eq!(native_async_lanes(14, true), Some(6));
    assert_eq!(native_async_lanes(8, true), Some(6));
    assert_eq!(native_async_lanes(7, true), Some(6));
    assert_eq!(native_async_lanes(6, true), None);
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
    for workers in [16, 7] {
      let resolved = resolve(
        ResolvedRuntimeTarget::Native,
        &RuntimeEnv { worker_threads: Some(workers.to_string()), ..RuntimeEnv::default() },
      );
      let (lanes, blocking) =
        if cfg!(target_os = "macos") { (Some(6), 5) } else { (None, workers - 1) };
      assert_eq!(
        (resolved.worker_threads, resolved.async_lanes, resolved.max_blocking_tasks),
        (workers, lanes, blocking),
        "workers = {workers}"
      );
    }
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
    // one lane: with workers overridden to 5 the blocking cap is 4.
    let resolved = resolve(
      ResolvedRuntimeTarget::Native,
      &RuntimeEnv { worker_threads: Some("5".to_string()), ..RuntimeEnv::default() },
    );
    assert_eq!((resolved.worker_threads, resolved.max_blocking_tasks), (5, 4));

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
