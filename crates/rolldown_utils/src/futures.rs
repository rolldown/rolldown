use futures::Future;

// These forward to the runtime unchanged. `spawn` and `try_spawn` below stay
// wrappers only because they take one generic parameter (`<F>`) where the
// runtime's take two (`<F, T>`).
// See internal-docs/async-runtime/implementation.md, "Rust core: facades, module loader, Rayon".
pub use crate::async_runtime::{
  JoinError, JoinHandle, RuntimeConfigError as SpawnError, spawn_blocking, spawn_detached,
  try_spawn_blocking,
};

#[track_caller]
pub fn block_on<F: Future>(future: F) -> F::Output {
  crate::js_thread::assert_may_block("`block_on`");
  crate::async_runtime::block_on(future)
}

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
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
      Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError,
      atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence},
      mpsc,
    },
    thread,
    time::{Duration, Instant},
  };

  use crossbeam_deque::{Injector, Steal};

  pub(super) type ReadJob = Box<dyn FnOnce() + Send>;

  const MAX_START_READERS: usize = 4;
  const MIN_MAX_READERS: usize = 4;
  const MAX_MAX_READERS: usize = 32;
  // APFS hits vnode and namecache lock contention past about 4 readers. Reads that wait on those
  // locks look slow, so growth past 4 fed itself when several builds ran at once.
  const MACOS_MAX_READERS: usize = 4;
  // A read from a warm page cache takes 20 to 130 us. One slow read can be a stall (a kernel lock,
  // preemption), so a reader asks for more readers only after `SLOW_STREAK` slow reads in a row.
  const SLOW_READ: Duration = Duration::from_micros(250);
  const SLOW_STREAK: u32 = 3;
  // Every reader busy this long with nothing taken: the reads may never return.
  const STUCK_READ: Duration = Duration::from_millis(10);
  const IDLE_EXIT: Duration = Duration::from_secs(10);

  static POOL: LazyLock<Arc<Pool>> = LazyLock::new(|| {
    let env_max = std::env::var("ROLLDOWN_MAX_BLOCKING_THREADS").ok();
    let cores = thread::available_parallelism().map_or(MIN_MAX_READERS, NonZeroUsize::get);
    let (start, max) = reader_limits(env_max.as_deref(), cores, cfg!(target_os = "macos"));
    let limits = Limits {
      start,
      max,
      slow: SLOW_READ,
      streak: SLOW_STREAK,
      stuck: STUCK_READ,
      idle: IDLE_EXIT,
    };
    Arc::new(Pool::new(limits, run_exit_hook))
  });
  static EXIT_HOOK: OnceLock<fn()> = OnceLock::new();

  /// `(start, max)`: `min(4, cores / 2)` readers to start, at least 1 and at most `max`. Slow reads
  /// add more up to `max`: 4 on macOS, `clamp(cores, 4, 32)` elsewhere, or
  /// `ROLLDOWN_MAX_BLOCKING_THREADS`.
  fn reader_limits(env_max: Option<&str>, cores: usize, macos: bool) -> (usize, usize) {
    let max = env_max.and_then(|v| v.parse::<NonZeroUsize>().ok()).map_or_else(
      || if macos { MACOS_MAX_READERS } else { cores.clamp(MIN_MAX_READERS, MAX_MAX_READERS) },
      NonZeroUsize::get,
    );
    ((cores / 2).clamp(1, MAX_START_READERS).min(max), max)
  }

  /// A panicking read drops its result sender, which fails the waiting task.
  fn run(read: ReadJob) {
    let _ = catch_unwind(AssertUnwindSafe(read));
  }

  pub(super) fn submit(read: ReadJob) {
    POOL.submit(read);
  }

  /// Reads `ROLLDOWN_MAX_BLOCKING_THREADS` now, so later changes have no effect, and sets the hook
  /// that runs on a native reader right before it exits after `IDLE_EXIT` without work. Starts no
  /// reader.
  pub fn init_io_pool(exit_hook: fn()) {
    let _ = EXIT_HOOK.set(exit_hook);
    LazyLock::force(&POOL);
  }

  fn run_exit_hook() {
    if let Some(hook) = EXIT_HOOK.get() {
      hook();
    }
  }

  /// Run on each live reader and wait for completion until a shared deadline.
  /// Returns false if a reader missed this round. A busy reader keeps at most one pending visit.
  /// See internal-docs/memory-reclaim/implementation.md.
  pub fn visit_io_workers(visit: fn(), deadline: Instant) -> bool {
    LazyLock::get(&POOL).is_none_or(|pool| pool.visit(visit, deadline))
  }

  #[derive(Clone, Copy)]
  struct Limits {
    start: usize,
    max: usize,
    slow: Duration,
    streak: u32,
    stuck: Duration,
    idle: Duration,
  }

  // One queue for every reader, so a stuck read holds back only its own reader. Submits and takes
  // touch only atomics; the lock guards sleeping, waking, starting and exiting readers.
  // Known gap: if every reader hangs and no submit follows, the queued reads wait for one to
  // return. See internal-docs/fs-and-io-scaling/implementation.md.
  struct Pool {
    limits: Limits,
    on_exit: fn(),
    jobs: Injector<ReadJob>,
    /// Readers woken or started that have not looked at `jobs` yet.
    searching: AtomicUsize,
    /// Readers on the `idle` stack.
    sleeping: AtomicUsize,
    /// Copies of `readers.len()` and `limit`, written under the lock.
    live: AtomicUsize,
    limit: AtomicUsize,
    /// Nanoseconds after `epoch` of the last take.
    last_take: AtomicU64,
    epoch: Instant,
    state: Mutex<State>,
    /// Test hook: this many reader starts fail before a thread is spawned.
    #[cfg(test)]
    fail_starts: AtomicUsize,
  }

  struct State {
    readers: Vec<Reader>,
    /// Sleeping readers; the last one ran most recently.
    idle: Vec<u64>,
    /// Readers started so far.
    #[cfg(test)]
    started: u64,
  }

  struct Reader {
    id: u64,
    /// Set by the reader itself before it can sleep.
    thread: Option<thread::Thread>,
    notified: bool,
    visit: Option<Visit>,
    /// Whether `visit` holds one, so a busy reader takes the lock only for its own visit.
    pending: Arc<AtomicBool>,
  }

  impl Reader {
    fn take_visit(&mut self) -> Option<Visit> {
      self.pending.store(false, Ordering::Relaxed);
      self.visit.take()
    }
  }

  struct Visit {
    run: fn(),
    deadline: Instant,
    done: mpsc::SyncSender<()>,
  }

  impl Visit {
    fn serve(self) {
      if Instant::now() < self.deadline && catch_unwind(self.run).is_ok() {
        let _ = self.done.try_send(());
      }
    }
  }

  enum Wake {
    Notify(thread::Thread),
    Spawn(u64),
  }

  /// Why a reader is woken or started.
  #[derive(Clone, Copy, PartialEq, Eq)]
  enum Cause {
    /// Jobs are queued.
    Jobs,
    /// A submit queued a job. It may also add a reader when every reader looks stuck.
    Submit,
    /// A reader saw `limits.streak` slow reads in a row: raise the limit first.
    SlowReads,
  }

  impl State {
    fn reader(&mut self, id: u64) -> &mut Reader {
      self.readers.iter_mut().find(|reader| reader.id == id).expect("a live reader is registered")
    }
  }

  impl Pool {
    fn new(limits: Limits, on_exit: fn()) -> Self {
      Self {
        limits,
        on_exit,
        jobs: Injector::new(),
        searching: AtomicUsize::new(0),
        sleeping: AtomicUsize::new(0),
        live: AtomicUsize::new(0),
        limit: AtomicUsize::new(limits.start),
        last_take: AtomicU64::new(0),
        epoch: Instant::now(),
        state: Mutex::new(State {
          readers: Vec::new(),
          idle: Vec::new(),
          #[cfg(test)]
          started: 0,
        }),
        #[cfg(test)]
        fail_starts: AtomicUsize::new(0),
      }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
      self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> u64 {
      u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Every reader busy and none took a job for `stuck`: they may all wait on reads that never
    /// return.
    fn all_stuck(&self) -> bool {
      self.limit.load(Ordering::SeqCst) < self.limits.max
        && self.now().saturating_sub(self.last_take.load(Ordering::Relaxed))
          > u64::try_from(self.limits.stuck.as_nanos()).unwrap_or(u64::MAX)
    }

    /// With jobs queued: whether `wake_one` may have something to do. Readers that go to sleep
    /// count themselves in `sleeping` before they look at `jobs` again, and the caller pushed or
    /// saw a job before this SeqCst fence, so one of the two always sees the other.
    fn wake_needed(&self, cause: Cause) -> bool {
      fence(Ordering::SeqCst);
      self.searching.load(Ordering::SeqCst) == 0
        && (self.sleeping.load(Ordering::SeqCst) > 0
          || self.live.load(Ordering::SeqCst) < self.limit.load(Ordering::SeqCst)
          || (cause == Cause::Submit && self.all_stuck()))
    }

    /// Wakes a sleeping reader or starts one, unless a reader is already looking for work.
    /// That reader wakes the next one if it leaves jobs behind. `grow` raises the limit first.
    fn wake_one(&self, state: &mut State, grow: bool) -> Option<Wake> {
      let limit = self.limit.load(Ordering::SeqCst);
      if grow && state.idle.is_empty() && state.readers.len() >= limit && limit < self.limits.max {
        self.limit.store(limit + 1, Ordering::SeqCst);
      }
      if self.searching.load(Ordering::SeqCst) > 0 {
        return None;
      }
      let wake = if let Some(id) = state.idle.pop() {
        self.sleeping.fetch_sub(1, Ordering::SeqCst);
        let reader = state.reader(id);
        reader.notified = true;
        Wake::Notify(reader.thread.clone().expect("a sleeping reader has its thread"))
      } else {
        if state.readers.len() >= self.limit.load(Ordering::SeqCst) {
          return None;
        }
        // The lowest free id keeps `rolldown-io-<id>` within the 15 bytes of a Linux thread name.
        let mut id = 0;
        while state.readers.iter().any(|reader| reader.id == id) {
          id += 1;
        }
        #[cfg(test)]
        {
          state.started += 1;
        }
        state.readers.push(Reader {
          id,
          thread: None,
          notified: false,
          visit: None,
          pending: Arc::default(),
        });
        self.live.store(state.readers.len(), Ordering::SeqCst);
        Wake::Spawn(id)
      };
      self.searching.fetch_add(1, Ordering::SeqCst);
      Some(wake)
    }

    /// Takes the lock and wakes or starts a reader if needed. False when no reader is left.
    fn wake(self: &Arc<Self>, cause: Cause) -> bool {
      let wake = {
        let mut state = self.lock();
        let grow = match cause {
          Cause::Jobs => false,
          Cause::Submit => self.sleeping.load(Ordering::SeqCst) == 0 && self.all_stuck(),
          Cause::SlowReads => true,
        };
        self.wake_one(&mut state, grow)
      };
      match wake {
        None => true,
        Some(Wake::Notify(reader)) => {
          reader.unpark();
          true
        }
        Some(Wake::Spawn(id)) => self.start(id) || self.start_failed(id),
      }
    }

    fn start(self: &Arc<Self>, id: u64) -> bool {
      #[cfg(test)]
      if self
        .fail_starts
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
      {
        return false;
      }
      let pool = Arc::clone(self);
      thread::Builder::new()
        .name(format!("rolldown-io-{id}"))
        .spawn(move || pool.run_reader(id))
        .is_ok()
    }

    /// Removes reader `id`, whose thread did not start. False when no reader is left.
    fn start_failed(self: &Arc<Self>, id: u64) -> bool {
      let mut state = self.lock();
      state.readers.retain(|reader| reader.id != id);
      self.live.store(state.readers.len(), Ordering::SeqCst);
      self.searching.fetch_sub(1, Ordering::SeqCst);
      if state.readers.is_empty() {
        return false;
      }
      // Start no more readers until a slow read asks for one.
      self.limit.store(state.readers.len(), Ordering::SeqCst);
      drop(state);
      if self.wake_needed(Cause::Jobs) { self.wake(Cause::Jobs) } else { true }
    }

    fn submit(self: &Arc<Self>, read: ReadJob) {
      self.jobs.push(read);
      if self.wake_needed(Cause::Submit) && !self.wake(Cause::Submit) {
        // No reader could start: run what is queued here.
        self.run_queued();
      }
    }

    fn run_queued(&self) {
      while let Some(read) = self.take() {
        run(read);
      }
    }

    fn take(&self) -> Option<ReadJob> {
      loop {
        match self.jobs.steal() {
          Steal::Success(read) => return Some(read),
          Steal::Empty => return None,
          Steal::Retry => {}
        }
      }
    }

    /// Ignores what `wake` returns: false means no reader is left, and this one is in the list.
    fn run_reader(self: Arc<Self>, id: u64) {
      let pending = {
        let mut state = self.lock();
        let reader = state.reader(id);
        reader.thread = Some(thread::current());
        Arc::clone(&reader.pending)
      };
      // `wake_one` counted this reader as searching when it started it.
      let mut searching = true;
      let mut slow_reads = 0;
      let mut streak_limit = self.limit.load(Ordering::SeqCst);
      loop {
        if pending.load(Ordering::Relaxed) {
          let visit = self.lock().reader(id).take_visit();
          if let Some(visit) = visit {
            visit.serve();
          }
        }
        let Some(read) = self.take() else {
          if std::mem::take(&mut searching) {
            self.searching.fetch_sub(1, Ordering::SeqCst);
          }
          match self.sleep(id) {
            Some(woken) => searching = woken,
            None => return,
          }
          continue;
        };
        self.last_take.store(self.now(), Ordering::Relaxed);
        if std::mem::take(&mut searching) {
          self.searching.fetch_sub(1, Ordering::SeqCst);
        }
        // Pairs with the fence in `wake_needed`: a submit that saw this reader searching and
        // skipped the wake has its job seen here.
        fence(Ordering::SeqCst);
        if !self.jobs.is_empty() && self.wake_needed(Cause::Jobs) {
          self.wake(Cause::Jobs);
        }
        let start = Instant::now();
        run(read);
        // A new limit starts the streak again: only reads that start after a growth count toward
        // the next one.
        let limit = self.limit.load(Ordering::SeqCst);
        slow_reads = if std::mem::replace(&mut streak_limit, limit) == limit
          && start.elapsed() > self.limits.slow
        {
          slow_reads + 1
        } else {
          0
        };
        if slow_reads >= self.limits.streak
          && !self.jobs.is_empty()
          && self.sleeping.load(Ordering::SeqCst) == 0
          && limit < self.limits.max
        {
          self.wake(Cause::SlowReads);
        }
      }
    }

    /// Sleeps as an idle reader. `Some(true)`: woken as a searcher; `Some(false)`: found a job
    /// while going to sleep; `None`: waited `limits.idle` for nothing and exited.
    fn sleep(self: &Arc<Self>, id: u64) -> Option<bool> {
      let mut state = self.lock();
      state.idle.push(id);
      self.sleeping.fetch_add(1, Ordering::SeqCst);
      // Pairs with the fence in `wake_needed`.
      fence(Ordering::SeqCst);
      if !self.jobs.is_empty() {
        state.idle.retain(|&idle| idle != id);
        self.sleeping.fetch_sub(1, Ordering::SeqCst);
        return Some(false);
      }
      let deadline = Instant::now() + self.limits.idle;
      loop {
        if let Some(visit) = state.reader(id).take_visit() {
          drop(state);
          visit.serve();
          state = self.lock();
          continue;
        }
        // The waker took this reader off `idle` and counted it as searching.
        if std::mem::take(&mut state.reader(id).notified) {
          return Some(true);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
          break;
        }
        drop(state);
        thread::park_timeout(left);
        state = self.lock();
      }
      state.idle.retain(|&idle| idle != id);
      self.sleeping.fetch_sub(1, Ordering::SeqCst);
      state.readers.retain(|reader| reader.id != id);
      self.live.store(state.readers.len(), Ordering::SeqCst);
      let limit = self.limit.load(Ordering::SeqCst);
      self.limit.store(
        if state.readers.is_empty() {
          self.limits.start
        } else {
          limit.saturating_sub(1).max(self.limits.start)
        },
        Ordering::SeqCst,
      );
      drop(state);
      // A submit that read the old counts may have left a job for this reader. Pairs with the
      // fence in `wake_needed`.
      fence(Ordering::SeqCst);
      if !self.jobs.is_empty() && self.wake_needed(Cause::Jobs) && !self.wake(Cause::Jobs) {
        self.run_queued();
      }
      let _ = catch_unwind(self.on_exit);
      None
    }

    fn visit(&self, run: fn(), deadline: Instant) -> bool {
      let mut state = self.lock();
      // Room for one acknowledgment per reader, so no reader waits to send one.
      let (done, completed) = mpsc::sync_channel(state.readers.len());
      let mut wakes = Vec::new();
      let mut sent = 0;
      let mut all_reached = true;
      for reader in &mut state.readers {
        if reader.visit.is_some() {
          all_reached = false;
          continue;
        }
        sent += 1;
        reader.visit = Some(Visit { run, deadline, done: done.clone() });
        reader.pending.store(true, Ordering::Relaxed);
        wakes.extend(reader.thread.clone());
      }
      drop(state);
      drop(done);
      wakes.iter().for_each(thread::Thread::unpark);
      for _ in 0..sent {
        if completed.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_err() {
          return false;
        }
      }
      all_reached
    }
  }

  #[cfg(test)]
  mod tests {
    use std::{
      sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
      },
      thread,
      time::{Duration, Instant},
    };

    use super::{Limits, Pool, ReadJob, Wake, reader_limits};

    /// How long a test waits for what should happen soon. Long, so a slow or busy machine does not
    /// fail a test; a passing test never waits this long.
    const WAIT: Duration = Duration::from_secs(30);

    /// The stuck rule is off unless a test sets `stuck` itself.
    fn limits(start: usize, max: usize, slow_ms: u64, idle_ms: u64) -> Limits {
      Limits {
        start,
        max,
        slow: Duration::from_millis(slow_ms),
        streak: 3,
        stuck: Duration::from_secs(3600),
        idle: Duration::from_millis(idle_ms),
      }
    }

    fn pool(start: usize, max: usize, slow_ms: u64, idle_ms: u64, on_exit: fn()) -> Arc<Pool> {
      Arc::new(Pool::new(limits(start, max, slow_ms, idle_ms), on_exit))
    }

    fn live(pool: &Pool) -> usize {
      pool.lock().readers.len()
    }

    /// Each live reader's `pending` flag, in start order.
    fn pending(pool: &Pool) -> Vec<bool> {
      pool.lock().readers.iter().map(|reader| reader.pending.load(Ordering::Relaxed)).collect()
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
      let deadline = Instant::now() + WAIT;
      while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        thread::sleep(Duration::from_millis(1));
      }
    }

    fn on_reader() -> bool {
      thread::current().name().is_some_and(|name| name.starts_with("rolldown-io-"))
    }

    /// Queues every read before a reader can take one, like a burst that lands at once.
    fn submit_all(pool: &Arc<Pool>, reads: Vec<ReadJob>) {
      let mut reads = reads.into_iter();
      let last = reads.next_back().expect("at least one read");
      reads.for_each(|read| pool.jobs.push(read));
      pool.submit(last);
    }

    /// Submits a read that blocks until the returned sender sends or drops.
    fn stuck_read(pool: &Arc<Pool>) -> mpsc::Sender<()> {
      let (release, stuck) = mpsc::channel::<()>();
      pool.submit(Box::new(move || {
        let _ = stuck.recv();
      }));
      release
    }

    /// Reads that sleep `ms` and record how many ran at once.
    fn timed_reads(pool: &Arc<Pool>, count: usize, ms: u64) -> usize {
      let running = Arc::new(AtomicUsize::new(0));
      let peak = Arc::new(AtomicUsize::new(0));
      let (done, finished) = mpsc::channel();
      for _ in 0..count {
        let (running, peak, done) = (Arc::clone(&running), Arc::clone(&peak), done.clone());
        pool.submit(Box::new(move || {
          peak.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
          thread::sleep(Duration::from_millis(ms));
          running.fetch_sub(1, Ordering::SeqCst);
          done.send(()).unwrap();
        }));
      }
      for _ in 0..count {
        finished.recv_timeout(WAIT).unwrap();
      }
      peak.load(Ordering::SeqCst)
    }

    /// Reads that each wait, up to `WAIT` in total, until all `count` of them run at once.
    /// Returns how many ran at once.
    fn meeting_reads(pool: &Arc<Pool>, count: usize) -> usize {
      let deadline = Instant::now() + WAIT;
      let running = Arc::new(AtomicUsize::new(0));
      let peak = Arc::new(AtomicUsize::new(0));
      let (done, finished) = mpsc::channel();
      for _ in 0..count {
        let (running, peak, done) = (Arc::clone(&running), Arc::clone(&peak), done.clone());
        pool.submit(Box::new(move || {
          peak.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
          while peak.load(Ordering::SeqCst) < count && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
          }
          running.fetch_sub(1, Ordering::SeqCst);
          done.send(()).unwrap();
        }));
      }
      for _ in 0..count {
        finished.recv_timeout(2 * WAIT).unwrap();
      }
      peak.load(Ordering::SeqCst)
    }

    /// Rounds of slow reads until `want` readers are live, then one more round. Returns the most
    /// reads that ran at once.
    fn grow_to(pool: &Arc<Pool>, want: usize) -> usize {
      let deadline = Instant::now() + WAIT;
      let mut peak = 0;
      while live(pool) < want {
        assert!(Instant::now() < deadline, "timed out growing to {want} readers");
        peak = peak.max(timed_reads(pool, 20, 5));
      }
      peak.max(timed_reads(pool, 40, 5))
    }

    #[test]
    fn reader_limits_follow_the_cores() {
      assert_eq!(reader_limits(None, 1, false), (1, 4));
      assert_eq!(reader_limits(None, 3, false), (1, 4));
      assert_eq!(reader_limits(None, 4, false), (2, 4));
      assert_eq!(reader_limits(None, 8, false), (4, 8));
      assert_eq!(reader_limits(None, 14, false), (4, 14));
      assert_eq!(reader_limits(None, 64, false), (4, 32));
      assert_eq!(reader_limits(Some("12"), 36, false), (4, 12));
      assert_eq!(reader_limits(Some("1"), 16, false), (1, 1));
      assert_eq!(reader_limits(Some("0"), 16, false), (4, 16));
      assert_eq!(reader_limits(Some("invalid"), 4, false), (2, 4));
    }

    #[test]
    fn macos_readers_never_grow_past_four() {
      assert_eq!(reader_limits(None, 2, true), (1, 4));
      assert_eq!(reader_limits(None, 4, true), (2, 4));
      assert_eq!(reader_limits(None, 14, true), (4, 4));
      assert_eq!(reader_limits(None, 64, true), (4, 4));
      assert_eq!(reader_limits(Some("12"), 14, true), (4, 12));
      assert_eq!(reader_limits(Some("1"), 14, true), (1, 1));
      let (start, max) = reader_limits(None, 4, true);
      let pool = pool(start, max, 1, 10_000, || {});
      assert!(grow_to(&pool, 4) <= 4);
      assert_eq!(live(&pool), 4);
    }

    #[test]
    fn one_queue_keeps_submit_order() {
      let pool = pool(1, 1, 1000, 10_000, || {});
      let (tx, rx) = mpsc::channel();
      for i in 0..200 {
        let tx = tx.clone();
        pool.submit(Box::new(move || tx.send((i, on_reader())).unwrap()));
      }
      let got: Vec<_> = (0..200).map(|_| rx.recv_timeout(WAIT).unwrap()).collect();
      assert_eq!(got, (0..200).map(|i| (i, true)).collect::<Vec<_>>());
      assert_eq!(live(&pool), 1);
    }

    #[test]
    fn every_read_runs_once_with_many_submitters() {
      let pool = pool(4, 4, 1000, 10_000, || {});
      let ran = Arc::new(AtomicUsize::new(0));
      thread::scope(|scope| {
        for _ in 0..8 {
          scope.spawn(|| {
            for _ in 0..2000 {
              let ran = Arc::clone(&ran);
              pool.submit(Box::new(move || {
                ran.fetch_add(1, Ordering::Relaxed);
              }));
            }
          });
        }
      });
      wait_until("every read ran", || ran.load(Ordering::Relaxed) == 16_000);
      wait_until("every reader sleeps", || {
        let state = pool.lock();
        pool.jobs.is_empty()
          && pool.searching.load(Ordering::SeqCst) == 0
          && state.idle.len() == state.readers.len()
      });
      assert!((1..=4).contains(&live(&pool)));
    }

    #[test]
    fn a_burst_wakes_every_sleeping_reader() {
      let pool = pool(4, 4, 1000, 10_000, || {});
      let releases: Vec<_> = (0..4).map(|_| stuck_read(&pool)).collect();
      wait_until("four readers hold the stuck reads", || {
        pool.lock().readers.len() == 4 && pool.jobs.is_empty()
      });
      drop(releases);
      wait_until("four readers sleep", || pool.lock().idle.len() == 4);
      assert_eq!(meeting_reads(&pool, 4), 4);
    }

    #[test]
    fn no_read_is_lost_while_readers_sleep_exit_and_start() {
      let pool = pool(2, 4, 1000, 1, || {});
      let ran = Arc::new(AtomicUsize::new(0));
      thread::scope(|scope| {
        for t in 0..4 {
          let (pool, ran) = (&pool, &ran);
          scope.spawn(move || {
            for i in 0..3000 {
              if (i + t) % 97 == 0 {
                thread::sleep(Duration::from_millis(2));
              }
              let ran = Arc::clone(ran);
              pool.submit(Box::new(move || {
                ran.fetch_add(1, Ordering::Relaxed);
              }));
            }
          });
        }
      });
      wait_until("every read ran", || ran.load(Ordering::Relaxed) == 12_000);
      assert!(pool.lock().started >= 2);
    }

    #[test]
    fn a_stuck_read_holds_back_only_its_reader() {
      let pool = pool(2, 2, 1000, 10_000, || {});
      let release = stuck_read(&pool);
      wait_until("a reader holds the stuck read", || pool.jobs.is_empty());
      let (tx, rx) = mpsc::channel();
      for i in 0..100 {
        let tx = tx.clone();
        pool.submit(Box::new(move || tx.send(i).unwrap()));
      }
      let mut got: Vec<_> = (0..100).map(|_| rx.recv_timeout(WAIT).unwrap()).collect();
      got.sort_unstable();
      assert_eq!(got, (0..100).collect::<Vec<_>>());
      assert_eq!(live(&pool), 2);
      release.send(()).unwrap();
    }

    #[test]
    fn slow_reads_add_readers_up_to_the_max() {
      let pool = pool(1, 3, 1, 10_000, || {});
      assert!(grow_to(&pool, 3) <= 3);
      assert_eq!(live(&pool), 3);
    }

    #[test]
    fn a_growth_starts_every_slow_streak_again() {
      let pool = pool(1, 4, 1, 10_000, || {});
      // Readers other than the first hold their first read until the gate opens, so only the
      // first one ends reads and grows the pool. It records the limit as each of its reads starts.
      let gate = Arc::new(Mutex::new(()));
      let closed = gate.lock().unwrap();
      let limits = Arc::new(Mutex::new(Vec::new()));
      let (done, finished) = mpsc::channel();
      let reads = (0..30)
        .map(|_| {
          let (pool, gate, limits, done) =
            (Arc::clone(&pool), Arc::clone(&gate), Arc::clone(&limits), done.clone());
          Box::new(move || {
            if thread::current().name() == Some("rolldown-io-0") {
              limits.lock().unwrap().push(pool.limit.load(Ordering::SeqCst));
              thread::sleep(Duration::from_millis(5));
            } else {
              drop(gate.lock());
            }
            done.send(()).unwrap();
          }) as ReadJob
        })
        .collect();
      submit_all(&pool, reads);
      wait_until("the first reader ran 8 reads", || limits.lock().unwrap().len() >= 8);
      drop(closed);
      for _ in 0..30 {
        finished.recv_timeout(WAIT).unwrap();
      }
      // 3 slow reads add the second reader. The read that ends next does not count, so 3 more
      // after it add the third.
      assert_eq!(limits.lock().unwrap()[..8], [1, 1, 1, 2, 2, 2, 2, 3]);
    }

    #[test]
    fn single_slow_reads_keep_the_start_count() {
      let pool = pool(1, 4, 50, 10_000, || {});
      let (done, finished) = mpsc::channel();
      // Slow and fast reads take turns, all queued at once: 3 slow reads, never in a row.
      let reads = (0..6)
        .map(|i| {
          let done = done.clone();
          Box::new(move || {
            if i % 2 == 0 {
              thread::sleep(Duration::from_millis(60));
            }
            done.send(()).unwrap();
          }) as ReadJob
        })
        .collect();
      submit_all(&pool, reads);
      for _ in 0..6 {
        finished.recv_timeout(WAIT).unwrap();
      }
      assert_eq!(live(&pool), 1);
    }

    #[test]
    fn fast_reads_keep_the_start_count() {
      let pool = pool(1, 4, 50, 10_000, || {});
      timed_reads(&pool, 500, 0);
      assert_eq!(live(&pool), 1);
    }

    #[test]
    fn a_submit_adds_a_reader_when_every_reader_is_stuck() {
      let limits = Limits { stuck: Duration::from_millis(5), ..limits(1, 2, 5, 10_000) };
      let pool = Arc::new(Pool::new(limits, || {}));
      let release = stuck_read(&pool);
      wait_until("the only reader holds the stuck read", || pool.jobs.is_empty());
      thread::sleep(Duration::from_millis(20));
      let (tx, rx) = mpsc::channel();
      pool.submit(Box::new(move || tx.send(on_reader()).unwrap()));
      assert!(rx.recv_timeout(WAIT).unwrap());
      assert_eq!(live(&pool), 2);
      release.send(()).unwrap();
    }

    #[test]
    fn idle_readers_exit_and_start_again_on_demand() {
      static EXITS: AtomicUsize = AtomicUsize::new(0);
      let pool = pool(2, 2, 1000, 30, || {
        EXITS.fetch_add(1, Ordering::SeqCst);
      });
      timed_reads(&pool, 10, 2);
      let started = usize::try_from(pool.lock().started).unwrap();
      assert!(started >= 1);
      wait_until("idle readers exit", || live(&pool) == 0);
      wait_until("every exit hook ran", || EXITS.load(Ordering::SeqCst) == started);
      assert_eq!(pool.lock().idle, Vec::<u64>::new());
      let (tx, rx) = mpsc::channel();
      pool.submit(Box::new(move || tx.send(thread::current().name().map(str::to_owned)).unwrap()));
      // The new reader takes the lowest free id again.
      assert_eq!(rx.recv_timeout(WAIT).unwrap().as_deref(), Some("rolldown-io-0"));
      assert_eq!(usize::try_from(pool.lock().started).unwrap(), started + 1);
    }

    #[test]
    fn a_panicking_read_keeps_its_reader() {
      let pool = pool(1, 1, 1000, 10_000, || {});
      let (tx, rx) = mpsc::channel();
      let (failed_tx, failed) = mpsc::channel::<()>();
      pool.submit(Box::new(move || {
        let _result = failed_tx;
        panic!("test read panics");
      }));
      for i in 0..100 {
        let tx = tx.clone();
        pool.submit(Box::new(move || tx.send((i, on_reader())).unwrap()));
      }
      assert_eq!(failed.recv_timeout(WAIT), Err(mpsc::RecvTimeoutError::Disconnected));
      let got: Vec<_> = (0..100).map(|_| rx.recv_timeout(WAIT).unwrap()).collect();
      assert_eq!(got, (0..100).map(|i| (i, true)).collect::<Vec<_>>());
      assert_eq!(live(&pool), 1);
    }

    #[test]
    fn an_exiting_reader_runs_the_queue_when_no_reader_can_start() {
      let pool = pool(1, 1, 1000, 1000, || {});
      timed_reads(&pool, 1, 0);
      let (tx, rx) = mpsc::channel();
      let mut read: Option<ReadJob> = Some(Box::new(move || tx.send(on_reader()).unwrap()));
      // Like a submit that read the old counts and left its read to the exiting reader. Pushed
      // under the lock while the reader sleeps, so it is there when the reader exits.
      wait_until("the reader sleeps", || {
        let state = pool.lock();
        if state.idle.len() == 1 {
          pool.fail_starts.store(1, Ordering::SeqCst);
          pool.jobs.push(read.take().unwrap());
        }
        read.is_none()
      });
      assert!(rx.recv_timeout(WAIT).unwrap());
      wait_until("the reader exits", || live(&pool) == 0);
      assert_eq!(pool.searching.load(Ordering::SeqCst), 0);
      assert_eq!(pool.fail_starts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_failed_start_drops_its_pending_visit() {
      let pool = pool(1, 1, 1000, 10_000, || {});
      let Some(Wake::Spawn(id)) = pool.wake_one(&mut pool.lock(), false) else {
        panic!("a reader is registered");
      };
      assert!(!pool.visit(|| {}, Instant::now() + Duration::from_millis(10)));
      assert!(pool.lock().reader(id).visit.is_some());
      assert!(!pool.start_failed(id));
      assert_eq!((live(&pool), pool.searching.load(Ordering::SeqCst)), (0, 0));
    }

    #[test]
    fn a_panicking_read_run_by_a_submit_fails_only_its_task() {
      let pool = pool(1, 1, 1000, 10_000, || {});
      pool.fail_starts.store(usize::MAX, Ordering::SeqCst);
      let (failed_tx, failed) = mpsc::channel::<()>();
      // Another task's read, queued before this submit.
      pool.jobs.push(Box::new(move || {
        let _result = failed_tx;
        panic!("test read panics");
      }));
      let (tx, rx) = mpsc::channel();
      pool.submit(Box::new(move || tx.send(on_reader()).unwrap()));
      assert_eq!(failed.try_recv(), Err(mpsc::TryRecvError::Disconnected));
      assert_eq!(rx.try_recv(), Ok(false));
      assert!(pool.jobs.is_empty());
      assert_eq!(live(&pool), 0);
    }

    #[test]
    fn visits_reach_live_readers_and_skip_exited_ones() {
      static VISITS: AtomicUsize = AtomicUsize::new(0);
      let pool = pool(2, 2, 1000, 1000, || {});
      let releases = [stuck_read(&pool), stuck_read(&pool)];
      wait_until("two readers hold the stuck reads", || {
        pool.lock().readers.len() == 2 && pool.jobs.is_empty()
      });
      drop(releases);
      wait_until("both readers sleep", || pool.lock().idle.len() == 2);
      let visit = || {
        if on_reader() {
          VISITS.fetch_add(1, Ordering::SeqCst);
        }
      };
      assert!(pool.visit(visit, Instant::now() + WAIT));
      assert_eq!(VISITS.load(Ordering::SeqCst), 2);
      assert_eq!(pool.lock().started, 2);
      wait_until("idle readers exit", || live(&pool) == 0);
      assert!(pool.visit(visit, Instant::now() + WAIT));
      assert_eq!(VISITS.load(Ordering::SeqCst), 2);
      assert_eq!(pool.lock().started, 2);
    }

    #[test]
    fn a_busy_reader_keeps_one_visit_and_skips_it_once_expired() {
      static VISITS: AtomicUsize = AtomicUsize::new(0);
      static EXPIRED: AtomicUsize = AtomicUsize::new(0);
      let pool = pool(1, 1, 1000, 10_000, || {});
      let release = stuck_read(&pool);
      wait_until("the reader holds the stuck read", || pool.jobs.is_empty());
      let expired = || {
        EXPIRED.fetch_add(1, Ordering::SeqCst);
      };
      assert!(!pool.visit(expired, Instant::now() + Duration::from_millis(10)));
      assert!(!pool.visit(expired, Instant::now() + WAIT));
      release.send(()).unwrap();
      wait_until("the reader sleeps", || pool.lock().idle.len() == 1);
      assert!(pool.lock().readers.iter().all(|reader| reader.visit.is_none()));
      assert_eq!(pending(&pool), [false]);
      let visit = || {
        VISITS.fetch_add(1, Ordering::SeqCst);
      };
      assert!(pool.visit(visit, Instant::now() + WAIT));
      assert_eq!((VISITS.load(Ordering::SeqCst), EXPIRED.load(Ordering::SeqCst)), (1, 0));
    }

    #[test]
    fn a_hung_readers_visit_does_not_make_other_readers_take_the_lock() {
      let pool = pool(2, 2, 1000, 10_000, || {});
      let release = stuck_read(&pool);
      wait_until("a reader holds the stuck read", || pool.jobs.is_empty());
      // Starts the second reader, which then sleeps.
      timed_reads(&pool, 1, 0);
      wait_until("the second reader sleeps", || pool.lock().idle.len() == 1);
      assert!(!pool.visit(|| {}, Instant::now() + Duration::from_millis(10)));
      wait_until("the sleeping reader takes its visit", || pending(&pool) == [true, false]);
      // While the test holds the lock, the second reader still runs every queued read.
      let gate = stuck_read(&pool);
      wait_until("the second reader holds the gate read", || pool.jobs.is_empty());
      let ran = Arc::new(AtomicUsize::new(0));
      for _ in 0..100 {
        let ran = Arc::clone(&ran);
        pool.jobs.push(Box::new(move || {
          ran.fetch_add(1, Ordering::SeqCst);
        }));
      }
      let state = pool.lock();
      gate.send(()).unwrap();
      wait_until("the second reader ran every read", || ran.load(Ordering::SeqCst) == 100);
      drop(state);
      assert_eq!(pending(&pool), [true, false]);
      release.send(()).unwrap();
      wait_until("both readers sleep", || pool.lock().idle.len() == 2);
      assert_eq!(pending(&pool), [false, false]);
    }
  }
}

#[cfg(not(target_family = "wasm"))]
pub use io_pool::{init_io_pool, visit_io_workers};

/// Read on the native reader pool and resume the waiting module task on completion.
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
  rx.await.expect("the file read panicked")
}
