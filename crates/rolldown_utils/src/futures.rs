use std::fmt;

use futures::Future;

pub use tokio::task::{JoinError, JoinHandle};

#[derive(Debug)]
pub struct SpawnError;

impl fmt::Display for SpawnError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str("no active async runtime handle")
  }
}

impl std::error::Error for SpawnError {}

#[inline]
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  tokio::spawn(future)
}

#[inline]
pub fn spawn_detached<F>(future: F)
where
  F: Future<Output = ()> + Send + 'static,
{
  drop(tokio::spawn(future));
}

#[inline]
pub fn try_spawn<F>(future: F) -> Result<JoinHandle<F::Output>, (SpawnError, F)>
where
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  match tokio::runtime::Handle::try_current() {
    Ok(handle) => Ok(handle.spawn(future)),
    Err(_) => Err((SpawnError, future)),
  }
}

/// Submit a fire-and-forget future without consuming it when no executor is
/// reachable; `Err` hands the future back so the caller decides its fate.
#[inline]
pub fn try_spawn_detached<F>(future: F) -> Result<(), (SpawnError, F)>
where
  F: Future<Output = ()> + Send + 'static,
{
  match tokio::runtime::Handle::try_current() {
    Ok(handle) => {
      drop(handle.spawn(future));
      Ok(())
    }
    Err(_) => Err((SpawnError, future)),
  }
}

/// Like [`spawn_blocking`], but hands the function back when no runtime is reachable, so the
/// caller can run it on the current thread.
#[inline]
pub fn try_spawn_blocking<F, R>(f: F) -> Result<JoinHandle<R>, (SpawnError, F)>
where
  F: FnOnce() -> R + Send + 'static,
  R: Send + 'static,
{
  match tokio::runtime::Handle::try_current() {
    Ok(handle) => Ok(handle.spawn_blocking(f)),
    Err(_) => Err((SpawnError, f)),
  }
}

#[inline]
pub fn spawn_blocking<F, R>(f: F) -> JoinHandle<R>
where
  F: FnOnce() -> R + Send + 'static,
  R: Send + 'static,
{
  tokio::task::spawn_blocking(f)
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
      LazyLock, OnceLock,
      atomic::{AtomicUsize, Ordering},
      mpsc,
    },
  };

  const MACOS_DEFAULT_IO_SHARDS: usize = 4;
  const MIN_SCALED_IO_SHARDS: usize = 4;
  const MAX_SCALED_IO_SHARDS: usize = 32;

  type ReadJob = Box<dyn FnOnce() + Send>;
  type WorkerSlot = OnceLock<Option<mpsc::Sender<ReadJob>>>;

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
          .map(|_| tx)
      })
      .as_ref()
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

  #[cfg(test)]
  mod tests {
    use super::resolve_io_shards;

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
