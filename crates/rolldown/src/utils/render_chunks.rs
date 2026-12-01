use std::{
  cmp::Reverse,
  future::Future,
  sync::{Arc, Condvar, Mutex},
  task::{Context, Poll, Wake, Waker},
};

use anyhow::Result;
use arcstr::ArcStr;
use futures::future::try_join_all;
use rolldown_common::{
  ChunkTable, InsChunkIdx, InstantiatedChunk, MinifyOptions, ModuleTable, RollupRenderedChunk,
  SharedNormalizedBundlerOptions,
};
use rolldown_error::{BatchedBuildDiagnostic, BuildDiagnostic, BuildResult};
use rolldown_plugin::{HookRenderChunkArgs, SharedPluginDriver};
use rolldown_sourcemap::{SourceMap, collapse_sourcemaps};
use rolldown_utils::indexmap::FxIndexMap;

use crate::type_alias::IndexInstantiatedChunks;

/// Work that runs on a chunk as soon as its own `renderChunk` hooks return (minification).
pub trait AfterRenderChunk: Sync {
  /// Whether `asset` has work to run after its hooks.
  fn wants(&self, asset: &InstantiatedChunk) -> bool;
  /// Whether `asset` was optimized before its hooks, so they receive its final code.
  fn optimized_before_hooks(&self, asset: &InstantiatedChunk) -> bool;
  /// Runs on the rayon pool while the hooks of other chunks are still running. `sourcemaps` are
  /// the maps returned by the chunk's hooks, not yet chained onto `asset.map`; `replaced` tells
  /// whether a hook returned code.
  fn run(
    &self,
    asset: &mut InstantiatedChunk,
    sourcemaps: Vec<SourceMap>,
    replaced: bool,
  ) -> BuildResult<()>;
}

#[tracing::instrument(level = "debug", skip_all)]
/// Calls `renderChunk` for every chunk and runs `after_hooks` on each chunk that wants it.
///
/// A chunk's work starts on the rayon pool as soon as its own `renderChunk` hooks return, so it
/// overlaps the hooks of the other chunks, which run one at a time on the main thread when they
/// are JavaScript hooks. Returns the warnings and the first error of that work in chunk order; an
/// error from a hook is returned first (as the outer error).
pub async fn render_chunks<J: AfterRenderChunk>(
  plugin_driver: &SharedPluginDriver,
  assets: &mut IndexInstantiatedChunks,
  options: &SharedNormalizedBundlerOptions,
  chunk_table: &ChunkTable,
  module_table: &ModuleTable,
  after_hooks: Option<&J>,
) -> Result<(Vec<BuildDiagnostic>, BuildResult<()>)> {
  let chunks = Arc::new(
    assets
      .iter()
      .map(|asset| {
        let rendered_chunk = &asset.ecma_meta.rendered_chunk;
        (rendered_chunk.filename.clone(), Arc::clone(rendered_chunk))
      })
      .collect::<FxIndexMap<ArcStr, Arc<RollupRenderedChunk>>>(),
  );

  // Every chunk starts its `renderChunk` hooks at once, so plugins see the same order of calls
  // on every run and a hook may wait for other chunks. With more than 16 chunks, a chunk holding
  // more than a sixteenth of the code to minify starts first. 16 is fixed rather than the thread
  // count, so the order of calls is the same on every machine.
  const SHARES: usize = 16;
  let minified_len = |asset: &InstantiatedChunk| {
    let name = asset.preliminary_filename.as_str();
    let declaration =
      name.ends_with(".d.ts") || name.ends_with(".d.cts") || name.ends_with(".d.mts");
    if declaration { 0 } else { asset.content.as_bytes().len() }
  };
  let mut order = assets.iter_mut().enumerate().collect::<Vec<_>>();
  if !matches!(options.minify, MinifyOptions::Disabled) && order.len() > SHARES {
    let share = order.iter().map(|(_, asset)| minified_len(asset)).sum::<usize>() / SHARES;
    // A stable sort, so the other chunks keep chunk order.
    order.sort_by_key(|(_, asset)| {
      let len = minified_len(asset);
      Reverse(if len > share { len } else { 0 })
    });
  }
  let queue = Mutex::new(Vec::new());
  let hooks = try_join_all(order.into_iter().map(|(index, asset)| {
    let chunks = Arc::clone(&chunks);
    let queue = &queue;
    async move {
      let optimized_code =
        after_hooks.is_some_and(|after_hooks| after_hooks.optimized_before_hooks(asset));
      let (code, sourcemaps, chunk_warnings, replaced) = plugin_driver
        .render_chunk(
          HookRenderChunkArgs {
            code: Arc::new(std::mem::take(&mut asset.content).try_into_inner_string()?),
            chunk: Arc::clone(
              chunks.get(&asset.ecma_meta.rendered_chunk.filename).expect("should have chunk"),
            ),
            options,
            chunk_table,
            module_table,
            chunks,
          },
          optimized_code,
        )
        .await?;
      let index = InsChunkIdx::from(index);
      asset.content = code.into();
      match after_hooks {
        Some(after_hooks) if after_hooks.wants(asset) => {
          queue.lock().expect("no job panics while holding the queue").push(Job {
            index,
            asset,
            sourcemaps,
            replaced,
          });
        }
        _ => {
          if let Some(map) = chain_render_chunk_sourcemaps(asset.map.as_ref(), &sourcemaps) {
            asset.map = Some(map);
          }
        }
      }
      Ok::<_, anyhow::Error>((index, chunk_warnings))
    }
  }));
  let (rendered, errors) = match after_hooks {
    Some(after_hooks) => {
      overlap_hooks(
        hooks,
        &queue,
        &|job: Job<'_>| -> Result<(), (InsChunkIdx, BatchedBuildDiagnostic)> {
          after_hooks
            .run(job.asset, job.sourcemaps, job.replaced)
            .map_err(|error| (job.index, error))
        },
      )
      .await
    }
    None => (hooks.await, vec![]),
  };
  let mut rendered = rendered?;

  // Taken in chunk order, so warnings keep their order.
  rendered.sort_unstable_by_key(|(index, _)| *index);
  let warnings = rendered.into_iter().flat_map(|(_, chunk_warnings)| chunk_warnings).collect();
  let first_error = errors.into_iter().min_by_key(|(index, _)| *index);
  Ok((warnings, first_error.map_or(Ok(()), |(_, error)| Err(error))))
}

/// A chunk whose `renderChunk` hooks have returned, waiting for its `AfterRenderChunk` work.
struct Job<'a> {
  index: InsChunkIdx,
  asset: &'a mut InstantiatedChunk,
  sourcemaps: Vec<SourceMap>,
  replaced: bool,
}

/// Drives `hooks` to completion and runs each job it pushes to `queue` on the rayon pool.
///
/// Jobs borrow the generate stage (`&mut` outputs, `GenerateContext`, `&ModuleTable`), so they
/// cannot be `rayon::spawn`ed: a job that outlives a borrow would be unsound, and a future may be
/// dropped or leaked between polls. Instead every `poll` opens a rayon scope, polls `hooks`, and
/// spawns the jobs that became ready; while any job runs, it waits on this thread for a job to
/// finish or for `hooks` to be woken, and polls again. `poll` returns `Pending` only once no job
/// runs, so no job outlives the `poll` that started it, and the thread blocks only while jobs make
/// progress, never on a hook alone. After a hook error, no new job starts.
/// See internal-docs/chunk-ast-minify/implementation.md ("Render hooks").
async fn overlap_hooks<T, J: Send, E: Send>(
  hooks: impl Future<Output = Result<T>>,
  queue: &Mutex<Vec<J>>,
  run: &(dyn Fn(J) -> Result<(), E> + Sync),
) -> (Result<T>, Vec<E>) {
  let mut hooks = std::pin::pin!(hooks);
  let mut output = None;
  let signal = Arc::new(Signal::default());
  let errors = Mutex::new(vec![]);
  let result = std::future::poll_fn(|cx| {
    signal.register(cx.waker());
    let waker = Waker::from(Arc::clone(&signal));
    let mut hooks_cx = Context::from_waker(&waker);
    let signal = &*signal;
    let errors = &errors;
    rayon::in_place_scope(|scope| {
      loop {
        let seen = signal.events();
        if output.is_none()
          && let Poll::Ready(result) = hooks.as_mut().poll(&mut hooks_cx)
        {
          output = Some(result);
        }
        let ready =
          std::mem::take(&mut *queue.lock().expect("no job panics while holding the queue"));
        if !matches!(output, Some(Err(_))) {
          for job in ready {
            signal.start();
            let job = move || {
              let _done = Done(signal);
              if let Err(error) = run(job) {
                errors.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(error);
              }
            };
            #[cfg(not(target_family = "wasm"))]
            scope.spawn(move |_| job());
            // The wasm build runs each job inline: its rayon pool runs sequentially.
            #[cfg(target_family = "wasm")]
            {
              let _ = scope;
              job();
            }
          }
        }
        if !signal.wait_for_change(seen) {
          break;
        }
      }
    });
    // The scope joined every job, so the result is complete once `hooks` returned.
    match output.take() {
      Some(result) => Poll::Ready(result),
      None => Poll::Pending,
    }
  })
  .await;
  (result, errors.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// Wakes `overlap_hooks`: counts running jobs and events (a job finished, or the hooks were
/// woken), and forwards hook wakes to the task that polls `overlap_hooks`.
#[derive(Default)]
struct Signal {
  state: Mutex<SignalState>,
  changed: Condvar,
}

#[derive(Default)]
struct SignalState {
  events: u64,
  running: usize,
  task: Option<Waker>,
}

impl Signal {
  fn lock(&self) -> std::sync::MutexGuard<'_, SignalState> {
    self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
  }

  fn register(&self, waker: &Waker) {
    let mut state = self.lock();
    if !state.task.as_ref().is_some_and(|task| task.will_wake(waker)) {
      state.task = Some(waker.clone());
    }
  }

  fn events(&self) -> u64 {
    self.lock().events
  }

  fn start(&self) {
    self.lock().running += 1;
  }

  /// Returns `false` at once when no job runs. Otherwise waits until an event follows `seen` and
  /// returns `true`.
  fn wait_for_change(&self, seen: u64) -> bool {
    let mut state = self.lock();
    if state.running == 0 {
      return false;
    }
    while state.events == seen {
      state = self.changed.wait(state).unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    true
  }

  fn notify(&self) -> Option<Waker> {
    let mut state = self.lock();
    state.events += 1;
    self.changed.notify_all();
    state.task.clone()
  }
}

impl Wake for Signal {
  fn wake(self: Arc<Self>) {
    self.wake_by_ref();
  }

  fn wake_by_ref(self: &Arc<Self>) {
    if let Some(task) = self.notify() {
      task.wake();
    }
  }
}

/// Marks a job finished when dropped, also when the job panics: the scope then resumes the panic
/// after the remaining jobs join.
struct Done<'a>(&'a Signal);

impl Drop for Done<'_> {
  fn drop(&mut self) {
    let mut state = self.0.lock();
    state.running -= 1;
    state.events += 1;
    self.0.changed.notify_all();
  }
}

/// The chunk's map with the maps returned by its `renderChunk` hooks chained on, or `None` when
/// there is nothing to chain.
pub fn chain_render_chunk_sourcemaps(
  asset_map: Option<&SourceMap>,
  sourcemaps: &[SourceMap],
) -> Option<SourceMap> {
  let asset_map = asset_map?;
  if sourcemaps.is_empty() {
    return None;
  }
  let mut sourcemap_chain = Vec::with_capacity(sourcemaps.len() + 1);
  sourcemap_chain.push(asset_map);
  sourcemap_chain.extend(sourcemaps.iter());
  Some(collapse_sourcemaps(&sourcemap_chain))
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
  use std::sync::Mutex;

  use super::overlap_hooks;

  /// The second hook waits for the first chunk's job, so this completes only when jobs run
  /// while hooks are pending.
  #[tokio::test]
  async fn jobs_run_while_hooks_are_pending() {
    let queue = Mutex::new(vec![]);
    let (sender, receiver) = futures::channel::oneshot::channel::<u32>();
    let sender = Mutex::new(Some(sender));
    let hooks = async {
      queue.lock().unwrap().push(1);
      let value = receiver.await.expect("the job sends");
      queue.lock().unwrap().push(2);
      anyhow::Ok(value)
    };
    let ran = Mutex::new(vec![]);
    let (result, errors) = overlap_hooks(hooks, &queue, &|job: u32| -> Result<(), u32> {
      // Record before waking the hook: job 2 can run concurrently with the rest of job 1.
      ran.lock().unwrap().push(job);
      let sender = sender.lock().unwrap().take();
      if let Some(sender) = sender {
        sender.send(41).unwrap();
      }
      if job == 2 { Err(job) } else { Ok(()) }
    })
    .await;
    assert_eq!(result.unwrap(), 41);
    assert_eq!(errors, [2]);
    assert_eq!(*ran.lock().unwrap(), [1, 2]);
  }

  #[tokio::test]
  async fn a_hook_error_stops_new_jobs() {
    let queue = Mutex::new(vec![]);
    let hooks = async {
      queue.lock().unwrap().push(1);
      anyhow::Result::<()>::Err(anyhow::anyhow!("hook failed"))
    };
    let (result, errors) =
      overlap_hooks(hooks, &queue, &|job: u32| -> Result<(), u32> { Err(job) }).await;
    assert_eq!(result.unwrap_err().to_string(), "hook failed");
    assert_eq!(errors, Vec::<u32>::new());
  }

  #[tokio::test]
  async fn a_panic_in_a_job_reaches_the_caller() {
    let result = tokio::spawn(async {
      let queue = Mutex::new(vec![()]);
      overlap_hooks(async { anyhow::Ok(()) }, &queue, &|()| -> Result<(), ()> {
        panic!("minifier bug")
      })
      .await
    })
    .await;
    let panic = result.expect_err("the panic reaches the awaiting task").into_panic();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"minifier bug"));
  }
}
