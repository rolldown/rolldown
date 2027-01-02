use std::{
  collections::VecDeque,
  future::Future,
  path::PathBuf,
  sync::{Arc, Mutex as StdMutex},
  time::{Duration, Instant},
};

use anyhow::Context;
use async_lock::Mutex;
use futures::{FutureExt, StreamExt, pin_mut, select_biased};
use rolldown_common::WatcherChangeKind;
use rolldown_error::BuildResult;
use rolldown_fs_watcher::{FsEvent, FsWatcher};
use rolldown_utils::{
  futures::spawn_detached,
  indexmap::FxIndexMap,
  pattern_filter,
  rayon::{IntoParallelIterator, ParallelIterator},
};

use rolldown::{Bundler, plugin::WatchFiles};

use crate::{
  bundling_task::BundlingTask,
  dev_context::{BundlingFuture, PinBoxSendStaticFuture, SharedDevContext},
  type_aliases::{CoordinatorReceiver, CoordinatorSender},
  types::{
    coordinator_msg::CoordinatorMsg, coordinator_state::CoordinatorState,
    coordinator_state_snapshot::CoordinatorStateSnapshot,
    ensure_latest_bundle_output_return::EnsureLatestBundleOutputReturn, error_stage::ErrorStage,
    schedule_build_return::ScheduleBuildReturn, task_input::TaskInput,
  },
  watcher_event_handler::WatcherEventHandler,
};

enum DebounceWaitResult {
  Message(Option<CoordinatorMsg>),
  Timeout,
}

async fn wait_for_debounce_input(
  rx: &mut CoordinatorReceiver,
  timeout: impl Future<Output = ()>,
) -> DebounceWaitResult {
  let timeout = timeout.fuse();
  pin_mut!(timeout);
  // Biased: a message already queued wins over a due deadline, so every part of
  // an OS notification that is already in the channel joins this batch.
  select_biased! {
    message = rx.next() => DebounceWaitResult::Message(message),
    () = timeout => DebounceWaitResult::Timeout,
  }
}

/// Merge a new change kind into the accumulated changes for a path.
///
/// Mirrors `rolldown_watcher`'s kind consolidation rules:
/// - `Create` + `Update` -> `Create`
/// - `Create` + `Delete` -> removed (cancel out)
/// - `Delete` + `Create` -> `Update`
/// - all other pairs -> new kind wins
fn merge_change_kind(
  changes: &mut FxIndexMap<PathBuf, WatcherChangeKind>,
  path: PathBuf,
  new_kind: WatcherChangeKind,
) {
  if let Some(old_kind) = changes.get(&path).copied() {
    match (old_kind, new_kind) {
      (WatcherChangeKind::Create, WatcherChangeKind::Update) => {}
      (WatcherChangeKind::Create, WatcherChangeKind::Delete) => {
        changes.swap_remove(&path);
      }
      (WatcherChangeKind::Delete, WatcherChangeKind::Create) => {
        changes.insert(path, WatcherChangeKind::Update);
      }
      _ => {
        changes.insert(path, new_kind);
      }
    }
  } else {
    changes.insert(path, new_kind);
  }
}

/// BundleCoordinator - coordinates build tasks and manages initial build state
pub struct BundleCoordinator {
  bundler: Arc<Mutex<Bundler>>,
  ctx: SharedDevContext,
  rx: CoordinatorReceiver,
  watcher: Arc<StdMutex<FsWatcher>>,
  /// The bundler's `cwd`, which the `watch.include` / `watch.exclude` patterns are
  /// relative to.
  cwd: PathBuf,
  /// Tracks the state of the initial build
  state: CoordinatorState,
  /// File changes buffered during the active trailing debounce window
  pending_watch_events: FxIndexMap<PathBuf, WatcherChangeKind>,
  /// Trailing deadline for `pending_watch_events` (`Some` iff non-empty)
  debounce_deadline: Option<Instant>,
  /// File changes that arrived during initial build
  queued_file_changes_waited_for_full_build: FxIndexMap<PathBuf, WatcherChangeKind>,
  /// Build state - managed directly by coordinator
  queued_tasks: VecDeque<TaskInput>,
  has_stale_bundle_output: bool,
  current_bundling_future: Option<BundlingFuture>,
}

impl BundleCoordinator {
  pub fn new(
    bundler: Arc<Mutex<Bundler>>,
    ctx: SharedDevContext,
    rx: CoordinatorReceiver,
    watcher: Arc<StdMutex<FsWatcher>>,
    cwd: PathBuf,
  ) -> Self {
    Self {
      bundler,
      ctx,
      rx,
      watcher,
      cwd,
      state: CoordinatorState::Initialized,
      pending_watch_events: FxIndexMap::default(),
      debounce_deadline: None,
      queued_file_changes_waited_for_full_build: FxIndexMap::default(),
      // Initialize build state with initial build task
      queued_tasks: VecDeque::from([]),
      has_stale_bundle_output: true,
      current_bundling_future: None,
    }
  }

  /// Create a watcher event handler that sends file change events to this coordinator
  pub fn create_watcher_event_handler(coordinator_tx: CoordinatorSender) -> WatcherEventHandler {
    WatcherEventHandler { coordinator_tx }
  }

  /// Run the coordinator message loop
  pub async fn run(mut self) {
    match self.state {
      CoordinatorState::Initialized => {
        // Start with initial build
        self.queued_tasks.push_back(TaskInput::FullBuild);
        // FIXME: hyf0: doesn't feel right to set state here before scheduling build
        self.set_initial_build_state(CoordinatorState::Idle);
        self.schedule_build_if_stale().await;
      }
      _ => {
        tracing::error!(
          "[BundleCoordinator] started in unexpected state and was terminated\n - state: {:?}",
          self.state
        );
        return;
      }
    }
    tracing::trace!("[BundleCoordinator] starts running\n - state: {:?}", self.state);
    loop {
      let msg = match self.debounce_deadline {
        Some(deadline) => {
          match wait_for_debounce_input(&mut self.rx, rolldown_utils::time::sleep_until(deadline))
            .await
          {
            DebounceWaitResult::Message(msg) => msg,
            DebounceWaitResult::Timeout => {
              self.flush_pending_watch_events().await;
              continue;
            }
          }
        }
        None => self.rx.next().await,
      };
      let Some(msg) = msg else {
        break;
      };
      tracing::trace!("[BundleCoordinator] received message\n - message: {msg:#?}");
      match msg {
        CoordinatorMsg::WatchEvent(watch_event) => {
          self.handle_watch_event(watch_event).await;
        }
        CoordinatorMsg::BundleCompleted {
          error_stage,
          has_generated_bundle_output,
          hmr_stage_watch_files,
        } => {
          self
            .handle_bundle_completed(
              error_stage,
              has_generated_bundle_output,
              hmr_stage_watch_files.as_deref(),
            )
            .await;
        }
        #[cfg(feature = "testing")]
        CoordinatorMsg::ScheduleBuildIfStale { reply } => {
          self.flush_pending_watch_events().await;
          let result = self.schedule_build_if_stale().await;
          let _ = reply.send(result);
        }
        CoordinatorMsg::GetState { reply } => {
          let status = self.create_state_snapshot();
          let _ = reply.send(status);
        }
        CoordinatorMsg::EnsureLatestBundleOutput { reply } => {
          let result = self.ensure_latest_bundle_output().await;
          let _ = reply.send(result);
        }
        CoordinatorMsg::TriggerFullBuild => {
          self.trigger_full_build().await;
        }
        #[cfg(feature = "testing")]
        CoordinatorMsg::GetWatchedFiles { reply } => {
          let result = self
            .watcher
            .lock()
            .map(|watcher| {
              watcher.watched_paths().map(|path| path.to_string_lossy().into_owned()).collect()
            })
            .unwrap_or_default();
          let _ = reply.send(result);
        }
        CoordinatorMsg::LazyCompiled { watch_files, recover_lost_update, reply } => {
          // Watch the files the lazy scan loaded, so later edits to them trigger updates. Take
          // them from the list the message carries, not from the latest build: a build that
          // started after the scan has a new list without them, and no later build loads these
          // cached modules again.
          let changed_since_read = self.register_watch_files([&*watch_files]);
          // `render_patch` returns the lazy payload only after this reply.
          // See internal-docs/dev-engine/implementation.md §15.
          let _ = reply.send(());

          // Only a lost HMR update asks for a build. A lazy route needs none, because no page
          // loads it from the build output.
          if recover_lost_update {
            self.queue_lost_update_recovery().await;
          }
          self.handle_file_changes(changed_since_read).await;
        }
        CoordinatorMsg::RecoverLostHmrUpdate => {
          self.queue_lost_update_recovery().await;
        }
        CoordinatorMsg::Close => {
          self.pending_watch_events.clear();
          self.debounce_deadline = None;
          // Wait for any running bundling task to complete before exiting
          // to avoid the task panicking when it tries to send BundleCompleted
          if let Some(bundling_future) = self.current_bundling_future.take() {
            bundling_future.await;
          }
          break;
        }
      }
    }
  }

  /// Queues the task that recovers from a lost HMR update. Every task checks
  /// `Bundler::has_lost_hmr_update` when it starts, and then sends `FullReload` and runs a full
  /// build (`BundlingTask::run_inner`). So a queued task of any kind already recovers, and only
  /// an empty queue needs a new one. The new task is an empty `Rebuild`, not a `FullBuild`: if a
  /// running task recovers first, the `Rebuild` costs only a partial rebuild with no changes. A
  /// queued `FullBuild` would also absorb the next `Hmr` task, and no update would go out for
  /// its files. While a task runs, the queued task starts when that task completes
  /// (`handle_bundle_completed`).
  /// See internal-docs/dev-engine/implementation.md ("The lost-update window").
  async fn queue_lost_update_recovery(&mut self) {
    if self.queued_tasks.is_empty() {
      self.queued_tasks.push_back(TaskInput::Rebuild { changed_files: FxIndexMap::default() });
    }
    self.has_stale_bundle_output = true;
    let _ = self.schedule_build_if_stale().await;
  }

  /// Handle file change events from watcher.
  ///
  /// When debouncing is enabled (`use_debounce && debounce_delay > 0`), events are
  /// accumulated with kind consolidation behind a single shared trailing deadline so
  /// multi-file edits land in one batch.
  ///
  /// See `internal-docs/dev-engine/implementation.md` ("From fs event to queued task").
  async fn handle_watch_event(&mut self, events: Vec<FsEvent>) {
    if events.is_empty() {
      return;
    }

    if !self.ctx.options.use_debounce || self.ctx.options.debounce_delay == 0 {
      let mut changed_files = FxIndexMap::default();
      for event in events {
        merge_change_kind(&mut changed_files, event.path, event.kind);
      }
      self.handle_file_changes(changed_files).await;
      return;
    }

    for event in events {
      merge_change_kind(&mut self.pending_watch_events, event.path, event.kind);
    }
    if self.pending_watch_events.is_empty() {
      self.debounce_deadline = None;
    } else {
      self.debounce_deadline =
        Some(Instant::now() + Duration::from_millis(self.ctx.options.debounce_delay));
    }
  }

  /// Flush any debounced watch events immediately into the coordinator queue.
  async fn flush_pending_watch_events(&mut self) {
    self.debounce_deadline = None;
    if self.pending_watch_events.is_empty() {
      return;
    }
    let changed_files = std::mem::take(&mut self.pending_watch_events);
    self.handle_file_changes(changed_files).await;
  }

  /// Handle file changes based on initial build state
  async fn handle_file_changes(&mut self, changed_files: FxIndexMap<PathBuf, WatcherChangeKind>) {
    if changed_files.is_empty() {
      return;
    }

    match self.state {
      // If initial build in progress, queue the file changes
      CoordinatorState::FullBuildInProgress => {
        for (path, kind) in changed_files {
          merge_change_kind(&mut self.queued_file_changes_waited_for_full_build, path, kind);
        }
      }
      CoordinatorState::Idle | CoordinatorState::InProgress => {
        let task_input = if self.ctx.options.rebuild_strategy.is_always() {
          TaskInput::HmrRebuild { changed_files }
        } else {
          TaskInput::Hmr { changed_files }
        };

        self.queued_tasks.push_back(task_input);

        let _ = self.schedule_build_if_stale().await;
      }
      CoordinatorState::Failed { last_error_stage } => {
        // Mental model: if the file is edited twice and the first edit was invalid,
        // we treat the second edit as the only edit and follow the usual flow.
        //
        // Recovery choice (per Design principles §3 corollary): a Rebuild-stage
        // failure left the bundle output stale w.r.t. source, so the recovery
        // task must include a rebuild. An Hmr-stage failure (incl. watch_change
        // hook) is recoverable by re-running the Hmr task alone, which becomes a
        // full build when the failed update already merged its edit (`run_inner`).
        let force_rebuild = matches!(last_error_stage, ErrorStage::Rebuild);
        let task_input = if force_rebuild || self.ctx.options.rebuild_strategy.is_always() {
          TaskInput::HmrRebuild { changed_files }
        } else {
          TaskInput::Hmr { changed_files }
        };

        self.queued_tasks.push_back(task_input);

        let _ = self.schedule_build_if_stale().await;
      }
      CoordinatorState::FullBuildFailed => {
        tracing::warn!(
          "[BundleCoordinator] received file changes while in FullBuildFailed state - scheduling full build"
        );
        // Clear the queued file changes - they'll be picked up by the full build
        self.queued_file_changes_waited_for_full_build.clear();
        self.queued_tasks.push_back(TaskInput::FullBuild);
        let _ = self.schedule_build_if_stale().await;
      }
      CoordinatorState::Initialized => {
        // Should not receive file changes in Initialized state
        tracing::error!(
          "[BundleCoordinator] received file changes in Initialized state - ignoring"
        );
      }
    }
  }

  /// Handle build completion notification
  async fn handle_bundle_completed(
    &mut self,
    error_stage: Option<ErrorStage>,
    has_generated_bundle_output: bool,
    hmr_stage_watch_files: Option<&WatchFiles>,
  ) {
    match self.state {
      CoordinatorState::Initialized
      | CoordinatorState::Failed { .. }
      | CoordinatorState::FullBuildFailed
      | CoordinatorState::Idle => {
        tracing::error!(
          "[BundleCoordinator] received bundle completed in unexpected state and was ignored\n - state: {:?}",
          self.state
        );
      }
      CoordinatorState::FullBuildInProgress => {
        self.current_bundling_future = None;

        // Even if the build failed, update the watch paths
        // so that a new full build is triggered by the change for those files
        let changed_since_read = self.update_watch_paths(hmr_stage_watch_files).await;
        // The watcher did not see these changes, but they count as changes during the build.
        self.queued_file_changes_waited_for_full_build.extend(changed_since_read);

        if error_stage.is_some() {
          // FullBuildFailed always recovers via a full build, so the originating stage is not
          // tracked.
          self.set_initial_build_state(CoordinatorState::FullBuildFailed);
          self.has_stale_bundle_output = true;
          // A change during the failed build may be its fix, so it starts the next full build.
          let queued_changes = std::mem::take(&mut self.queued_file_changes_waited_for_full_build);
          self.handle_file_changes(queued_changes).await;
        } else {
          // A task queued while the full build ran has not run yet.
          self.has_stale_bundle_output = !self.queued_tasks.is_empty();

          self.set_initial_build_state(CoordinatorState::Idle);
          // The file changes queue behind the tasks queued during the full build.
          if !self.queued_file_changes_waited_for_full_build.is_empty() {
            let queued_changes =
              std::mem::take(&mut self.queued_file_changes_waited_for_full_build);
            self.handle_file_changes(queued_changes).await;
          }
        }
        // Start the tasks queued while the full build ran (a lost-update recovery, the rebuild
        // of a lazy compile, a manual full build), also after a failure. Each runs once. Only a
        // change during the build queues a task here, so a failing full build does not repeat
        // itself. With an empty queue nothing runs, and after a failure the next file change
        // starts the full build.
        if !self.queued_tasks.is_empty() {
          let _ = self.schedule_build_if_stale().await;
        }
      }
      CoordinatorState::InProgress => {
        // Clear current build
        self.current_bundling_future = None;

        // Register any new files this task pulled into `watch_files`
        // (e.g. an edit that introduced a new transitive import).
        let changed_since_read = self.update_watch_paths(hmr_stage_watch_files).await;

        if let Some(stage) = error_stage {
          self.set_initial_build_state(CoordinatorState::Failed { last_error_stage: stage });
          self.has_stale_bundle_output = true;
        } else {
          self.has_stale_bundle_output = !has_generated_bundle_output;

          self.set_initial_build_state(CoordinatorState::Idle);
        }
        self.handle_file_changes(changed_since_read).await;
        // Succeed or fail, always try to schedule next build as it might fix the error
        let _ = self.schedule_build_if_stale().await;
      }
    }
  }

  /// Schedule a build to consume pending changed files
  #[expect(clippy::unused_async)]
  async fn schedule_build_if_stale(&mut self) -> Option<ScheduleBuildReturn> {
    tracing::trace!("[BundleCoordinator] scheduling build if stale\n - state: {:?}", self.state);
    match self.state {
      CoordinatorState::Initialized => {
        tracing::error!(
          "[BundleCoordinator] cannot schedule build when in Initialized state - coordinator misused\n - state: {:?}",
          self.state
        );
        None
      }

      CoordinatorState::FullBuildInProgress | CoordinatorState::InProgress => {
        tracing::trace!(
          "[BundleCoordinator] found running build - skipping scheduling\n - state: {:?}",
          self.state
        );
        // If there's build running, it will be responsible to handle new changed files.
        // So, we only need to wait for the latest build to finish.
        Some(ScheduleBuildReturn { future: self.current_bundling_future.clone().unwrap() })
      }
      CoordinatorState::Idle
      | CoordinatorState::FullBuildFailed
      | CoordinatorState::Failed { .. } => {
        if let Some(mut task_input) = self.queued_tasks.pop_front() {
          tracing::trace!(
            "[BundleCoordinator] scheduling new build task\n - state: {:?}\n - task_input: {task_input:#?}",
            self.state
          );
          let mut merged_task_count = 0;
          // Merge mergeable task inputs into one.
          while let Some(peeked) = self.queued_tasks.pop_front() {
            if task_input.is_mergeable_with(&peeked) {
              task_input.merge_with(peeked);
              merged_task_count += 1;
            } else {
              self.queued_tasks.push_front(peeked);
              break;
            }
          }
          if merged_task_count > 0 {
            tracing::trace!(
              "[BundleCoordinator] merged {merged_task_count} extra tasks into one\n - merged_task_input: {task_input:#?}"
            );
          }

          let bundling_task =
            BundlingTask::new(task_input, Arc::clone(&self.bundler), Arc::clone(&self.ctx));
          if bundling_task.input.requires_full_rebuild() {
            self.set_initial_build_state(CoordinatorState::FullBuildInProgress);
          } else {
            self.set_initial_build_state(CoordinatorState::InProgress);
          }
          let bundling_future = (Box::pin(bundling_task.run()) as PinBoxSendStaticFuture).shared();
          spawn_detached(bundling_future.clone());

          self.current_bundling_future = Some(bundling_future.clone());

          Some(ScheduleBuildReturn { future: bundling_future })
        } else {
          tracing::trace!(
            "[BundleCoordinator] doesn't have any build to schedule\n - state: {:?}",
            self.state
          );
          None
        }
      }
    }
  }

  /// Ensure latest bundle output is available
  /// Returns Some(EnsureLatestBundleOutputReturn) if there's a build to wait for, None if output is already fresh
  async fn ensure_latest_bundle_output(&mut self) -> Option<EnsureLatestBundleOutputReturn> {
    tracing::trace!("[BundleCoordinator] is ensuring latest bundle output");
    self.flush_pending_watch_events().await;
    match self.state {
      CoordinatorState::Initialized => {
        tracing::warn!(
          "[BundleCoordinator] cannot ensure latest bundle output when in Initialized state - coordinator misused\n - state: {:?}",
          self.state
        );
        None
      }
      CoordinatorState::Idle => {
        if self.queued_tasks.is_empty() {
          if self.has_stale_bundle_output {
            tracing::trace!(
              "[BundleCoordinator] output is stale, scheduling build to ensure latest output"
            );
            self
              .queued_tasks
              .push_back(TaskInput::Rebuild { changed_files: FxIndexMap::default() });
            let schedule_result = self.schedule_build_if_stale().await;
            schedule_result.map(|ret| EnsureLatestBundleOutputReturn {
              future: ret.future,
              is_ensure_latest_bundle_output_future: true,
            })
          } else {
            tracing::trace!(
              "[BundleCoordinator] output is fresh, no build needed to ensure latest output"
            );
            None
          }
        } else {
          let schedule_result = self.schedule_build_if_stale().await;
          schedule_result.map(|ret| EnsureLatestBundleOutputReturn {
            future: ret.future,
            is_ensure_latest_bundle_output_future: false,
          })
        }
      }
      CoordinatorState::FullBuildInProgress | CoordinatorState::InProgress => {
        tracing::trace!("[BundleCoordinator] found running build and end ensuring");
        // If there's a build running, return its future
        Some(EnsureLatestBundleOutputReturn {
          future: self.current_bundling_future.clone().unwrap(),
          is_ensure_latest_bundle_output_future: false,
        })
      }
      CoordinatorState::FullBuildFailed | CoordinatorState::Failed { .. } => {
        // Don't auto-retry — without file changes the same error would recur.
        // Recovery is driven by file change events from the watcher (see handle_file_changes).
        None
      }
    }
  }

  /// Unconditionally schedule a full build, regardless of current state.
  /// Used for explicit manual retry (e.g., dev server `r` signal).
  async fn trigger_full_build(&mut self) {
    self.pending_watch_events.clear();
    self.debounce_deadline = None;
    self.queued_file_changes_waited_for_full_build.clear();
    self.queued_tasks.clear();
    self.queued_tasks.push_back(TaskInput::FullBuild);
    self.schedule_build_if_stale().await;
  }

  /// Get current build status - atomic operation that doesn't block
  fn create_state_snapshot(&self) -> CoordinatorStateSnapshot {
    let last_build_errored =
      matches!(self.state, CoordinatorState::Failed { .. } | CoordinatorState::FullBuildFailed);
    let last_error_stage = match self.state {
      CoordinatorState::Failed { last_error_stage } => Some(last_error_stage),
      _ => None,
    };
    CoordinatorStateSnapshot {
      running_future: self.current_bundling_future.clone(),
      last_build_errored,
      last_error_stage,
      has_stale_output: self.has_stale_bundle_output || !self.pending_watch_events.is_empty(),
    }
  }

  fn set_initial_build_state(&mut self, new_state: CoordinatorState) {
    self.state = new_state;
  }

  /// Watch the files a finished task loaded: the latest build's list, and the list its HMR
  /// stage wrote to when its rebuild replaced that list. The rebuild does not load again the
  /// modules the HMR stage cached, so the latest list can miss them.
  ///
  /// The bundler lock is held only to take the list. Registering walks every watched file
  /// (several ms in a large app), and lazy compiles wait for the same lock.
  ///
  /// Returns the files that changed since the task read them. See `register_watch_files`.
  async fn update_watch_paths(
    &self,
    hmr_stage_watch_files: Option<&WatchFiles>,
  ) -> FxIndexMap<PathBuf, WatcherChangeKind> {
    let latest = Arc::clone(self.bundler.lock().await.watch_files());
    self.register_watch_files(hmr_stage_watch_files.into_iter().chain([&*latest]))
  }

  /// Add the files of `watch_files` lists to the watcher in one batch, filtered by
  /// `watch.include` / `watch.exclude`.
  ///
  /// A task reads a file before the file is watched, so the watcher does not report an edit made
  /// in between. Returns the newly watched files that changed since their list stamped them: the
  /// caller handles them like watcher events. See internal-docs/watch-mode/implementation.md
  /// ("Edits between the read and the watch").
  fn register_watch_files<'a>(
    &self,
    watch_files: impl IntoIterator<Item = &'a WatchFiles>,
  ) -> FxIndexMap<PathBuf, WatcherChangeKind> {
    let lists = watch_files.into_iter().collect::<Vec<_>>();
    let new_paths = match self.watch_new_paths(&lists) {
      Ok(new_paths) => new_paths,
      Err(err) => {
        tracing::error!("[BundleCoordinator] failed to watch files: {err:?}");
        return FxIndexMap::default();
      }
    };
    // With the watcher off, no change reaches the engine, so these do not either.
    if self.ctx.options.disable_watcher {
      return FxIndexMap::default();
    }
    // One stat per new path. In parallel, because the first build adds every file.
    new_paths
      .into_par_iter()
      .filter_map(|path| {
        let key = path.to_str()?;
        let kind = lists.iter().find(|list| list.contains(key))?.change_since_added(key)?;
        Some((path, kind))
      })
      .collect::<Vec<_>>()
      .into_iter()
      .collect()
  }

  /// Watches the files of `lists`. Returns the paths that were not watched before.
  fn watch_new_paths(&self, lists: &[&WatchFiles]) -> BuildResult<Vec<PathBuf>> {
    let cwd = self.cwd.to_string_lossy();

    let include = self.ctx.options.watch_include.as_deref();
    let exclude = self.ctx.options.watch_exclude.as_deref();

    let mut watcher = self.watcher.lock().ok().context("Failed to acquire watcher lock")?;
    watcher.watch_paths(
      lists
        .iter()
        .flat_map(|list| list.files().into_iter().map(|file| PathBuf::from(file.as_str()))),
      |path| pattern_filter::filter(exclude, include, &path.to_string_lossy(), &cwd).inner(),
    )
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn merge_change_kind_consolidates_pairs() {
    let mut changes = FxIndexMap::default();

    // Create + Update -> Create
    merge_change_kind(&mut changes, PathBuf::from("a.js"), WatcherChangeKind::Create);
    merge_change_kind(&mut changes, PathBuf::from("a.js"), WatcherChangeKind::Update);
    assert_eq!(changes.get(&PathBuf::from("a.js")), Some(&WatcherChangeKind::Create));

    // Create + Delete -> removed
    merge_change_kind(&mut changes, PathBuf::from("b.js"), WatcherChangeKind::Create);
    merge_change_kind(&mut changes, PathBuf::from("b.js"), WatcherChangeKind::Delete);
    assert!(!changes.contains_key(&PathBuf::from("b.js")));

    // Delete + Create -> Update
    merge_change_kind(&mut changes, PathBuf::from("c.js"), WatcherChangeKind::Delete);
    merge_change_kind(&mut changes, PathBuf::from("c.js"), WatcherChangeKind::Create);
    assert_eq!(changes.get(&PathBuf::from("c.js")), Some(&WatcherChangeKind::Update));

    // Update + Delete -> Delete
    merge_change_kind(&mut changes, PathBuf::from("d.js"), WatcherChangeKind::Update);
    merge_change_kind(&mut changes, PathBuf::from("d.js"), WatcherChangeKind::Delete);
    assert_eq!(changes.get(&PathBuf::from("d.js")), Some(&WatcherChangeKind::Delete));
  }
}
