// See internal-docs/memory-reclaim/implementation.md.
#[cfg(use_mimalloc)]
mod imp {
  use std::{
    cell::Cell,
    convert::Infallible,
    sync::{
      Condvar, LazyLock, Mutex, Once, OnceLock, PoisonError,
      atomic::{AtomicBool, AtomicU64, Ordering},
      mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
  };

  use std::ffi::{c_int, c_void};

  use napi::{
    Env, Status,
    threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode},
  };

  const DEFAULT_DELAY: Duration = Duration::from_millis(500);
  /// A thread that stays busy past this is skipped and retried later.
  const THREAD_DEADLINE: Duration = Duration::from_millis(100);
  /// A round that misses a thread runs again after 1, 2, 4 and 8 s.
  const RETRIES: u32 = 4;

  unsafe extern "C" {
    fn mi_theap_get_default() -> *mut c_void;
    fn mi_theap_quiescent_abandon(theap: *mut c_void);
    fn mi_arenas_purge();
    fn mi_collect(force: bool);
    fn mi_version() -> c_int;
    #[cfg(any(windows, target_os = "linux"))]
    fn mi_option_set_default(option: c_int, value: std::ffi::c_long);
  }

  /// The mimalloc whose `mimalloc.h` the declarations above and the option numbers below match.
  /// Debug builds, which CI tests with, stop on any other version, so an update checks them again.
  const CHECKED_MIMALLOC: c_int = 30702;

  struct Reclaimer {
    lock: Mutex<()>,
    notified: Condvar,
    delay: Duration,
  }

  static RECLAIMER: OnceLock<Reclaimer> = OnceLock::new();
  /// Set by `notify`, cleared by the reclaim thread before it checks `LAST_NOTIFIED`.
  static NOTIFIED: AtomicBool = AtomicBool::new(false);
  /// When `notify` last ran, in nanoseconds since `START`.
  static LAST_NOTIFIED: AtomicU64 = AtomicU64::new(0);
  static START: LazyLock<Instant> = LazyLock::new(Instant::now);

  fn now() -> u64 {
    u64::try_from(START.elapsed().as_nanos()).unwrap_or(u64::MAX)
  }

  /// One per JS thread that created a bundler, a watcher or a dev engine.
  static JS_THREADS: Mutex<Vec<ThreadsafeFunction<(), (), (), Status, false, true>>> =
    Mutex::new(Vec::new());

  thread_local! {
    static JS_THREAD_REGISTERED: Cell<bool> = const { Cell::new(false) };
  }

  unsafe extern "C" fn collect_on_js_thread(
    _env: napi::sys::napi_env,
    _info: napi::sys::napi_callback_info,
  ) -> napi::sys::napi_value {
    release_thread_pages();
    purge_arenas();
    std::ptr::null_mut()
  }

  pub fn register_js_thread(env: &Env) {
    if RECLAIMER.get().is_none() || JS_THREAD_REGISTERED.get() {
      return;
    }
    JS_THREAD_REGISTERED.set(true);
    if let Ok(callback) = env
      .create_function::<(), ()>("rolldownMemoryReclaim", collect_on_js_thread)
      .and_then(|function| {
        function.build_threadsafe_function().callee_handled::<false>().weak::<true>().build()
      })
    {
      JS_THREADS.lock().unwrap_or_else(PoisonError::into_inner).push(callback);
    }
  }

  pub fn init() {
    // SAFETY: plain call with no arguments.
    let version = unsafe { mi_version() };
    debug_assert_eq!(
      version, CHECKED_MIMALLOC,
      "mimalloc changed, check the declarations and option numbers in memory_reclaim.rs"
    );
    if version < 30600 {
      return;
    }
    let delay = match std::env::var("ROLLDOWN_MEMORY_RECLAIM_DELAY").as_deref() {
      Ok("off") => return,
      Ok(value) => value.parse().map_or(DEFAULT_DELAY, Duration::from_millis),
      Err(_) => DEFAULT_DELAY,
    };
    #[cfg(any(windows, target_os = "linux"))]
    set_allocator_options(version);
    let _ = RECLAIMER.set(Reclaimer { lock: Mutex::new(()), notified: Condvar::new(), delay });
    rolldown::set_memory_released_hook(notify);
  }

  #[cfg(any(windows, target_os = "linux"))]
  fn set_allocator_options(version: c_int) {
    // The option numbers in the Rust bindings are the 2.x ones, which do not match 3.x, so these
    // come from `mimalloc.h`.
    #[cfg(windows)]
    const PAGE_COMMIT_ON_DEMAND: c_int = 40;
    #[cfg(target_os = "linux")]
    const ARENA_PURGE_MIN_SIZE: c_int = 44;
    if version != CHECKED_MIMALLOC {
      return;
    }
    // A default does not replace a value set through a `MIMALLOC_*` environment variable.
    // SAFETY: plain calls with option numbers from `mimalloc.h`.
    unsafe {
      // Windows charges commit for every page a thread claims, even untouched ones.
      #[cfg(windows)]
      mi_option_set_default(PAGE_COMMIT_ON_DEMAND, 1);
      // With transparent huge pages, mimalloc purges in 2 MiB units, which skips most ranges.
      #[cfg(target_os = "linux")]
      mi_option_set_default(ARENA_PURGE_MIN_SIZE, 64);
    }
  }

  pub fn notify() {
    static SPAWN: Once = Once::new();
    let Some(reclaimer) = RECLAIMER.get() else {
      return;
    };
    LAST_NOTIFIED.store(now(), Ordering::SeqCst);
    // One GC can finalize thousands of wrappers. Only the first notification since the reclaim
    // thread cleared the flag takes the lock.
    if NOTIFIED.swap(true, Ordering::SeqCst) {
      return;
    }
    SPAWN.call_once(|| {
      // Without the thread memory is only reclaimed later, so a failure here is not fatal.
      let _ = std::thread::Builder::new().name("rolldown-reclaim".to_string()).spawn(|| {
        let reclaimer = RECLAIMER.get().expect("set before the thread starts");
        loop {
          wait_for_notification(reclaimer);
          for retry in 0..=RETRIES {
            let backoff =
              if retry == 0 { Duration::ZERO } else { Duration::from_secs(1 << (retry - 1)) };
            wait_until_quiet(reclaimer, reclaimer.delay + backoff);
            if reclaim() {
              break;
            }
          }
        }
      });
    });
    let _lock = reclaimer.lock.lock().unwrap_or_else(PoisonError::into_inner);
    reclaimer.notified.notify_one();
  }

  fn wait_for_notification(reclaimer: &Reclaimer) {
    let lock = reclaimer.lock.lock().unwrap_or_else(PoisonError::into_inner);
    let _lock = reclaimer
      .notified
      .wait_while(lock, |()| !NOTIFIED.load(Ordering::Acquire))
      .unwrap_or_else(PoisonError::into_inner);
  }

  /// Returns once nothing notified for `quiet` and no build runs. Builds that run back to back
  /// never leave a quiet window, so memory drops only after the last one.
  fn wait_until_quiet(reclaimer: &Reclaimer, quiet: Duration) {
    loop {
      // Cleared before the time is read, so a notification after the read is seen below. SeqCst
      // keeps this order, since the flag and the time are different atomics.
      NOTIFIED.store(false, Ordering::SeqCst);
      let since = Duration::from_nanos(now().saturating_sub(LAST_NOTIFIED.load(Ordering::SeqCst)));
      let left = quiet.saturating_sub(since);
      if !left.is_zero() {
        std::thread::sleep(left);
      } else if rolldown::has_active_build() {
        // The last build to end notifies.
        wait_for_notification(reclaimer);
      } else if !NOTIFIED.load(Ordering::SeqCst) {
        return;
      }
    }
  }

  fn reclaim() -> bool {
    let workers_reached = reclaim_runtime_workers(THREAD_DEADLINE);
    // Native file readers live between builds until they idle out.
    let readers_reached = rolldown_utils::futures::visit_io_workers(
      release_thread_pages,
      Instant::now() + THREAD_DEADLINE,
    );
    purge_arenas();
    // mimalloc skips a purge while another thread purges. Each JS thread purges its own pages, so it
    // is called only after this purge ends.
    JS_THREADS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .retain(|callback| callback.call((), ThreadsafeFunctionCallMode::NonBlocking) == Status::Ok);
    workers_reached && readers_reached
  }

  fn purge_arenas() {
    // SAFETY: mimalloc allows this from any thread.
    unsafe { mi_arenas_purge() };
  }

  fn release_thread_pages() {
    // SAFETY: called on the owner thread, outside any other mimalloc call.
    unsafe { mi_theap_quiescent_abandon(mi_theap_get_default()) };
  }

  /// Runs on a runtime worker or a native reader right before it exits. At thread exit mimalloc
  /// collects the thread's pages again while it holds a lock every thread shares, so workers that
  /// exit together would collect one at a time. Collecting here first leaves that locked step
  /// little to do.
  pub fn collect_exiting_thread() {
    // SAFETY: called on the owner thread, outside any other mimalloc call.
    unsafe { mi_collect(false) };
  }

  /// The runtime polls its tasks on its own Rayon pool, so a broadcast from a task reaches every
  /// worker. A broadcast from this thread would go to the global pool instead and create it.
  fn reclaim_runtime_workers(deadline: Duration) -> bool {
    let (pending, all_settled) = mpsc::channel::<Infallible>();
    let broadcast = async move {
      rayon::spawn_broadcast(move |_| {
        let _pending = &pending;
        release_thread_pages();
      });
    };
    // A stopped runtime has no worker left to settle.
    drop(rolldown_utils::futures::try_spawn_detached(broadcast));
    // The last worker drops the sender.
    all_settled.recv_timeout(deadline) == Err(RecvTimeoutError::Disconnected)
  }
}

#[cfg(use_mimalloc)]
pub use imp::{collect_exiting_thread, init, notify, register_js_thread};

#[cfg(not(use_mimalloc))]
pub fn collect_exiting_thread() {}

#[cfg(not(use_mimalloc))]
pub fn notify() {}

#[cfg(not(use_mimalloc))]
pub fn register_js_thread(_env: &napi::Env) {}

#[cfg(all(not(target_family = "wasm"), not(use_mimalloc)))]
pub fn init() {}
