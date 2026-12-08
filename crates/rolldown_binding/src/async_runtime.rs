use napi_async_runtime::{
  BindingRuntimeFlavor, RuntimeOptions, install_exact, set_worker_exit_hook,
};
use napi_derive::napi;
use rolldown_utils::runtime_config::{
  ResolvedRuntimeConfig, ResolvedRuntimeTarget, RuntimeEnv, resolve_runtime_config_for,
};

// The backend and the CurrentThread host exports are napi-async-runtime's; see
// internal-docs/async-runtime/implementation.md, "Backend adapter".

/// Called from the main thread's `process` `exit` event. The native runtime then skips its
/// shutdown at environment teardown and leaves its workers parked for the process exit to end.
#[napi]
pub fn mark_process_exiting() {
  napi_async_runtime::mark_process_exiting();
}

// See internal-docs/async-runtime/implementation.md, "Configuration".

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

/// The per-process resolved runtime-config snapshot. lib.rs `init` forces it at module
/// load, when the WASI loader sizes its async work pool, so a later env change cannot make
/// the report diverge from the pool that already runs.
pub fn resolved_runtime_config() -> &'static ResolvedRuntimeConfig {
  static RESOLVED_RUNTIME_CONFIG: std::sync::OnceLock<ResolvedRuntimeConfig> =
    std::sync::OnceLock::new();
  RESOLVED_RUNTIME_CONFIG
    .get_or_init(|| resolve_runtime_config_for(compiled_target(), &RuntimeEnv::from_process()))
}

pub(crate) fn install_async_runtime_backend() {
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
    // Linux keeps 15 bytes of a thread name; see internal-docs/async-runtime/implementation.md.
    thread_name_prefix: "rolldown-rt".to_string(),
    ..Default::default()
  };
  install_exact(options).expect("Failed to configure the Rolldown async runtime");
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
