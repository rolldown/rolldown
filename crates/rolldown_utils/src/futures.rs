use futures::Future;

// These forward to the runtime unchanged. `spawn` and `try_spawn` below stay
// wrappers only because they take one generic parameter (`<F>`) where the
// runtime's take two (`<F, T>`).
// See internal-docs/async-runtime/implementation.md, "Rust core: facades, module loader, Rayon".
pub use crate::async_runtime::{
  JoinError, JoinHandle, RuntimeConfigError as SpawnError, block_on, spawn_blocking,
  spawn_detached, try_spawn_blocking,
};

/// Submit a fire-and-forget future without consuming it when no executor is
/// reachable; `Err` hands the future back so the caller decides its fate.
///
/// `Ok` means the future was handed to an executor, not that it will run: the
/// scheduler checks admission, so a closed scheduler returns `Err`.
pub use crate::async_runtime::try_spawn_detached;

#[inline]
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  crate::async_runtime::spawn(future)
}

#[inline]
pub fn try_spawn<F>(future: F) -> Result<JoinHandle<F::Output>, (SpawnError, F)>
where
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  crate::async_runtime::try_spawn(future)
}

/// Whether Rolldown starts its own offload threads with `std::thread::spawn`,
/// such as the scan stage's sourcemap drainer.
///
/// False on every wasm artifact, where that work runs inline. Threadless
/// `wasm32-wasip1` cannot spawn a thread at all. `wasm32-wasip1-threads` can,
/// but each spawn takes a Worker from the loader's pool or starts one more,
/// and the gain of a drainer there is not measured, so that build runs inline
/// too. A property of the target, never of the selected scheduler flavor.
#[inline]
pub const fn can_spawn_os_threads() -> bool {
  cfg!(not(target_family = "wasm"))
}

#[cfg(not(target_family = "wasm"))]
mod io_pool {
  use std::{
    num::NonZeroUsize,
    sync::{
      Arc, LazyLock, OnceLock,
      atomic::{AtomicBool, AtomicUsize, Ordering},
      mpsc,
    },
    time::Instant,
  };

  const MACOS_DEFAULT_IO_SHARDS: usize = 4;
  const MIN_SCALED_IO_SHARDS: usize = 4;
  const MAX_SCALED_IO_SHARDS: usize = 32;

  type ReadJob = Box<dyn FnOnce() + Send>;
  type WorkerSlot = OnceLock<Option<Worker>>;

  struct Worker {
    sender: mpsc::Sender<ReadJob>,
    visit_pending: Arc<AtomicBool>,
  }

  // The queue can drop a visit without running it when its reader exits.
  struct PendingVisit(Arc<AtomicBool>);

  impl Drop for PendingVisit {
    fn drop(&mut self) {
      self.0.store(false, Ordering::Release);
    }
  }

  pub(super) fn resolve_io_shards(
    env_override: Option<&str>,
    available_parallelism: usize,
    is_macos: bool,
  ) -> usize {
    if let Some(parsed) =
      env_override.and_then(|v| v.parse::<NonZeroUsize>().ok()).map(NonZeroUsize::get)
    {
      return parsed;
    }
    // macOS XNU/APFS hits vnode and namecache lock contention past ~4 concurrent reader threads,
    // whereas Linux VFS (lockless RCU dcache walk) scales well with available CPU parallelism.
    if is_macos {
      MACOS_DEFAULT_IO_SHARDS
    } else {
      available_parallelism.clamp(MIN_SCALED_IO_SHARDS, MAX_SCALED_IO_SHARDS)
    }
  }

  pub(super) fn reader_count() -> usize {
    WORKERS.len()
  }

  fn configured_io_shards() -> usize {
    let env_val = std::env::var("ROLLDOWN_MAX_BLOCKING_THREADS").ok();
    let available =
      std::thread::available_parallelism().map_or(MIN_SCALED_IO_SHARDS, NonZeroUsize::get);
    resolve_io_shards(env_val.as_deref(), available, cfg!(target_os = "macos"))
  }

  static NEXT: AtomicUsize = AtomicUsize::new(0);
  static WORKERS: LazyLock<Box<[WorkerSlot]>> = LazyLock::new(|| {
    (0..configured_io_shards()).map(|_| OnceLock::new()).collect::<Vec<_>>().into_boxed_slice()
  });

  fn worker_sender(slot: usize) -> Option<&'static mpsc::Sender<ReadJob>> {
    WORKERS[slot]
      .get_or_init(|| {
        let (tx, rx) = mpsc::channel::<ReadJob>();
        std::thread::Builder::new()
          .name(format!("rolldown-io-{slot}"))
          .spawn(move || {
            for read in rx {
              read();
            }
          })
          .ok()
          .map(|_| Worker { sender: tx, visit_pending: Arc::default() })
      })
      .as_ref()
      .map(|worker| &worker.sender)
  }

  pub(super) fn submit(read: ReadJob) {
    let slots = WORKERS.len();
    let idx = NEXT.fetch_add(1, Ordering::Relaxed) % slots;
    if let Some(tx) = worker_sender(idx) {
      if let Err(err) = tx.send(read) {
        (err.0)();
      }
    } else {
      read();
    }
  }

  /// Run on each existing reader and wait for completion until a shared deadline.
  /// Returns false if a reader missed this round. A blocked reader keeps at most one queued visit.
  /// See internal-docs/memory-reclaim/implementation.md.
  pub fn visit_io_workers(visit: fn(), deadline: Instant) -> bool {
    LazyLock::get(&WORKERS).is_none_or(|slots| visit_workers(slots, visit, deadline))
  }

  fn visit_workers(slots: &[WorkerSlot], visit: fn(), deadline: Instant) -> bool {
    // Reserve one acknowledgment per slot on the caller before readers release their pages.
    let (done, completed) = mpsc::sync_channel(slots.len().max(1));
    let mut sent = 0;
    let mut all_reached = true;
    for worker in slots.iter().filter_map(|slot| slot.get()?.as_ref()) {
      if worker.visit_pending.swap(true, Ordering::AcqRel) {
        all_reached = false;
        continue;
      }
      let pending = PendingVisit(Arc::clone(&worker.visit_pending));
      let done = done.clone();
      let job = Box::new(move || {
        if Instant::now() >= deadline {
          return;
        }
        visit();
        drop(pending);
        let _ = done.send(());
      });
      if worker.sender.send(job).is_ok() {
        sent += 1;
      }
    }
    drop(done);
    for _ in 0..sent {
      if completed.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_err() {
        return false;
      }
    }
    all_reached
  }

  #[cfg(test)]
  mod tests {
    use std::{
      sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
      },
      thread,
      time::{Duration, Instant},
    };

    use super::{Worker, WorkerSlot, resolve_io_shards, visit_workers};

    fn reader() -> (WorkerSlot, mpsc::Receiver<super::ReadJob>) {
      let (sender, jobs) = mpsc::channel();
      (WorkerSlot::from(Some(Worker { sender, visit_pending: Arc::default() })), jobs)
    }

    #[test]
    fn visits_each_started_reader_without_starting_another() {
      static VISITS: AtomicUsize = AtomicUsize::new(0);
      VISITS.store(0, Ordering::Relaxed);
      let (first, first_jobs) = reader();
      let (second, second_jobs) = reader();
      let (stopped, stopped_jobs) = reader();
      drop(stopped_jobs);
      let workers = [first, second, WorkerSlot::new(), WorkerSlot::from(None), stopped];
      thread::scope(|scope| {
        for jobs in [first_jobs, second_jobs] {
          scope.spawn(move || jobs.recv_timeout(Duration::from_secs(5)).unwrap()());
        }
        let visit = || {
          VISITS.fetch_add(1, Ordering::Relaxed);
        };
        assert!(visit_workers(&workers, visit, Instant::now() + Duration::from_secs(5)));
        assert_eq!(VISITS.load(Ordering::Relaxed), 2);
        assert!(workers[2].get().is_none());
      });
    }

    #[test]
    fn a_blocked_reader_skips_expired_visits_and_accepts_a_retry() {
      let (worker, jobs) = reader();
      let workers = [worker];
      let expired_visit = || panic!("ran a visit after its deadline");
      assert!(!visit_workers(&workers, expired_visit, Instant::now() + Duration::from_millis(10)));
      assert!(!visit_workers(&workers, expired_visit, Instant::now() + Duration::from_secs(5)));
      jobs.try_recv().unwrap()();
      assert!(matches!(jobs.try_recv(), Err(mpsc::TryRecvError::Empty)));

      thread::scope(|scope| {
        scope.spawn(move || jobs.recv_timeout(Duration::from_secs(5)).unwrap()());
        assert!(visit_workers(&workers, || {}, Instant::now() + Duration::from_secs(5)));
      });
    }

    #[test]
    fn a_reader_exiting_with_a_queued_visit_does_not_block_later_rounds() {
      let (worker, jobs) = reader();
      let workers = [worker];
      let visit = || panic!("the stopped reader cannot run its queued visit");
      assert!(!visit_workers(&workers, visit, Instant::now() + Duration::from_millis(10)));
      drop(jobs);
      assert!(visit_workers(&workers, visit, Instant::now() + Duration::from_secs(5)));
    }

    #[test]
    fn macos_defaults_to_four_shards() {
      assert_eq!(resolve_io_shards(None, 14, true), 4);
      assert_eq!(resolve_io_shards(None, 36, true), 4);
      assert_eq!(resolve_io_shards(None, 2, true), 4);
    }

    #[test]
    fn non_macos_scales_with_available_parallelism() {
      assert_eq!(resolve_io_shards(None, 2, false), 4);
      assert_eq!(resolve_io_shards(None, 8, false), 8);
      assert_eq!(resolve_io_shards(None, 16, false), 16);
      assert_eq!(resolve_io_shards(None, 64, false), 32);
    }

    #[test]
    fn respects_env_override() {
      assert_eq!(resolve_io_shards(Some("12"), 36, true), 12);
      assert_eq!(resolve_io_shards(Some("1"), 16, false), 1);
      assert_eq!(resolve_io_shards(Some("0"), 16, false), 16);
      assert_eq!(resolve_io_shards(Some("invalid"), 8, true), 4);
    }
  }
}

#[cfg(not(target_family = "wasm"))]
pub use io_pool::visit_io_workers;

/// How many native reader threads `read_on_io_pool` may use.
#[cfg(not(target_family = "wasm"))]
pub fn io_reader_count() -> usize {
  io_pool::reader_count()
}

/// Read on the platform-sized native I/O pool and resume the waiting module task on completion.
/// See internal-docs/fs-and-io-scaling/implementation.md.
#[cfg(not(target_family = "wasm"))]
pub async fn read_on_io_pool<F, R>(f: F) -> R
where
  F: FnOnce() -> R + Send + 'static,
  R: Send + 'static,
{
  let (tx, rx) = futures::channel::oneshot::channel();
  io_pool::submit(Box::new(move || {
    let _ = tx.send(f());
  }));
  rx.await.expect("rolldown-io worker panicked while reading file")
}
