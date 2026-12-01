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
  use std::sync::{
    LazyLock,
    atomic::{AtomicUsize, Ordering},
    mpsc,
  };

  const IO_SHARDS: usize = 4;
  const MAX_SPAWN_BATCH: usize = 8;

  pub(super) type Continuation = Box<dyn FnOnce() + Send + 'static>;
  pub(super) type ReadAndMakeCont = Box<dyn FnOnce() -> Continuation + Send + 'static>;

  pub(super) enum IoCmd {
    Plain(Continuation),
    ReadThenSpawn { rt: tokio::runtime::Handle, read_and_make: ReadAndMakeCont },
  }

  pub(super) struct ShardedIoPool {
    senders: [mpsc::Sender<IoCmd>; IO_SHARDS],
    next: AtomicUsize,
  }

  pub(super) static POOL: LazyLock<ShardedIoPool> = LazyLock::new(|| {
    let senders = std::array::from_fn(|i| {
      let (tx, rx) = mpsc::channel::<IoCmd>();
      std::thread::Builder::new()
        .name(format!("rolldown-io-{i}"))
        .spawn(move || {
          while let Ok(cmd) = rx.recv() {
            match cmd {
              IoCmd::Plain(job) => job(),
              IoCmd::ReadThenSpawn { rt, read_and_make } => {
                let first_cont = read_and_make();
                match rx.try_recv() {
                  Err(_) => {
                    drop(rt.spawn(async move {
                      first_cont();
                    }));
                  }
                  Ok(second) => {
                    let mut batch = Vec::with_capacity(MAX_SPAWN_BATCH);
                    batch.push(first_cont);
                    let mut trailing_plain = None;
                    match second {
                      IoCmd::ReadThenSpawn { read_and_make: f2, .. } => batch.push(f2()),
                      IoCmd::Plain(job) => trailing_plain = Some(job),
                    }
                    if trailing_plain.is_none() {
                      while batch.len() < MAX_SPAWN_BATCH {
                        match rx.try_recv() {
                          Ok(IoCmd::ReadThenSpawn { read_and_make: fn_i, .. }) => {
                            batch.push(fn_i());
                          }
                          Ok(IoCmd::Plain(job)) => {
                            trailing_plain = Some(job);
                            break;
                          }
                          Err(_) => break,
                        }
                      }
                    }
                    drop(rt.spawn(async move {
                      for cont in batch {
                        cont();
                      }
                    }));
                    if let Some(job) = trailing_plain {
                      job();
                    }
                  }
                }
              }
            }
          }
        })
        .expect("failed to spawn rolldown-io thread");
      tx
    });
    ShardedIoPool { senders, next: AtomicUsize::new(0) }
  });

  #[inline]
  pub(super) fn send(cmd: IoCmd) {
    let idx = POOL.next.fetch_add(1, Ordering::Relaxed) % IO_SHARDS;
    let _ = POOL.senders[idx].send(cmd);
  }
}

/// Enqueues a file-read closure onto the dedicated 4-shard OS reader pool without
/// allocating a `oneshot` channel (used when the completion itself spawns the continuation).
#[cfg(not(target_family = "wasm"))]
#[inline]
pub fn enqueue_on_io_pool<F>(f: F)
where
  F: FnOnce() + Send + 'static,
{
  io_pool::send(io_pool::IoCmd::Plain(Box::new(f)));
}

#[cfg(not(target_family = "wasm"))]
#[inline]
pub fn has_active_tokio_runtime() -> bool {
  tokio::runtime::Handle::try_current().is_ok()
}

#[cfg(not(target_family = "wasm"))]
#[inline]
pub fn enqueue_io_then_spawn<ReadFn, R, FinishFn>(read_fn: ReadFn, finish_fn: FinishFn)
where
  ReadFn: FnOnce() -> R + Send + 'static,
  R: Send + 'static,
  FinishFn: FnOnce(R) + Send + 'static,
{
  let rt = tokio::runtime::Handle::current();
  io_pool::send(io_pool::IoCmd::ReadThenSpawn {
    rt,
    read_and_make: Box::new(move || {
      let res = read_fn();
      Box::new(move || finish_fn(res))
    }),
  });
}

/// Runs a synchronous file-read closure on a dedicated 4-shard OS reader pool so
/// Tokio worker threads (`rolldown-worker`) never block on disk I/O, while keeping
/// concurrent kernel VFS reads bounded at 4 threads (avoiding APFS vnode lock
/// collapse at high core counts and avoiding Tokio's single global blocking-pool mutex).
#[cfg(not(target_family = "wasm"))]
pub async fn read_on_io_pool<F, R>(f: F) -> R
where
  F: FnOnce() -> R + Send + 'static,
  R: Send + 'static,
{
  let (tx, rx) = futures::channel::oneshot::channel();
  enqueue_on_io_pool(move || {
    let _ = tx.send(f());
  });
  rx.await.expect("rolldown-io worker panicked while reading file")
}
