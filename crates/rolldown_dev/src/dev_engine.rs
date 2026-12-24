use std::sync::{Arc, Mutex as StdMutex, atomic::Ordering};

use anyhow::Context;
use async_lock::Mutex;
use futures::channel::mpsc::unbounded;
use futures::{FutureExt, future::Shared};
#[cfg(feature = "testing")]
use rolldown_common::WatcherChangeKind;
use rolldown_common::{ClientHave, ClientHaveError, HmrPatch, HmrPullResponse};
use rolldown_error::{BuildResult, ResultExt};
use rolldown_fs_watcher::{FsWatcher, FsWatcherConfig};
use rolldown_utils::futures::try_spawn;
#[cfg(feature = "testing")]
use rustc_hash::FxHashSet;

use rolldown::{
  Bundler, BundlerBuilder, BundlerConfig, NormalizedBundlerOptions, plugin::WatchFiles,
};

use crate::{
  BundleOutput, DevOptions,
  bundle_coordinator::BundleCoordinator,
  dev_context::{DevContext, PinBoxSendStaticFuture},
  normalize_dev_options,
  type_aliases::CoordinatorSender,
  types::{
    coordinator_msg::CoordinatorMsg, coordinator_state_snapshot::CoordinatorStateSnapshot,
    error_stage::ErrorStage,
  },
};

#[cfg(feature = "testing")]
use rolldown_utils::indexmap::FxIndexMap;
#[cfg(feature = "testing")]
use std::path::PathBuf;

type CoordinatorTaskResult = Result<(), Arc<str>>;

pub struct CoordinatorState {
  coordinator: Option<BundleCoordinator>,
  handle: Option<Shared<PinBoxSendStaticFuture<CoordinatorTaskResult>>>,
}

pub struct DevEngine {
  coordinator_sender: CoordinatorSender,
  bundler: Arc<Mutex<Bundler>>,
  /// Shared dev context, kept so out-of-coordinator entry points (e.g.
  /// `render_patch`) can reach `options.on_additional_assets`.
  dev_context: Arc<DevContext>,
  coordinator_state: Mutex<CoordinatorState>,
  /// Live handle to the plugin-facing module infos — the same map plugin contexts read.
  /// Full builds clear it in place (the `Arc` identity is stable), so lock-free reads
  /// here always observe the latest build. Powers the engine-level module queries.
  module_infos: rolldown_common::SharedModuleInfoDashMap,
  module_side_effects_overrides: rolldown_common::SharedModuleSideEffectsOverrides,
  /// The coordinator's watcher. Tests read it directly, without waiting for the coordinator.
  #[cfg(test)]
  watcher: Arc<StdMutex<FsWatcher>>,
}

impl DevEngine {
  pub fn new(mut config: BundlerConfig, options: DevOptions) -> BuildResult<Self> {
    // The HMR stage diffs against the scan-stage snapshot, which is only kept
    // when incremental build is on. Without it the first file change unwraps a
    // `None` snapshot and panics the worker. `prepare_build_context` already
    // forces this for `dev_mode`, but `dev()` is reachable without it.
    config.options.experimental.get_or_insert_default().incremental_build = Some(true);

    // Build the bundler from config
    let mut bundler = BundlerBuilder::default()
      .with_options(config.options)
      .with_plugins(config.plugins)
      .build()?;
    bundler.set_hmr_epoch(random_epoch());

    let normalized_options = normalize_dev_options(options);
    // The stamps find edits that the watcher missed, so without a watcher they are not needed.
    if !normalized_options.disable_watcher {
      bundler.stamp_watch_files();
    }

    let module_infos = bundler.module_infos();
    let module_side_effects_overrides = bundler.module_side_effects_overrides();
    let cwd = bundler.options().cwd.clone();
    let bundler = Arc::new(Mutex::new(bundler));

    let (coordinator_tx, coordinator_rx) = unbounded::<CoordinatorMsg>();

    let ctx = Arc::new(DevContext::new(normalized_options, coordinator_tx.clone()));

    // Debouncing runs in `BundleCoordinator` so changes across multiple files
    // share one trailing deadline (matching `rolldown_watcher`), and the fs
    // watcher never spins `notify-debouncer-full`'s polling thread while idle.
    let watcher_config = FsWatcherConfig {
      enabled: !ctx.options.disable_watcher,
      poll_interval: ctx.options.poll_interval,
      debounce_delay: ctx.options.debounce_delay,
      compare_contents_for_polling: ctx.options.compare_contents_for_polling,
      debounce_tick_rate: ctx.options.debounce_tick_rate,
      use_polling: ctx.options.use_polling,
      use_debounce: false,
      ignored: ctx.options.watch_exclude.clone(),
      cwd,
    };

    let event_handler = BundleCoordinator::create_watcher_event_handler(coordinator_tx.clone());
    let watcher = Arc::new(StdMutex::new(FsWatcher::new(event_handler, &watcher_config)?));

    let coordinator = BundleCoordinator::new(
      Arc::clone(&bundler),
      Arc::clone(&ctx),
      coordinator_rx,
      Arc::clone(&watcher),
      watcher_config.cwd,
    );

    Ok(Self {
      coordinator_sender: coordinator_tx,
      bundler,
      dev_context: Arc::clone(&ctx),
      coordinator_state: Mutex::new(CoordinatorState {
        coordinator: Some(coordinator),
        handle: None,
      }),
      module_infos,
      module_side_effects_overrides,
      #[cfg(test)]
      watcher,
    })
  }

  /// Same data the plugin-context `getModuleInfo` returns, readable from the engine
  /// handle at any time (no hook context needed).
  pub fn get_module_info(&self, module_id: &str) -> Option<Arc<rolldown_common::ModuleInfo>> {
    let info = self.module_infos.get(module_id).map(|entry| Arc::clone(entry.value()))?;
    Some(self.module_side_effects_overrides.apply_to_info(info))
  }

  pub fn get_module_ids(&self) -> Vec<arcstr::ArcStr> {
    self.module_infos.iter().map(|entry| entry.key().clone()).collect()
  }

  pub async fn run(&self) -> BuildResult<()> {
    let mut coordinator_state = self.coordinator_state.lock().await;

    // Spawn the coordinator
    let Some(coordinator) = coordinator_state.coordinator.take() else {
      // The coordinator is already running.
      return Ok(());
    };
    let join_handle = try_spawn(coordinator.run()).map_err(|(error, _)| {
      anyhow::anyhow!("DevEngine coordinator task submission failed: {error}")
    })?;
    let coordinator_handle = Box::pin(async move {
      join_handle
        .await
        .map_err(|error| Arc::<str>::from(format!("DevEngine coordinator task failed: {error}")))
    }) as PinBoxSendStaticFuture<CoordinatorTaskResult>;
    coordinator_state.handle = Some(coordinator_handle.shared());
    drop(coordinator_state);

    // Wait for initial build to complete. It's ok if the initial build fails, we just let it pass.
    // Recovering from errors is handled by other parts of the system.
    self.ensure_latest_bundle_output().await?;

    Ok(())
  }

  /// TODO: do we really need this as a public API? What's the use case?
  pub async fn wait_for_close(&self) -> BuildResult<()> {
    self.create_error_if_closed()?;

    let coordinator_state = self.coordinator_state.lock().await;
    if let Some(coordinator_handle) = coordinator_state.handle.clone() {
      if let Err(error) = coordinator_handle.await {
        return Err(anyhow::anyhow!("{error}").into());
      }
    }
    Ok(())
  }

  /// Wait for ongoing bundle to finish if there is one.
  ///
  /// If the `DevEngine` is closed while waiting, this method will return early without error.
  pub async fn wait_for_ongoing_bundle(&self) -> BuildResult<()> {
    if self.is_closed() {
      return Ok(());
    }

    let (reply_sender, reply_receiver) = futures::channel::oneshot::channel();
    if let Err(err) =
      self.coordinator_sender.unbounded_send(CoordinatorMsg::GetState { reply: reply_sender })
    {
      if self.is_closed() {
        return Ok(());
      }
      return (Err(err))
        .map_err_to_unhandleable()
        .context("DevEngine: failed to send GetState to coordinator")?;
    }

    let Ok(status) = reply_receiver.await else {
      if self.is_closed() {
        return Ok(());
      }
      return Err(anyhow::anyhow!("DevEngine: coordinator closed before responding to GetState"))?;
    };

    if let Some(bundling_future) = status.running_future {
      bundling_future.await;
    }

    Ok(())
  }

  pub async fn get_bundle_state(&self) -> BuildResult<BundleState> {
    self.create_error_if_closed()?;

    let (reply_sender, reply_receiver) = futures::channel::oneshot::channel();
    self
      .coordinator_sender
      .unbounded_send(CoordinatorMsg::GetState { reply: reply_sender })
      .map_err_to_unhandleable()
      .context(
        "DevEngine: failed to send GetState to coordinator within has_latest_bundle_output",
      )?;

    let status = reply_receiver.await.map_err_to_unhandleable().context(
      "DevEngine: coordinator closed before responding to GetStatus within get_bundle_state",
    )?;

    Ok(status.into())
  }

  /// Ensure there's latest bundle output available for browser loading/reloading scenarios.
  ///
  /// If the `DevEngine` is closed while waiting, this method will return early without error.
  pub async fn ensure_latest_bundle_output(&self) -> BuildResult<()> {
    self.create_error_if_closed()?;

    let mut loop_count = 0u32;
    loop {
      loop_count += 1;
      if loop_count > 100 {
        debug_assert!(
          false,
          "[DevEngine] ensure_latest_bundle_output has looped {loop_count} times, something is definitely wrong",
        );
        tracing::warn!(
          "[DevEngine] ensure_latest_bundle_output has looped {loop_count} times, something might be wrong",
        );
        break;
      }
      let (reply_sender, reply_receiver) = futures::channel::oneshot::channel();
      if let Err(err) = self
        .coordinator_sender
        .unbounded_send(CoordinatorMsg::EnsureLatestBundleOutput { reply: reply_sender })
      {
        if self.is_closed() {
          return Ok(());
        }
        return (Err(err))
          .map_err_to_unhandleable()
          .context("DevEngine: failed to send EnsureLatestBundleOutput to coordinator")?;
      }

      let Ok(received) = reply_receiver.await else {
        if self.is_closed() {
          return Ok(());
        }
        return Err(anyhow::anyhow!(
          "DevEngine: coordinator closed before responding to EnsureLatestBundleOutput"
        ))?;
      };

      // Wait for the build if one is running or was scheduled
      if let Some(ret) = received {
        // Either a build is ongoing, or a new build was scheduled - wait for it to complete
        ret.future.await;
        if ret.is_ensure_latest_bundle_output_future {
          break;
        }
      } else {
        break;
      }
    }

    Ok(())
  }

  pub fn trigger_full_build(&self) -> BuildResult<()> {
    self.create_error_if_closed()?;

    self
      .coordinator_sender
      .unbounded_send(CoordinatorMsg::TriggerFullBuild)
      .map_err_to_unhandleable()
      .context("DevEngine: failed to send TriggerFullBuild to coordinator")?;

    Ok(())
  }

  /// The have-set of a pull, or the reason the client must reload.
  fn pull_have(&self, bundler: &Bundler, query: &str) -> Result<ClientHave, String> {
    let session = bundler.hmr_session().lock();
    let output_generation = self.dev_context.output_generation();
    let have = match ClientHave::parse_query(query, session.num_count(), output_generation) {
      Ok(have) => have,
      Err(ClientHaveError::Malformed(reason)) => return Err(reason),
      Err(ClientHaveError::NoGeneration { epoch }) => {
        // The session's own generation passes every generation check, so only the epoch check
        // runs. A client of another engine gets that reason.
        let have = ClientHave { epoch, generation: session.generation(), ..ClientHave::default() };
        return Err(session.reload_reason(&have).unwrap_or_else(|| {
          "the query has no `g`, and no build produced an output yet".to_owned()
        }));
      }
    };
    session.reload_reason(&have).map_or(Ok(have), Err)
  }

  /// Answers a client's pull. `query` is the query string of the request (see
  /// `ClientHave::parse_query`), after the dev server resolved a have-set token (see
  /// internal-docs/hmr/design.md, "Request size"). A query with no `g` is read as of the
  /// generation of the last output. A query that does not parse gets a reload.
  ///
  /// A pull with lazy routes (`l`) compiles a route that is not in the graph yet. After such a
  /// compile merged, it delivers the assets the compile emitted, also when a later step fails,
  /// so they are servable when the payload runs. Every lazy pull that answers waits until the
  /// coordinator watches the files of the lazy scans so far, and tells it to recover a lost HMR
  /// update.
  /// See internal-docs/lazy-compilation/design.md ("Repeat Visits").
  pub async fn render_patch(&self, query: &str) -> BuildResult<HmrPullResponse<HmrPatch>> {
    self.create_error_if_closed()?;
    self.dev_context.pull_requests.fetch_add(1, Ordering::Relaxed);
    let mut bundler = self.bundler.lock().await;
    // The reload check comes before the lost update: a recovery that started, even one whose
    // full build failed, makes every older client too old. So only the first pull of each lost
    // update queues a task, and a failed full build is not retried on every pull.
    let have = match self.pull_have(&bundler, query) {
      Ok(have) => have,
      Err(reason) => return Ok(HmrPullResponse::Reload { reason }),
    };
    // The graph holds an edit that no stamp records, so a payload could mix it with modules
    // that the client already ran. Reload instead, and start the task that reloads every
    // client onto a full build. This does not loop: Vite sends the reload only after a
    // successful build. A lazy pull is served, and recovers below. See
    // internal-docs/dev-engine/implementation.md ("The lost-update window").
    if have.lazy.is_empty() && bundler.has_lost_hmr_update() {
      drop(bundler);
      let _ = self.coordinator_sender.unbounded_send(CoordinatorMsg::RecoverLostHmrUpdate);
      return Ok(HmrPullResponse::Reload { reason: "an earlier hot update failed".to_owned() });
    }
    let mut merged = false;
    let mut result = bundler.render_patch(&have, &mut merged).await;
    if have.lazy.is_empty() || matches!(result, Ok(HmrPullResponse::Reload { .. })) {
      return result;
    }

    let options = Arc::clone(bundler.options());
    let additional_output = if merged && self.dev_context.options.on_additional_assets.is_some() {
      let mut output = BundleOutput::default();
      bundler.file_emitter.add_additional_files(&mut output.assets, &mut output.warnings);
      Some(output)
    } else {
      None
    };
    let recover_lost_update = bundler.has_lost_hmr_update();
    let watch_files = Arc::clone(bundler.watch_files());
    drop(bundler);

    // The assets reach the consumer also when `on_log` throws on a warning from
    // `add_additional_files`, which has already marked those assets as emitted.
    if let Some(output) = &additional_output
      && let Err(err) = rolldown::emit_warnings(&output.warnings, &options).await
      && result.is_ok()
    {
      result = Err(err.into());
    }
    if let Some(output) = additional_output
      && !output.assets.is_empty()
      && let Some(on_additional_assets) = self.dev_context.options.on_additional_assets.as_ref()
    {
      on_additional_assets(output);
    }

    // The build output needs no rebuild for the route: pages never load a lazy route from it,
    // because every lazy `import()` calls `requestLazy`. The next build of any kind links the
    // route from the graph but leaves it out of the chunks. A lost HMR update is the exception:
    // a full build reloads every client. The scan added the files it loaded to the watch list of
    // the latest build. A new build can start before the coordinator reads this message, and its
    // list starts empty, so the message carries this list.
    // The page runs a route as soon as it gets the payload, and an edit made before the watch
    // starts is never seen, so wait until the coordinator watches the files. A pull that serves
    // the route from the graph waits too: another pull may have merged the route just before, and
    // the coordinator answers this message only after that pull's message.
    // See internal-docs/dev-engine/implementation.md §15.
    if result.is_ok() || merged || recover_lost_update {
      self.notify_lazy_compiled(watch_files, recover_lost_update).await;
    }
    result
  }

  /// Tells the coordinator that a lazy pull ran. The coordinator always watches `watch_files`,
  /// and queues a build only when `recover_lost_update` is true. Returns once the files are
  /// watched.
  async fn notify_lazy_compiled(&self, watch_files: Arc<WatchFiles>, recover_lost_update: bool) {
    let (reply, watched) = futures::channel::oneshot::channel();
    let sent = self.coordinator_sender.unbounded_send(CoordinatorMsg::LazyCompiled {
      watch_files,
      recover_lost_update,
      reply,
    });
    if sent.is_ok() {
      // After `Close`, the coordinator drops the message and its `reply`, so this await ends.
      let _ = watched.await;
    }
  }

  pub async fn close(&self) -> BuildResult<()> {
    if !self.dev_context.mark_closed() {
      return Ok(());
    }

    // Send close message to coordinator
    self.coordinator_sender.unbounded_send(CoordinatorMsg::Close)
      .map_err_to_unhandleable()
      .context("DevEngine: failed to send Close message to coordinator - coordinator may have already terminated")?;

    // Close the bundler (calls `closeBundle` plugin hook).
    // The bundler lock MUST be released before waiting for the coordinator below.
    // Otherwise we'd deadlock: the coordinator's Close handler waits for any running
    // bundling task to finish, and that task may need to acquire the bundler lock.
    let close_result = {
      let mut bundler = self.bundler.lock().await;
      bundler.close().await
    };

    // Wait for coordinator to close (coordinator handles watcher cleanup)
    let coordinator_handle = self.coordinator_state.lock().await.handle.clone();
    let coordinator_result = match coordinator_handle {
      Some(handle) => handle.await.map_err(|error| anyhow::anyhow!("{error}")),
      None => Ok(()),
    };

    self.bundler.lock().await.release_after_close();
    close_result?;
    coordinator_result?;
    Ok(())
  }

  pub fn is_closed(&self) -> bool {
    self.dev_context.is_closed()
  }

  /// Returns a clone of the shared normalized bundler options
  pub async fn bundler_options(&self) -> Arc<NormalizedBundlerOptions> {
    Arc::clone(self.bundler.lock().await.options())
  }

  #[cfg(feature = "testing")]
  pub async fn ensure_task_with_changed_files(
    &self,
    changed_files: FxIndexMap<PathBuf, WatcherChangeKind>,
  ) {
    // Create synthetic file change events to simulate real file system
    // changes. The whole step goes into ONE batch: one event per message
    // would spawn one build per file, while the future awaited below only
    // covers the first, leaving the rest racing the caller's assertions.
    let events = changed_files
      .into_iter()
      .map(|(path, kind)| rolldown_fs_watcher::FsEvent::new(path, kind))
      .collect::<Vec<_>>();

    if !events.is_empty() {
      // Send WatchEvent message to coordinator (simulates real file change)
      // The coordinator will automatically schedule a build via handle_file_changes
      let _ = self.coordinator_sender.unbounded_send(CoordinatorMsg::WatchEvent(events));
    }

    // Send ScheduleBuild to ensure WatchEvent is processed (FIFO),
    // and get the build future to wait on
    let (reply_tx, reply_rx) = futures::channel::oneshot::channel();
    let _ = self
      .coordinator_sender
      .unbounded_send(CoordinatorMsg::ScheduleBuildIfStale { reply: reply_tx });

    // Wait for the build that was triggered by the file change
    if let Ok(Some(ret)) = reply_rx.await {
      ret.future.await;
    }
  }

  #[cfg(feature = "testing")]
  pub fn bundler(&self) -> Arc<Mutex<Bundler>> {
    Arc::clone(&self.bundler)
  }

  #[cfg(feature = "testing")]
  pub async fn get_watched_files(&self) -> BuildResult<FxHashSet<String>> {
    self.create_error_if_closed()?;

    let (reply_sender, reply_receiver) = futures::channel::oneshot::channel();
    self
      .coordinator_sender
      .unbounded_send(CoordinatorMsg::GetWatchedFiles { reply: reply_sender })
      .map_err_to_unhandleable()
      .context(
        "DevEngine: failed to send GetWatchedFiles to coordinator within get_watched_files",
      )?;

    let watched_files = reply_receiver.await.map_err_to_unhandleable().context(
      "DevEngine: coordinator closed before responding to GetWatchedFiles within get_watched_files",
    )?;

    Ok(watched_files)
  }

  /// Replaces the random epoch, so snapshots stay the same between runs. Call it before
  /// `run`.
  #[cfg(feature = "testing")]
  pub async fn set_hmr_epoch_for_testing(&self, epoch: u32) {
    self.bundler.lock().await.set_hmr_epoch(epoch);
  }

  fn create_error_if_closed(&self) -> BuildResult<()> {
    if self.is_closed() {
      Err(anyhow::anyhow!("Dev engine is closed"))?;
    }
    Ok(())
  }
}

#[derive(Debug, Clone)]
pub struct BundleState {
  /// True for any error state (initial or incremental).
  pub last_build_errored: bool,
  /// The stage of the last incremental failure (`Some` only in
  /// `Failed { .. }`; `None` on success and on `FullBuildFailed`). Lets
  /// the consumer force a full rebuild on access after an `Hmr`-stage
  /// failure — see `internal-docs/dev-engine/implementation.md` §12.
  pub last_error_stage: Option<ErrorStage>,
  pub has_stale_output: bool,
}

impl From<CoordinatorStateSnapshot> for BundleState {
  fn from(snapshot: CoordinatorStateSnapshot) -> Self {
    Self {
      last_build_errored: snapshot.last_build_errored,
      last_error_stage: snapshot.last_error_stage,
      has_stale_output: snapshot.has_stale_output,
    }
  }
}

/// A different number for each engine, so a client of another engine (for example one that
/// survived a dev server restart) reloads instead of sending numbers that mean other modules.
fn random_epoch() -> u32 {
  use std::hash::BuildHasher;
  let now = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map_or(0, |duration| duration.as_nanos());
  // `RandomState::new` gives each call new random keys, so two engines in one process differ
  // too. No process id: WASI has none, and `std::process::id` panics there.
  let hash = std::collections::hash_map::RandomState::new().hash_one(now);
  // The default session has epoch 0, so never pick it.
  u32::try_from(hash >> 32).expect("the high half of a u64 fits in a u32").max(1)
}

#[cfg(test)]
mod tests {
  #[cfg(feature = "testing")]
  use std::sync::Arc;

  #[cfg(feature = "testing")]
  use futures::channel::mpsc::unbounded;
  use rolldown::{BundlerConfig, BundlerOptions};
  #[cfg(feature = "testing")]
  use rolldown_common::{HmrPatch, HmrPullResponse, HmrUpdate};
  #[cfg(feature = "testing")]
  use rolldown_error::BuildResult;

  #[cfg(feature = "testing")]
  use crate::BundleOutput;

  #[test]
  fn dev_engine_forces_incremental_build_on() {
    let engine = super::DevEngine::new(
      BundlerConfig::new(BundlerOptions::default(), vec![]),
      crate::DevOptions::default(),
    )
    .unwrap();
    assert!(
      engine.bundler.try_lock().unwrap().options().experimental.is_incremental_build_enabled()
    );
  }

  #[cfg(feature = "testing")]
  fn expect_payload<T>(response: HmrPullResponse<T>) -> T {
    match response {
      HmrPullResponse::Payload(payload) => payload,
      HmrPullResponse::Reload { reason } => panic!("unexpected reload: {reason}"),
    }
  }

  /// The query of a lazy `import()` of the module `target` (a stable id) by a client that holds
  /// nothing and knows the current generation.
  #[cfg(feature = "testing")]
  async fn lazy_query(engine: &super::DevEngine, target: &str) -> String {
    let bundler = engine.bundler.lock().await;
    let session = bundler.hmr_session().lock();
    rolldown_common::ClientHave {
      epoch: session.epoch(),
      generation: session.generation(),
      lazy: rolldown_common::HmrNumSet::from_nums([session
        .num_of(target)
        .expect("the rows of the module that imports `target` gave it a number")]),
      ..Default::default()
    }
    .to_query()
  }

  /// A lazy visit of the module `target` (a stable id) by a tab that holds nothing.
  #[cfg(feature = "testing")]
  async fn visit(engine: &super::DevEngine, target: &str) -> BuildResult<HmrPatch> {
    let query = lazy_query(engine, target).await;
    engine.render_patch(&query).await.map(expect_payload)
  }

  /// A lazy-mode engine for `main.js`, which imports `lazy.js` with `import()`. `lazy.js`
  /// imports `dep.js`. Returns the engine, the dir, and the paths of `lazy.js` and `dep.js`.
  #[cfg(feature = "testing")]
  fn lazy_watch_fixture(name: &str) -> (super::DevEngine, std::path::PathBuf, String, String) {
    use rolldown::{DevModeOptions, ExperimentalOptions};

    let dir = std::env::temp_dir().join(format!("rolldown-dev-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // The resolver returns real paths, and the temp dir can sit behind a symlink.
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("main.js"), "import('./lazy.js');\n").unwrap();
    std::fs::write(dir.join("lazy.js"), "export { dep } from './dep.js';\n").unwrap();
    std::fs::write(dir.join("dep.js"), "export const dep = 1;\n").unwrap();
    let lazy = dir.join("lazy.js").to_string_lossy().into_owned();
    let dep = dir.join("dep.js").to_string_lossy().into_owned();

    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(true), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();
    (engine, dir, lazy, dep)
  }

  /// A lazy compile adds the files it loads to the watch list of the build it runs
  /// against. A build that starts before the coordinator handles the compile's
  /// `LazyCompiled` begins with an empty list, and no later build loads those cached
  /// modules again, so the coordinator must still end up watching them.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_compile_files_stay_watched_when_a_build_starts_first() {
    use rolldown_common::ScanMode;

    let (engine, dir, lazy, dep) = lazy_watch_fixture("lazy-watch");
    engine.run().await.unwrap();
    let watched = engine.get_watched_files().await.unwrap();
    assert!(!watched.contains(&lazy) && !watched.contains(&dep), "not loaded before the compile");

    // `join` polls the compile first, so the compile takes the bundler lock first. The build
    // takes the lock when the compile releases it. The test runs on one thread, so the
    // coordinator handles `LazyCompiled` only after that, when both futures wait.
    let compile = visit(&engine, "lazy.js");
    let build = async {
      engine.bundler.lock().await.incremental_generate(ScanMode::Partial(vec![])).await.unwrap();
    };
    let (compiled, ()) = futures::future::join(compile, build).await;
    compiled.unwrap();
    engine.ensure_latest_bundle_output().await.unwrap();

    let watched = engine.get_watched_files().await.unwrap();
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(watched.contains(&lazy) && watched.contains(&dep), "{watched:#?}");
  }

  /// The page runs a lazy route as soon as it gets the code, and an edit made before the
  /// coordinator watches the route's files is never seen. So the compile returns only once
  /// they are watched.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_compile_returns_after_its_files_are_watched() {
    let (engine, dir, lazy, dep) = lazy_watch_fixture("lazy-watch-before-return");
    engine.run().await.unwrap();

    visit(&engine, "lazy.js").await.unwrap();
    // Read the watcher itself: a coordinator message would wait behind `LazyCompiled`. The
    // test runs on one thread, so the coordinator has handled `LazyCompiled` here only if
    // the compile waited for it.
    let watched = {
      let watcher = engine.watcher.lock().unwrap();
      [&lazy, &dep].map(|file| watcher.is_watched(std::path::Path::new(file)))
    };

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(watched, [true, true]);
  }

  /// A repeat visit scans nothing, but it returns only once the files of an earlier visit's scan
  /// are watched: that visit may still wait for the coordinator when the repeat visit renders.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_repeat_visit_returns_after_the_first_visit_files_are_watched() {
    let (engine, dir, lazy, dep) = lazy_watch_fixture("lazy-watch-repeat-visit");
    engine.run().await.unwrap();

    // `join` polls the first visit first, so it scans while the second visit waits for the
    // bundler lock. The test runs on one thread, so the coordinator handles the first visit's
    // `LazyCompiled` only when both visits wait.
    let first = visit(&engine, "lazy.js");
    let second = async {
      visit(&engine, "lazy.js").await.unwrap();
      let watcher = engine.watcher.lock().unwrap();
      [&lazy, &dep].map(|file| watcher.is_watched(std::path::Path::new(file)))
    };
    let (first, watched) = futures::future::join(first, second).await;
    first.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(watched, [true, true]);
  }

  /// The modules of a lazy entry are not in memory before the entry is compiled, so the compile
  /// reuses their saved results from the persistent cache, as a full scan does.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_compile_reuses_saved_results_after_a_restart() {
    use std::{
      borrow::Cow,
      sync::{Arc, Mutex},
    };

    use rolldown::{
      CacheOptions, DevModeOptions, ExperimentalOptions,
      plugin::{
        HookTransformArgs, HookTransformReturn, HookUsage, Plugin, PluginHookMeta,
        SharedTransformPluginContext,
      },
    };

    #[derive(Debug)]
    struct CountTransforms(Arc<Mutex<Vec<String>>>);
    impl Plugin for CountTransforms {
      fn name(&self) -> Cow<'static, str> {
        "count-transforms".into()
      }
      fn register_hook_usage(&self) -> HookUsage {
        HookUsage::Transform
      }
      async fn transform(
        &self,
        _ctx: SharedTransformPluginContext,
        args: &HookTransformArgs<'_>,
      ) -> HookTransformReturn {
        if !args.id.starts_with('\0') && !args.id.contains('?') {
          let file = std::path::Path::new(args.id).file_name().unwrap().to_string_lossy();
          self.0.lock().unwrap().push(file.into_owned());
        }
        Ok(None)
      }
      fn transform_meta(&self) -> Option<PluginHookMeta> {
        Some(PluginHookMeta { order: None, cache: Some(true) })
      }
    }

    let dir = std::env::temp_dir().join(format!("rolldown-dev-lazy-cache-{}", std::process::id()));
    // A failed earlier run with the same process id can leave saved results here.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("main.js"), "import('./lazy.js');\n").unwrap();
    std::fs::write(dir.join("lazy.js"), "export { dep } from './dep.js';\n").unwrap();
    std::fs::write(dir.join("dep.js"), "export const dep = 1;\n").unwrap();
    let calls = Arc::new(Mutex::new(vec![]));

    let session = async || {
      let engine = super::DevEngine::new(
        BundlerConfig::new(
          BundlerOptions {
            input: Some(vec!["./main.js".to_string().into()]),
            cwd: Some(dir.clone()),
            experimental: Some(ExperimentalOptions {
              dev_mode: Some(DevModeOptions { lazy: Some(true), ..Default::default() }),
              cache: Some(CacheOptions { dir: ".cache".into(), ..Default::default() }),
              ..Default::default()
            }),
            ..Default::default()
          },
          vec![CountTransforms::new_shared(CountTransforms(Arc::clone(&calls)))],
        ),
        crate::DevOptions {
          watch: Some(crate::DevWatchOptions {
            enabled: Some(false),
            skip_write: true,
            ..Default::default()
          }),
          ..Default::default()
        },
      )
      .unwrap();
      engine.run().await.unwrap();
      engine.ensure_latest_bundle_output().await.unwrap();
      visit(&engine, "lazy.js").await.unwrap();
      let after_first_compile = calls.lock().unwrap().len();
      // A browser reload asks for the same entry again. Its modules are in memory now, so the
      // compile reuses them and runs no hook, without reading the cache.
      visit(&engine, "lazy.js").await.unwrap();
      assert_eq!(calls.lock().unwrap().len(), after_first_compile);
      engine.close().await.unwrap();
      let mut calls = std::mem::take(&mut *calls.lock().unwrap());
      calls.sort();
      calls
    };

    let first = session().await;
    let second = session().await;
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(first, ["dep.js", "lazy.js", "main.js"]);
    // `main.js` has a dynamic import, which the lazy compilation plugin resolves without the
    // cache. `lazy.js` and `dep.js` come from the saved results.
    assert_eq!(second, ["main.js"]);
  }

  /// With `RebuildStrategy::Always` one task runs the HMR stage and then a rebuild. The HMR
  /// stage adds the files it loads to the latest build's watch list. The rebuild starts a
  /// new, empty list and does not load those cached modules again, so the coordinator must
  /// still end up watching them.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn hmr_stage_files_stay_watched_when_the_same_task_rebuilds() {
    use rolldown::{DevModeOptions, ExperimentalOptions};
    use rolldown_common::WatcherChangeKind;
    use rolldown_utils::indexmap::FxIndexMap;

    let dir =
      std::env::temp_dir().join(format!("rolldown-dev-hmr-rebuild-watch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // The resolver returns real paths, and the temp dir can sit behind a symlink.
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("main.js"), "export const main = 1;\n").unwrap();
    std::fs::write(dir.join("dep.js"), "export const dep = 1;\n").unwrap();
    let main = dir.join("main.js").to_string_lossy().into_owned();
    let dep = dir.join("dep.js").to_string_lossy().into_owned();

    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions::default()),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        rebuild_strategy: Some(crate::RebuildStrategy::Always),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();
    engine.run().await.unwrap();
    let watched = engine.get_watched_files().await.unwrap();
    assert!(watched.contains(&main) && !watched.contains(&dep), "{watched:#?}");

    std::fs::write(
      dir.join("main.js"),
      "import { dep } from './dep.js';\nexport const main = dep;\n",
    )
    .unwrap();
    engine
      .ensure_task_with_changed_files(FxIndexMap::from_iter([(
        dir.join("main.js"),
        WatcherChangeKind::Update,
      )]))
      .await;

    let watched = engine.get_watched_files().await.unwrap();
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(watched.contains(&dep), "{watched:#?}");
  }

  /// Holds the first `buildEnd` of a build until the test releases it. `buildEnd` runs after the
  /// scan, when every module file has been read.
  #[cfg(feature = "testing")]
  #[derive(Debug, Default)]
  struct HoldBuildEndPlugin {
    gate: std::sync::Mutex<
      Option<(futures::channel::oneshot::Sender<()>, futures::channel::oneshot::Receiver<()>)>,
    >,
  }

  #[cfg(feature = "testing")]
  impl rolldown::plugin::Plugin for HoldBuildEndPlugin {
    fn name(&self) -> std::borrow::Cow<'static, str> {
      "hold-build-end".into()
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
      rolldown::plugin::HookUsage::BuildEnd
    }

    async fn build_end(
      &self,
      _ctx: &rolldown::plugin::PluginContext,
      _args: Option<&rolldown::plugin::HookBuildEndArgs<'_>>,
    ) -> rolldown::plugin::HookNoopReturn {
      let gate = self.gate.lock().unwrap().take();
      if let Some((entered, release)) = gate {
        let _ = entered.send(());
        let _ = release.await;
      }
      Ok(())
    }
  }

  /// A temp dir with `files` and a dev engine whose watcher polls. The poll interval is longer
  /// than any test, so the only changes the engine sees after a watch is added are the ones it
  /// finds when it adds the watch. `files` must include `main.js`, the entry.
  #[cfg(feature = "testing")]
  fn polling_watch_fixture(
    name: &str,
    files: &[(&str, &str)],
    plugins: Vec<Arc<rolldown::plugin::Pluginable>>,
    on_hmr_updates: crate::OnHmrUpdatesCallback,
  ) -> (std::path::PathBuf, super::DevEngine) {
    use rolldown::{DevModeOptions, ExperimentalOptions};
    use rolldown_common::WatcherFileWatcherOptions;

    let dir = std::env::temp_dir().join(format!("rolldown-dev-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The resolver returns real paths, and the temp dir can sit behind a symlink.
    let dir = dunce::canonicalize(&dir).unwrap();
    for (file, content) in files {
      std::fs::write(dir.join(file), content).unwrap();
    }
    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions::default()),
            ..Default::default()
          }),
          ..Default::default()
        },
        plugins,
      ),
      crate::DevOptions {
        on_hmr_updates: Some(on_hmr_updates),
        rebuild_strategy: Some(crate::RebuildStrategy::Never),
        watch: Some(crate::DevWatchOptions {
          skip_write: true,
          watcher: Some(WatcherFileWatcherOptions {
            use_polling: Some(true),
            poll_interval: Some(600_000),
            use_debounce: Some(false),
            ..Default::default()
          }),
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();
    (dir, engine)
  }

  /// Records the changed files of every `Changed` update.
  #[cfg(feature = "testing")]
  fn record_changed_files(
    on_push: impl Fn(&[String]) + Send + Sync + 'static,
  ) -> (crate::OnHmrUpdatesCallback, Arc<std::sync::Mutex<Vec<Vec<String>>>>) {
    let pushes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let callback: crate::OnHmrUpdatesCallback = {
      let pushes = Arc::clone(&pushes);
      Arc::new(move |result| {
        if let Ok((HmrUpdate::Changed { .. }, files)) = &result {
          on_push(files);
          pushes.lock().unwrap().push(files.clone());
        }
        Box::pin(async {})
      })
    };
    (callback, pushes)
  }

  /// Waits up to 5 seconds for a `Changed` update that names `file`.
  #[cfg(feature = "testing")]
  async fn wait_for_push_of(pushes: &std::sync::Mutex<Vec<Vec<String>>>, file: &str) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
      if pushes.lock().unwrap().iter().any(|files| files.iter().any(|f| f == file)) {
        return true;
      }
      rolldown_utils::time::sleep_until(
        std::time::Instant::now() + std::time::Duration::from_millis(20),
      )
      .await;
    }
    false
  }

  /// The first build reads every file before anything is watched. An edit made after the read
  /// and before the watch is added must still reach the engine.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn an_edit_during_the_first_build_after_the_scan_is_seen() {
    let (entered_tx, entered_rx) = futures::channel::oneshot::channel();
    let (release_tx, release_rx) = futures::channel::oneshot::channel();
    let plugin = rolldown::plugin::Plugin::new_shared(HoldBuildEndPlugin {
      gate: std::sync::Mutex::new(Some((entered_tx, release_rx))),
    });
    let (on_hmr_updates, pushes) = record_changed_files(|_| {});
    let (dir, engine) = polling_watch_fixture(
      "edit-during-first-build",
      &[("main.js", "export const value = 'v0';\n")],
      vec![plugin],
      on_hmr_updates,
    );
    let main = dir.join("main.js").to_string_lossy().into_owned();

    let (run, ()) = futures::join!(engine.run(), async {
      entered_rx.await.unwrap();
      std::fs::write(dir.join("main.js"), "export const value = 'v1-edited';\n").unwrap();
      release_tx.send(()).unwrap();
    });
    run.unwrap();

    let seen = wait_for_push_of(&pushes, &main).await;
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(seen, "no update for the edit: {:?}", pushes.lock().unwrap());
  }

  /// An HMR task reads a file that an edit just imported, and the file is watched only after the
  /// task ends. An edit to it in between must still reach the engine.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn an_edit_to_a_file_that_an_hmr_task_starts_to_import_is_seen() {
    use rolldown_common::WatcherChangeKind;

    let x_path = Arc::new(std::sync::OnceLock::<std::path::PathBuf>::new());
    let (on_hmr_updates, pushes) = record_changed_files({
      let x_path = Arc::clone(&x_path);
      move |files| {
        // Edit `x.js` while the task that imports it for the first time runs.
        if files.iter().any(|f| f.ends_with("a.js")) {
          if let Some(x) = x_path.get() {
            std::fs::write(x, "export const x = 'X1-edited';\n").unwrap();
          }
        }
      }
    });
    let (dir, engine) = polling_watch_fixture(
      "edit-to-new-import",
      &[
        ("main.js", "import { a } from './a.js';\nconsole.log(a);\n"),
        ("a.js", "export const a = 'A0';\n"),
        ("x.js", "export const x = 'X0';\n"),
      ],
      vec![],
      on_hmr_updates,
    );
    let x = dir.join("x.js");
    x_path.set(x.clone()).unwrap();
    engine.run().await.unwrap();

    std::fs::write(dir.join("a.js"), "import { x } from './x.js';\nexport const a = 'A1' + x;\n")
      .unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "a.js", WatcherChangeKind::Update)).await;

    let seen = wait_for_push_of(&pushes, &x.to_string_lossy()).await;
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(seen, "no update for the edit: {:?}", pushes.lock().unwrap());
  }

  /// Its `load` reads `main.js` once, then writes a new version of it before it returns the old
  /// code: a save that lands while the hook runs.
  #[cfg(feature = "testing")]
  #[derive(Debug, Default)]
  struct EditDuringLoadPlugin {
    done: std::sync::atomic::AtomicBool,
  }

  #[cfg(feature = "testing")]
  impl rolldown::plugin::Plugin for EditDuringLoadPlugin {
    fn name(&self) -> std::borrow::Cow<'static, str> {
      "edit-during-load".into()
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
      rolldown::plugin::HookUsage::Load
    }

    async fn load(
      &self,
      _ctx: rolldown::plugin::SharedLoadPluginContext,
      args: &rolldown::plugin::HookLoadArgs<'_>,
    ) -> rolldown::plugin::HookLoadReturn {
      if !args.id.ends_with("main.js") || self.done.swap(true, std::sync::atomic::Ordering::SeqCst)
      {
        return Ok(None);
      }
      let code = std::fs::read_to_string(args.id).unwrap();
      std::fs::write(args.id, "export const value = 'v1-edited';\n").unwrap();
      Ok(Some(rolldown::plugin::HookLoadOutput { code: code.into(), ..Default::default() }))
    }
  }

  /// A `load` hook reads the file, and the user saves before the hook returns. The module has
  /// the old code, so the save must still reach the engine.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn an_edit_inside_a_load_hook_is_seen() {
    let plugin = rolldown::plugin::Plugin::new_shared(EditDuringLoadPlugin::default());
    let (on_hmr_updates, pushes) = record_changed_files(|_| {});
    let (dir, engine) = polling_watch_fixture(
      "edit-inside-load",
      &[("main.js", "export const value = 'v0';\n")],
      vec![plugin],
      on_hmr_updates,
    );
    let main = dir.join("main.js").to_string_lossy().into_owned();
    engine.run().await.unwrap();

    let seen = wait_for_push_of(&pushes, &main).await;
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(seen, "no update for the edit: {:?}", pushes.lock().unwrap());
  }

  /// With the watcher off, no build stamps its watch files: nothing compares the stamps.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn watch_files_keep_stamps_only_with_the_watcher_on() {
    let changes_after_an_edit = |engine: super::DevEngine, dir: std::path::PathBuf| async move {
      engine.run().await.unwrap();
      let main = dir.join("main.js");
      std::fs::write(&main, "export const main = 'edited';\n").unwrap();
      let change = Arc::clone(engine.bundler().lock().await.watch_files())
        .change_since_added(&main.to_string_lossy());
      engine.close().await.unwrap();
      std::fs::remove_dir_all(&dir).unwrap();
      change
    };

    let (dir, engine) = rebuild_fixture_with_files(
      "stamps-watcher-off",
      &[("main.js", "export const main = 1;\n")],
      None,
      None,
      crate::RebuildStrategy::Never,
      false,
    );
    assert_eq!(changes_after_an_edit(engine, dir).await, None);

    let (on_hmr_updates, _pushes) = record_changed_files(|_| {});
    let (dir, engine) = polling_watch_fixture(
      "stamps-watcher-on",
      &[("main.js", "export const main = 1;\n")],
      vec![],
      on_hmr_updates,
    );
    assert_eq!(
      changes_after_an_edit(engine, dir).await,
      Some(rolldown_common::WatcherChangeKind::Update)
    );
  }

  /// A temp dir with `files` and a dev engine. With `RebuildStrategy::Always` every edit also
  /// gives a new output. `files` must include `main.js`, the entry. `lazy` turns on lazy
  /// compilation.
  #[cfg(feature = "testing")]
  fn rebuild_fixture_with_files(
    name: &str,
    files: &[(&str, &str)],
    on_hmr_updates: Option<crate::OnHmrUpdatesCallback>,
    on_output: Option<crate::OnOutputCallback>,
    rebuild_strategy: crate::RebuildStrategy,
    lazy: bool,
  ) -> (std::path::PathBuf, super::DevEngine) {
    rebuild_fixture_with_plugins(
      name,
      files,
      vec![],
      on_hmr_updates,
      on_output,
      rebuild_strategy,
      lazy,
    )
  }

  /// `rebuild_fixture_with_files` with `plugins`.
  #[cfg(feature = "testing")]
  fn rebuild_fixture_with_plugins(
    name: &str,
    files: &[(&str, &str)],
    plugins: Vec<Arc<rolldown::plugin::Pluginable>>,
    on_hmr_updates: Option<crate::OnHmrUpdatesCallback>,
    on_output: Option<crate::OnOutputCallback>,
    rebuild_strategy: crate::RebuildStrategy,
    lazy: bool,
  ) -> (std::path::PathBuf, super::DevEngine) {
    use rolldown::{DevModeOptions, ExperimentalOptions};

    let dir = std::env::temp_dir().join(format!("rolldown-dev-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The resolver returns real paths, and the temp dir can sit behind a symlink.
    let dir = dunce::canonicalize(&dir).unwrap();
    for (file, content) in files {
      std::fs::write(dir.join(file), content).unwrap();
    }
    let options = BundlerOptions {
      input: Some(vec!["./main.js".to_string().into()]),
      cwd: Some(dir.clone()),
      experimental: Some(ExperimentalOptions {
        dev_mode: Some(DevModeOptions { lazy: Some(lazy), ..Default::default() }),
        ..Default::default()
      }),
      ..Default::default()
    };
    let engine = super::DevEngine::new(
      BundlerConfig::new(options, plugins),
      crate::DevOptions {
        on_hmr_updates,
        on_output,
        rebuild_strategy: Some(rebuild_strategy),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();
    (dir, engine)
  }

  /// The output code does not carry the generation, so an edit followed by its undo gives the
  /// same bytes again, and the browser can reuse the code it compiled for them. The generation
  /// comes with the output instead.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn an_undo_gives_back_the_same_output_bytes() {
    use rolldown_common::{Output, WatcherChangeKind};
    use rolldown_utils::indexmap::FxIndexMap;
    use std::sync::Mutex;

    let outputs = Arc::new(Mutex::new(Vec::new()));
    let on_output = {
      let outputs = Arc::clone(&outputs);
      Arc::new(move |result: BuildResult<BundleOutput>| {
        let output = result.unwrap();
        let entry = output
          .assets
          .iter()
          .find_map(|asset| match asset {
            Output::Chunk(chunk) if chunk.is_entry => Some(chunk.code.clone()),
            _ => None,
          })
          .unwrap();
        outputs.lock().unwrap().push((entry, output.hmr_generation));
      }) as crate::OnOutputCallback
    };
    let (dir, engine) = rebuild_fixture_with_files(
      "undo-same-bytes",
      &[
        ("main.js", "import { value } from './dep.js';\nconsole.log(value);\n"),
        ("dep.js", "export const value = 1;\n"),
      ],
      None,
      Some(on_output),
      crate::RebuildStrategy::Always,
      false,
    );
    engine.run().await.unwrap();

    for content in ["export const value = 2;\n", "export const value = 1;\n"] {
      std::fs::write(dir.join("dep.js"), content).unwrap();
      engine
        .ensure_task_with_changed_files(FxIndexMap::from_iter([(
          dir.join("dep.js"),
          WatcherChangeKind::Update,
        )]))
        .await;
    }
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let outputs = outputs.lock().unwrap();
    let generations = outputs.iter().map(|(_, generation)| *generation).collect::<Vec<_>>();
    assert_eq!(generations, [Some(0), Some(1), Some(2)]);
    assert!(outputs[0].0.contains("registerGraph"), "{}", outputs[0].0);
    assert_ne!(outputs[0].0, outputs[1].0);
    assert_eq!(outputs[0].0, outputs[2].0);
  }

  /// A dev engine with `RebuildStrategy::Always` and lazy compilation. `main.js` imports
  /// `dep.js` and `import('./lazy.js')`. Each output goes into `events` as `"output"`, or as
  /// `"error"` when the build failed.
  #[cfg(feature = "testing")]
  struct PullWaitFixture {
    dir: std::path::PathBuf,
    engine: Arc<super::DevEngine>,
    events: Arc<std::sync::Mutex<Vec<&'static str>>>,
    push_rx: futures::channel::mpsc::UnboundedReceiver<HmrUpdate>,
  }

  #[cfg(feature = "testing")]
  impl PullWaitFixture {
    /// `handled` gives, for each push, the future that ends when the consumer handled it.
    async fn new(
      name: &str,
      handled: impl Fn() -> crate::HmrUpdatesHandled + Send + Sync + 'static,
    ) -> Self {
      let events = Arc::new(std::sync::Mutex::new(Vec::new()));
      let (push_tx, push_rx) = unbounded();
      let on_hmr_updates = Arc::new(move |result: BuildResult<(HmrUpdate, Vec<String>)>| {
        push_tx.unbounded_send(result.unwrap().0).unwrap();
        handled()
      }) as crate::OnHmrUpdatesCallback;
      let on_output = {
        let events = Arc::clone(&events);
        Arc::new(move |result: BuildResult<BundleOutput>| {
          events.lock().unwrap().push(if result.is_ok() { "output" } else { "error" });
        }) as crate::OnOutputCallback
      };
      let (dir, engine) = rebuild_fixture_with_files(
        name,
        &[
          (
            "main.js",
            "import { value } from './dep.js';\nconsole.log(value);\nimport('./lazy.js');\n",
          ),
          ("dep.js", "export const value = 1;\n"),
          ("lazy.js", "export const lazy = 1;\n"),
        ],
        Some(on_hmr_updates),
        Some(on_output),
        crate::RebuildStrategy::Always,
        true,
      );
      engine.set_hmr_epoch_for_testing(7).await;
      engine.run().await.unwrap();
      Self { dir, engine: Arc::new(engine), events, push_rx }
    }

    /// Saves `dep.js` and starts its task. Returns the task when the task pushed its update.
    async fn edit(&mut self) -> tokio::task::JoinHandle<()> {
      use futures::StreamExt;
      use rolldown_common::WatcherChangeKind;
      use rolldown_utils::indexmap::FxIndexMap;

      std::fs::write(self.dir.join("dep.js"), "export const value = 2;\n").unwrap();
      let engine = Arc::clone(&self.engine);
      let changed = FxIndexMap::from_iter([(self.dir.join("dep.js"), WatcherChangeKind::Update)]);
      let task = tokio::spawn(async move { engine.ensure_task_with_changed_files(changed).await });
      let update = self.push_rx.next().await.unwrap();
      assert!(matches!(update, HmrUpdate::Changed { generation: 1, .. }), "{update:?}");
      task
    }

    /// The query of a client that loaded the first output and got the push.
    fn client_query() -> String {
      rolldown_common::ClientHave { epoch: 7, generation: 1, ..Default::default() }.to_query()
    }

    async fn pull_patch(&self) {
      expect_payload(self.engine.render_patch(&Self::client_query()).await.unwrap());
      self.events.lock().unwrap().push("pull");
    }

    async fn pull_lazy(&self) {
      let lazy = {
        let bundler = self.engine.bundler.lock().await;
        let num = bundler.hmr_session().lock().num_of("lazy.js").unwrap();
        rolldown_common::HmrNumSet::from_nums([num])
      };
      let query =
        rolldown_common::ClientHave { epoch: 7, generation: 1, lazy, ..Default::default() }
          .to_query();
      expect_payload(self.engine.render_patch(&query).await.unwrap());
      self.events.lock().unwrap().push("pull");
    }

    /// Closes the engine and returns the events.
    async fn finish(self) -> Vec<&'static str> {
      self.engine.close().await.unwrap();
      std::fs::remove_dir_all(&self.dir).unwrap();
      self.events.lock().unwrap().clone()
    }
  }

  /// With `RebuildStrategy::Always` the task that pushed an update rebuilds next. A client pull
  /// that arrives soon after the push is served before that rebuild, not after it.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_pull_after_the_push_runs_before_the_rebuild() {
    let mut fixture =
      PullWaitFixture::new("pull-before-rebuild", || Box::pin(std::future::ready(()))).await;
    let task = fixture.edit().await;
    fixture.pull_patch().await;
    task.await.unwrap();
    assert_eq!(fixture.finish().await, ["output", "pull", "output"]);
  }

  /// Pins the await of `HmrUpdatesHandled`: the consumer is busy for four quiet periods before
  /// it sends the push, and its pull still runs before the rebuild. The pull comes 25 ms after
  /// the consumer handled the push, so it also needs the quiet period.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn the_pull_wait_starts_when_the_consumer_handled_the_push() {
    use futures::channel::oneshot;
    use std::{sync::Mutex, time::Duration};

    let (handled_tx, handled_rx) = oneshot::channel::<()>();
    let handled_rx = Mutex::new(Some(handled_rx));
    let mut fixture = PullWaitFixture::new("pull-wait-after-handled", move || {
      let handled_rx = handled_rx.lock().unwrap().take().expect("one push");
      Box::pin(async move {
        let _ = handled_rx.await;
      })
    })
    .await;
    let task = fixture.edit().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let _ = handled_tx.send(());
    tokio::time::sleep(Duration::from_millis(25)).await;
    fixture.pull_patch().await;
    task.await.unwrap();
    assert_eq!(fixture.finish().await, ["output", "pull", "output"]);
  }

  /// Pulls six times, 20 ms apart, from when the consumer handled the push. Each pull starts
  /// the quiet period again, so all of them run before the rebuild. If a pull was not counted,
  /// the rebuild would start about 50 ms after the push, and the later pulls would wait for it.
  #[cfg(feature = "testing")]
  async fn each_pull_delays_the_rebuild(name: &str, lazy: bool) {
    use std::time::Duration;

    let mut fixture = PullWaitFixture::new(name, || Box::pin(std::future::ready(()))).await;
    let task = fixture.edit().await;
    let start = tokio::time::Instant::now();
    for i in 0..6 {
      tokio::time::sleep_until(start + Duration::from_millis(20 * i)).await;
      if lazy {
        fixture.pull_lazy().await;
      } else {
        fixture.pull_patch().await;
      }
    }
    task.await.unwrap();
    assert_eq!(
      fixture.finish().await,
      ["output", "pull", "pull", "pull", "pull", "pull", "pull", "output"]
    );
  }

  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn each_patch_request_delays_the_rebuild() {
    each_pull_delays_the_rebuild("patch-requests-delay-rebuild", false).await;
  }

  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn each_lazy_request_delays_the_rebuild() {
    each_pull_delays_the_rebuild("lazy-requests-delay-rebuild", true).await;
  }

  /// `DevEngine::close` waits for the running task, so a consumer that never handles the push
  /// must not keep `close` waiting.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn close_ends_the_wait_for_the_consumer() {
    use std::time::Duration;

    let mut fixture =
      PullWaitFixture::new("close-during-consumer-wait", || Box::pin(std::future::pending())).await;
    let task = fixture.edit().await;
    tokio::time::timeout(Duration::from_secs(5), fixture.engine.close())
      .await
      .expect("close ends without the consumer")
      .unwrap();
    task.await.unwrap();
    assert_eq!(fixture.finish().await, ["output"]);
  }

  /// A close during the pull wait skips the rebuild: no build runs on the closed bundler, and
  /// the consumer gets no output during the shutdown.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn close_during_the_pull_wait_skips_the_rebuild() {
    let mut fixture =
      PullWaitFixture::new("close-during-pull-wait", || Box::pin(std::future::ready(()))).await;
    let task = fixture.edit().await;
    fixture.engine.close().await.unwrap();
    task.await.unwrap();
    assert_eq!(fixture.finish().await, ["output"]);
  }

  /// An update that fails after the cache merge leaves the graph with an edit that no client
  /// received. The next task reloads every client onto a full build, a request from before the
  /// reload gets `Reload`, and hot updates work again after that build.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_lost_update_reloads_the_clients_onto_a_full_build() {
    use rolldown_common::{ClientHave, HmrPullResponse, HmrUpdate, WatcherChangeKind};
    use rolldown_utils::indexmap::FxIndexMap;
    use std::sync::Mutex;

    let updates = Arc::new(Mutex::new(Vec::new()));
    let on_hmr_updates = {
      let updates = Arc::clone(&updates);
      Arc::new(move |result: BuildResult<(HmrUpdate, Vec<String>)>| {
        updates.lock().unwrap().push(result.map_err(|_| ()));
        Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
      }) as crate::OnHmrUpdatesCallback
    };
    let generations = Arc::new(Mutex::new(Vec::new()));
    let on_output = {
      let generations = Arc::clone(&generations);
      Arc::new(move |result: BuildResult<BundleOutput>| {
        generations.lock().unwrap().push(result.unwrap().hmr_generation);
      }) as crate::OnOutputCallback
    };
    let (dir, engine) = rebuild_fixture_with_files(
      "lost-update",
      &[
        ("main.js", "import { value } from './dep.js';\nconsole.log(value);\n"),
        ("dep.js", "export const value = 0;\n"),
      ],
      Some(on_hmr_updates),
      Some(on_output),
      crate::RebuildStrategy::Never,
      false,
    );
    let dep = dir.join("dep.js");
    engine.set_hmr_epoch_for_testing(7).await;
    engine.run().await.unwrap();
    let edit = async |value: u32| {
      std::fs::write(&dep, format!("export const value = {value};\n")).unwrap();
      engine
        .ensure_task_with_changed_files(FxIndexMap::from_iter([(
          dep.clone(),
          WatcherChangeKind::Update,
        )]))
        .await;
      updates.lock().unwrap().pop().expect("each edit sends one update")
    };

    engine.bundler.lock().await.lose_hmr_update_for_testing();

    let (update, changed_files) = edit(2).await.unwrap();
    let HmrUpdate::FullReload { reason } = update else {
      panic!("expected a full reload, got {update:?}");
    };
    assert_eq!(reason, "an earlier hot update failed");
    assert_eq!(changed_files, [dep.to_string_lossy().into_owned()]);
    assert!(!engine.bundler.lock().await.has_lost_hmr_update());
    // The full reload is generation 1, and the full build after it carries that generation.
    assert_eq!(*generations.lock().unwrap(), [Some(0), Some(1)]);

    let from_before_the_reload = ClientHave { epoch: 7, generation: 0, ..ClientHave::default() };
    let response = engine.render_patch(&from_before_the_reload.to_query()).await.unwrap();
    assert!(matches!(response, HmrPullResponse::Reload { .. }), "{response:?}");

    // Two updates, so a successful update that leaves the flag set fails the second one.
    for (value, expected_generation) in [(3, 2), (4, 3)] {
      let (update, _) = edit(value).await.unwrap();
      assert!(
        matches!(update, HmrUpdate::Changed { generation, .. } if generation == expected_generation),
        "{update:?}"
      );
    }
    let reloaded = ClientHave { epoch: 7, generation: 3, ..ClientHave::default() };
    let response = engine.render_patch(&reloaded.to_query()).await.unwrap();
    assert!(matches!(response, HmrPullResponse::Payload(_)), "{response:?}");

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// A client that does not know the generation of its output leaves out `g`, and the engine
  /// reads the query as of the generation of its last output. The engine has no `on_output`, so
  /// it must keep that generation by itself.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_pull_with_no_generation_gets_the_generation_of_the_last_output() {
    use rolldown_common::{ClientHave, HmrNumSet, HmrPatch, HmrPullResponse, WatcherChangeKind};
    use rolldown_utils::indexmap::FxIndexMap;

    let (dir, engine) = rebuild_fixture_with_files(
      "pull-no-generation",
      &[
        ("main.js", "import { value } from './dep.js';\nconsole.log(value);\n"),
        ("dep.js", "export const value = 0;\n"),
      ],
      None,
      None,
      crate::RebuildStrategy::Never,
      false,
    );
    let dep = dir.join("dep.js");
    engine.set_hmr_epoch_for_testing(7).await;
    let pull = async |epoch: u32| {
      let executed = {
        let bundler = engine.bundler.lock().await;
        let session = bundler.hmr_session().lock();
        HmrNumSet::from_nums(["main.js", "dep.js"].iter().filter_map(|id| session.num_of(id)))
      };
      let query = ClientHave { epoch, executed, ..ClientHave::default() }.to_query();
      let query = query.replace("&g=0", "");
      assert!(!query.contains("g="), "{query}");
      engine.render_patch(&query).await.unwrap()
    };
    let expect_patch = |response: HmrPullResponse<HmrPatch>| match response {
      HmrPullResponse::Payload(HmrPatch { code, .. }) => code,
      HmrPullResponse::Reload { reason } => panic!("unexpected reload: {reason}"),
    };
    let expect_reload = |response: HmrPullResponse<HmrPatch>| match response {
      HmrPullResponse::Reload { reason } => reason,
      HmrPullResponse::Payload(_) => panic!("expected a reload"),
    };

    // No output yet. A client of another engine still learns that it belongs to another engine.
    assert_eq!(expect_reload(pull(8).await), "the client belongs to another dev engine");
    assert_eq!(
      expect_reload(pull(7).await),
      "the query has no `g`, and no build produced an output yet"
    );

    engine.run().await.unwrap();
    let code = expect_patch(pull(7).await);
    assert!(code.starts_with("const __rolldown_payload__ = __rolldown_runtime__.beginPayload(0);"));
    assert!(!code.contains("catchUp("), "{code}");

    // The update of generation 1 writes no output, so the client still runs the output of
    // generation 0 and gets the catch-up.
    let edit = async |value: u32| {
      std::fs::write(&dep, format!("export const value = {value};\n")).unwrap();
      engine
        .ensure_task_with_changed_files(FxIndexMap::from_iter([(
          dep.clone(),
          WatcherChangeKind::Update,
        )]))
        .await;
    };
    edit(1).await;
    let code = expect_patch(pull(7).await);
    assert!(
      code.contains(r#"catchUp([{gen:1,changedIds:["dep.js"],staleIds:["dep.js"]}]);"#),
      "{code}"
    );

    // An engine full reload (generation 2) makes every older client too old. Its full build
    // writes the output of generation 2, and a client of that output is served.
    engine.bundler.lock().await.lose_hmr_update_for_testing();
    edit(2).await;
    let code = expect_patch(pull(7).await);
    assert!(code.starts_with("const __rolldown_payload__ = __rolldown_runtime__.beginPayload(2);"));
    assert!(!code.contains("catchUp("), "{code}");

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  #[cfg(feature = "testing")]
  type RecordedUpdates =
    Arc<std::sync::Mutex<Vec<Result<(rolldown_common::HmrUpdate, Vec<String>), ()>>>>;
  #[cfg(feature = "testing")]
  type RecordedGenerations = Arc<std::sync::Mutex<Vec<Option<u32>>>>;

  /// `main.js` imports `dep.js`. The engine has epoch 7, and its first edit of `dep.js` pushed
  /// generation 1. Returns that update's stale ids, the pushed updates and the output
  /// generations.
  #[cfg(feature = "testing")]
  async fn pull_lost_update_fixture(
    name: &str,
  ) -> (std::path::PathBuf, super::DevEngine, Vec<String>, RecordedUpdates, RecordedGenerations) {
    use rolldown_common::{HmrUpdate, WatcherChangeKind};
    use rolldown_utils::indexmap::FxIndexMap;

    let updates: RecordedUpdates = Arc::default();
    let on_hmr_updates = {
      let updates = Arc::clone(&updates);
      Arc::new(move |result: BuildResult<(HmrUpdate, Vec<String>)>| {
        updates.lock().unwrap().push(result.map_err(|_| ()));
        Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
      }) as crate::OnHmrUpdatesCallback
    };
    let generations: RecordedGenerations = Arc::default();
    let on_output = {
      let generations = Arc::clone(&generations);
      Arc::new(move |result: BuildResult<BundleOutput>| {
        generations.lock().unwrap().push(result.unwrap().hmr_generation);
      }) as crate::OnOutputCallback
    };
    let (dir, engine) = rebuild_fixture_with_files(
      name,
      &[
        ("main.js", "import { value } from './dep.js';\nconsole.log(value);\n"),
        ("dep.js", "export const value = 0;\n"),
      ],
      Some(on_hmr_updates),
      Some(on_output),
      crate::RebuildStrategy::Never,
      false,
    );
    engine.set_hmr_epoch_for_testing(7).await;
    engine.run().await.unwrap();

    let dep = dir.join("dep.js");
    std::fs::write(&dep, "export const value = 1;\n").unwrap();
    engine
      .ensure_task_with_changed_files(FxIndexMap::from_iter([(dep, WatcherChangeKind::Update)]))
      .await;
    let update = updates.lock().unwrap().pop();
    let Some(Ok((HmrUpdate::Changed { stale_ids, generation: 1, .. }, _))) = update else {
      panic!("expected the update of generation 1, got {update:?}");
    };
    (dir, engine, stale_ids, updates, generations)
  }

  /// What a client that ran the update of generation 1 holds, and pulls for it.
  #[cfg(feature = "testing")]
  async fn have_of_update_1(
    engine: &super::DevEngine,
    stale_ids: &[String],
  ) -> rolldown_common::ClientHave {
    use rolldown_common::{ClientHave, HmrNumSet};

    let bundler = engine.bundler.lock().await;
    let session = bundler.hmr_session().lock();
    ClientHave {
      epoch: 7,
      generation: 1,
      update: HmrNumSet::from_nums(stale_ids.iter().map(|id| session.num_of(id).unwrap())),
      ..ClientHave::default()
    }
  }

  /// A client pulls an update late, after a later update was lost. The graph holds the lost
  /// edit, so the pull gets `Reload` instead of a payload with that code. The pull also starts
  /// the task that reloads every client onto a full build.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_pull_while_an_update_is_lost_reloads_every_client() {
    use rolldown_common::{HmrUpdate, WatcherChangeKind};
    use rolldown_utils::indexmap::FxIndexMap;

    let (dir, engine, stale_ids, updates, generations) =
      pull_lost_update_fixture("pull-lost-update").await;
    // The update merges the edit, and no client receives it.
    std::fs::write(dir.join("dep.js"), "export const value = 'lost';\n").unwrap();
    {
      let mut bundler = engine.bundler.lock().await;
      bundler
        .compute_hmr_update_for_file_changes(
          &FxIndexMap::from_iter([(
            dir.join("dep.js").to_string_lossy().into_owned(),
            WatcherChangeKind::Update,
          )]),
          false,
          false,
        )
        .await
        .unwrap();
      bundler.lose_hmr_update_for_testing();
    }

    let have = have_of_update_1(&engine, &stale_ids).await;
    let response = engine.render_patch(&have.to_query()).await.unwrap();
    // Wait for the task that the pull queued.
    engine.ensure_task_with_changed_files(FxIndexMap::default()).await;
    let has_lost_hmr_update = engine.bundler.lock().await.has_lost_hmr_update();
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(
      matches!(&response, HmrPullResponse::Reload { reason } if reason == "an earlier hot update failed"),
      "{response:?}"
    );
    let update = updates.lock().unwrap().pop();
    assert!(
      matches!(&update, Some(Ok((HmrUpdate::FullReload { reason }, _))) if reason == "an earlier hot update failed"),
      "{update:?}"
    );
    assert!(!has_lost_hmr_update);
    // The lost update is generation 2, and the full reload is generation 3.
    assert_eq!(*generations.lock().unwrap(), [Some(0), Some(3)]);
  }

  /// A recovery started and its full build failed, so the lost update is still pending. A pull
  /// from before the recovery gets `Reload` and queues no build: the same full build would fail
  /// again.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_pull_after_a_failed_recovery_queues_no_build() {
    use rolldown_utils::indexmap::FxIndexMap;

    let (dir, engine, stale_ids, updates, generations) =
      pull_lost_update_fixture("pull-failed-recovery").await;
    {
      let mut bundler = engine.bundler.lock().await;
      bundler.lose_hmr_update_for_testing();
      bundler.begin_hmr_full_reload();
    }

    let have = have_of_update_1(&engine, &stale_ids).await;
    let response = engine.render_patch(&have.to_query()).await.unwrap();
    engine.ensure_task_with_changed_files(FxIndexMap::default()).await;
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(
      matches!(&response, HmrPullResponse::Reload { reason } if reason.contains("too old")),
      "{response:?}"
    );
    assert!(updates.lock().unwrap().is_empty());
    assert_eq!(*generations.lock().unwrap(), [Some(0)]);
  }

  /// With `RebuildStrategy::Always` one task runs the HMR stage and then a rebuild. The
  /// `on_hmr_updates` callback runs between the two, so a save in the callback lands after the
  /// HMR stage read the file, as a save during the pull wait does. The next task must make that
  /// save stale, so the clients pull it.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_save_after_the_hmr_stage_is_the_next_update() {
    use rolldown_common::WatcherChangeKind;

    const MAIN: &str = "export const value = 1;\nimport.meta.hot.accept();\n";
    // `main.js` accepts `dep.js`, so only an interop change of `dep.js` can make `main.js` stale.
    const MAIN_ACCEPTS_DEP: &str = "import dep from './dep.js';\nexport const value = dep;\n\
      import.meta.hot.accept('./dep.js', () => {});\n";
    save_after_the_hmr_stage(SaveAfterTheHmrStage {
      name: "changed-module",
      initial: &[("main.js", MAIN)],
      first_task: &[(
        "main.js",
        "export const value = 2;\nimport.meta.hot.accept();\n",
        WatcherChangeKind::Update,
      )],
      save: Some(("main.js", "export const value = 3;\nimport.meta.hot.accept();\n")),
      second_task: ("main.js", None),
      stale_ids: [Some(&["main.js"]), Some(&["main.js"])],
      second_patch: &["value = 3"],
    })
    .await;
    // `c.js` is not in the graph when the task starts. The HMR stage adds it, so the rebuild
    // finds it in the graph and reads it again.
    save_after_the_hmr_stage(SaveAfterTheHmrStage {
      name: "new-module",
      initial: &[("main.js", MAIN)],
      first_task: &[
        (
          "main.js",
          "import './c.js';\nexport const value = 1;\nimport.meta.hot.accept();\n",
          WatcherChangeKind::Update,
        ),
        ("c.js", "export const c = 2;\nimport.meta.hot.accept();\n", WatcherChangeKind::Create),
      ],
      save: Some(("c.js", "export const c = 3;\nimport.meta.hot.accept();\n")),
      second_task: ("c.js", None),
      stale_ids: [Some(&["c.js", "main.js"]), Some(&["c.js"])],
      second_patch: &["c = 3"],
    })
    .await;
    // The save turns `dep.js` into CommonJS. A client that pulled the first update holds a
    // `main.js` that reads `dep.js` as ESM, so the second update must make `main.js` stale too.
    save_after_the_hmr_stage(SaveAfterTheHmrStage {
      name: "interop",
      initial: &[("main.js", MAIN_ACCEPTS_DEP), ("dep.js", "export default 1;\n")],
      first_task: &[("dep.js", "export default 2;\n", WatcherChangeKind::Update)],
      save: Some(("dep.js", "module.exports = 3;\n")),
      second_task: ("dep.js", None),
      stale_ids: [Some(&["dep.js"]), Some(&["dep.js", "main.js"])],
      second_patch: &[
        "__rolldown_module__.exports = 3",
        "__toESM(__rolldown_runtime__.loadExports(\"dep.js\"))",
      ],
    })
    .await;
    // The save turns `dep.js` into CommonJS and the next edit turns it back. The rebuild's
    // output rendered `main.js` against CommonJS, and a client that loads the page after the
    // rebuild runs it. So the second update must make `main.js` stale again.
    // `loadExports("dep.js")` appears only in `main.js`.
    save_after_the_hmr_stage(SaveAfterTheHmrStage {
      name: "interop-flip-back",
      initial: &[("main.js", MAIN_ACCEPTS_DEP), ("dep.js", "export default 1;\n")],
      first_task: &[("dep.js", "export default 2;\n", WatcherChangeKind::Update)],
      save: Some(("dep.js", "module.exports = 3;\n")),
      second_task: ("dep.js", Some("export default 4;\n")),
      stale_ids: [Some(&["dep.js"]), Some(&["dep.js", "main.js"])],
      second_patch: &["__rolldown_default__ = 4", "loadExports(\"dep.js\")"],
    })
    .await;
  }

  /// A rebuild that reads a module again with the content the HMR stage merged does not make the
  /// next update of that module skip the unchanged-output check.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_rebuild_without_a_save_keeps_the_unchanged_output_check() {
    use rolldown_common::WatcherChangeKind;

    save_after_the_hmr_stage(SaveAfterTheHmrStage {
      name: "no-save",
      initial: &[("main.js", "export const value = 1;\nimport.meta.hot.accept();\n")],
      first_task: &[(
        "main.js",
        "export const value = 1;\n\nimport.meta.hot.accept();\n",
        WatcherChangeKind::Update,
      )],
      save: None,
      second_task: ("main.js", Some("export const value = 1;\n\n\nimport.meta.hot.accept();\n")),
      stale_ids: [None, None],
      second_patch: &[],
    })
    .await;
  }

  /// A build that transforms a module with `FAIL_BUILD_END` in its code fails in `buildEnd`. The
  /// flag is reset on every `buildStart`, so a build fails only while it reads such a module.
  #[cfg(feature = "testing")]
  #[derive(Debug, Default)]
  struct FailBuildEndOnMarker(std::sync::atomic::AtomicBool);

  #[cfg(feature = "testing")]
  impl rolldown::plugin::Plugin for FailBuildEndOnMarker {
    fn name(&self) -> std::borrow::Cow<'static, str> {
      "fail-build-end-on-marker".into()
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
      rolldown::plugin::HookUsage::BuildStart
        | rolldown::plugin::HookUsage::Transform
        | rolldown::plugin::HookUsage::BuildEnd
    }

    async fn build_start(
      &self,
      _ctx: &rolldown::plugin::PluginContext,
      _args: &rolldown::plugin::HookBuildStartArgs<'_>,
    ) -> rolldown::plugin::HookNoopReturn {
      self.0.store(false, std::sync::atomic::Ordering::SeqCst);
      Ok(())
    }

    async fn transform(
      &self,
      _ctx: rolldown::plugin::SharedTransformPluginContext,
      args: &rolldown::plugin::HookTransformArgs<'_>,
    ) -> rolldown::plugin::HookTransformReturn {
      if args.code.contains("FAIL_BUILD_END") {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
      }
      Ok(None)
    }

    async fn build_end(
      &self,
      _ctx: &rolldown::plugin::PluginContext,
      _args: Option<&rolldown::plugin::HookBuildEndArgs<'_>>,
    ) -> rolldown::plugin::HookNoopReturn {
      if self.0.load(std::sync::atomic::Ordering::SeqCst) {
        anyhow::bail!("buildEnd failed");
      }
      Ok(())
    }
  }

  /// A rebuild that fails in `buildEnd` queues the files it read (`pending_build_rescans`). The
  /// next rebuild reads them again, but the HMR stage before it does not merge them. A save in the
  /// `on_hmr_updates` callback lands between the two, as a save during the pull wait does. It
  /// reaches the graph only through the rebuild, so the next task must still make it stale.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_save_to_a_file_that_a_failed_build_queued_is_the_next_update() {
    save_to_a_queued_file(SaveToAQueuedFile {
      name: "changed-module",
      main: "import './a.js';\nimport './b.js';\n",
      a: [
        "export const a = 1;\nimport.meta.hot.accept();\n",
        "export const a = 'FAIL_BUILD_END';\nimport.meta.hot.accept();\n",
      ],
      saves: [None, Some("export const a = 3;\nimport.meta.hot.accept();\n")],
      stale_ids: [&["a.js"], &["b.js"], &["a.js"]],
      third_patch: &["a = 3"],
    })
    .await;
    // The clients that pulled the first update hold a `main.js` rendered against an ESM `a.js`.
    // The save in the first callback turns `a.js` into CommonJS, and the failed rebuild reads it.
    // The second rebuild reads the save in the second callback, which keeps CommonJS. The third
    // update must still make `main.js` stale.
    save_to_a_queued_file(SaveToAQueuedFile {
      name: "interop",
      main: "import a from './a.js';\nimport './b.js';\nexport const value = a;\n\
        import.meta.hot.accept('./a.js', () => {});\n",
      a: ["export default 1;\n", "export default 'FAIL_BUILD_END';\n"],
      saves: [Some("module.exports = 'FAIL_BUILD_END';\n"), Some("module.exports = 3;\n")],
      stale_ids: [&["a.js"], &["b.js"], &["a.js", "main.js"]],
      third_patch: &[
        "__rolldown_module__.exports = 3",
        "__toESM(__rolldown_runtime__.loadExports(\"a.js\"))",
      ],
    })
    .await;
  }

  #[cfg(feature = "testing")]
  struct SaveToAQueuedFile<'a> {
    name: &'a str,
    /// `main.js`, the entry. It imports `a.js` and the self-accepting `b.js`.
    main: &'a str,
    /// `a.js` before the first build, and the edit of the first task, whose rebuild fails in
    /// `buildEnd`.
    a: [&'a str; 2],
    /// The content of `a.js` that the `on_hmr_updates` callback of the first and the second task
    /// write.
    saves: [Option<&'static str>; 2],
    /// Per task: the sorted stale ids of its update.
    stale_ids: [&'a [&'a str]; 3],
    /// The strings that a patch pulled for the third update must contain.
    third_patch: &'a [&'a str],
  }

  /// Runs three tasks: an edit of `a.js` whose rebuild fails, an edit of `b.js`, and the task of
  /// the last save of `a.js`. Checks the update of each task against `stale_ids`. Then pulls the
  /// third update as a client that holds no factory of its stale modules.
  #[cfg(feature = "testing")]
  async fn save_to_a_queued_file(case: SaveToAQueuedFile<'_>) {
    use std::sync::Mutex;

    use rolldown_common::{ClientHave, HmrNumSet, HmrPatch, WatcherChangeKind};
    use rolldown_utils::indexmap::FxIndexMap;

    let updates = Arc::new(Mutex::new(Vec::<HmrUpdate>::new()));
    // Set once the fixture has made the dir.
    let a_path = Arc::new(Mutex::new(None::<std::path::PathBuf>));
    let on_hmr_updates = {
      let updates = Arc::clone(&updates);
      let a_path = Arc::clone(&a_path);
      let saves = case.saves;
      Arc::new(move |result: BuildResult<(HmrUpdate, Vec<String>)>| {
        let mut updates = updates.lock().unwrap();
        updates.push(result.unwrap().0);
        if let Some(Some(content)) = saves.get(updates.len() - 1) {
          std::fs::write(a_path.lock().unwrap().as_ref().unwrap(), content).unwrap();
        }
        Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
      }) as crate::OnHmrUpdatesCallback
    };
    let outputs = Arc::new(Mutex::new(Vec::new()));
    let on_output = {
      let outputs = Arc::clone(&outputs);
      Arc::new(move |result: BuildResult<BundleOutput>| {
        outputs.lock().unwrap().push(result.is_ok());
      }) as crate::OnOutputCallback
    };
    let (dir, engine) = rebuild_fixture_with_plugins(
      &format!("save-to-a-queued-file-{}", case.name),
      &[
        ("main.js", case.main),
        ("a.js", case.a[0]),
        ("b.js", "export const b = 1;\nimport.meta.hot.accept();\n"),
      ],
      vec![rolldown::plugin::Plugin::new_shared(FailBuildEndOnMarker::default())],
      Some(on_hmr_updates),
      Some(on_output),
      crate::RebuildStrategy::Always,
      false,
    );
    *a_path.lock().unwrap() = Some(dir.join("a.js"));
    engine.set_hmr_epoch_for_testing(7).await;
    engine.run().await.unwrap();

    let edit = async |file: &str, content: Option<&str>| {
      if let Some(content) = content {
        std::fs::write(dir.join(file), content).unwrap();
      }
      engine
        .ensure_task_with_changed_files(FxIndexMap::from_iter([(
          dir.join(file),
          WatcherChangeKind::Update,
        )]))
        .await;
    };
    edit("a.js", Some(case.a[1])).await;
    edit("b.js", Some("export const b = 2;\nimport.meta.hot.accept();\n")).await;
    edit("a.js", None).await;

    assert_eq!(*outputs.lock().unwrap(), [true, false, true, true], "{}", case.name);
    let updates = std::mem::take(&mut *updates.lock().unwrap());
    let stale_ids = updates
      .iter()
      .map(|update| match update {
        HmrUpdate::Changed { stale_ids, .. } => {
          let mut ids = stale_ids.clone();
          ids.sort();
          ids
        }
        other => panic!("{}: expected a changed update, got {other:?}", case.name),
      })
      .collect::<Vec<_>>();
    assert_eq!(stale_ids, case.stale_ids, "{}", case.name);

    let HmrUpdate::Changed { stale_ids, generation, .. } = &updates[2] else { unreachable!() };
    let have = {
      let bundler = engine.bundler.lock().await;
      let session = bundler.hmr_session().lock();
      ClientHave {
        epoch: 7,
        generation: *generation,
        update: HmrNumSet::from_nums(stale_ids.iter().map(|id| session.num_of(id).unwrap())),
        ..ClientHave::default()
      }
    };
    let code = match engine.render_patch(&have.to_query()).await.unwrap() {
      HmrPullResponse::Payload(HmrPatch { code, .. }) => code,
      HmrPullResponse::Reload { reason } => panic!("{}: unexpected reload: {reason}", case.name),
    };
    assert!(case.third_patch.iter().all(|part| code.contains(part)), "{}: {code}", case.name);

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// `main.js` imports `a.js` and `x.js`, and `a.js` imports `b.js`. An edit makes `b.js` import
  /// a missing `c.js`, then `main.js` drops its import of `a.js`, so `a.js` and `b.js` are marked.
  /// `c.js` is created. An edit of `x.js` follows, and a save in its `on_hmr_updates` callback
  /// makes `x.js` import `a.js`. Only the rebuild reads that save, so only the rebuild fetches
  /// the new `b.js`. No update stamps `b.js`, so the task of the save reloads every client.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_marked_module_that_only_the_rebuild_fetches_again_reloads_the_clients() {
    use std::sync::Mutex;

    use rolldown_common::WatcherChangeKind;
    use rolldown_utils::indexmap::FxIndexMap;

    let updates = Arc::new(Mutex::new(Vec::<BuildResult<HmrUpdate>>::new()));
    // The next callback writes this save and clears it.
    let save = Arc::new(Mutex::new(None::<(std::path::PathBuf, &'static str)>));
    let on_hmr_updates = {
      let updates = Arc::clone(&updates);
      let save = Arc::clone(&save);
      Arc::new(move |result: BuildResult<(HmrUpdate, Vec<String>)>| {
        updates.lock().unwrap().push(result.map(|(update, _)| update));
        let save = save.lock().unwrap().take();
        if let Some((file, content)) = save {
          std::fs::write(file, content).unwrap();
        }
        Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
      }) as crate::OnHmrUpdatesCallback
    };
    let (dir, engine) = rebuild_fixture_with_files(
      "marked-module-only-the-rebuild-fetches",
      &[
        ("main.js", "import './a.js';\nimport './x.js';\nimport.meta.hot.accept();\n"),
        ("a.js", "import './b.js';\n"),
        ("b.js", "export const b = 1;\n"),
        ("x.js", "export const x = 1;\nimport.meta.hot.accept();\n"),
      ],
      Some(on_hmr_updates),
      None,
      crate::RebuildStrategy::Always,
      false,
    );
    engine.run().await.unwrap();

    let edit = async |file: &str, content: &str| {
      let path = dir.join(file);
      let kind = if path.exists() { WatcherChangeKind::Update } else { WatcherChangeKind::Create };
      std::fs::write(&path, content).unwrap();
      engine.ensure_task_with_changed_files(FxIndexMap::from_iter([(path, kind)])).await;
    };
    edit("b.js", "import './c.js';\nexport const b = 2;\n").await;
    edit("main.js", "import './x.js';\nimport.meta.hot.accept();\n").await;
    edit("c.js", "export const c = 1;\n").await;
    *save.lock().unwrap() = Some((
      dir.join("x.js"),
      "import './a.js';\nexport const x = 3;\nimport.meta.hot.accept();\n",
    ));
    edit("x.js", "export const x = 2;\nimport.meta.hot.accept();\n").await;
    // The task of the save.
    engine
      .ensure_task_with_changed_files(FxIndexMap::from_iter([(
        dir.join("x.js"),
        WatcherChangeKind::Update,
      )]))
      .await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let updates = std::mem::take(&mut *updates.lock().unwrap());
    // The edit that drops `a.js` retries the broken `b.js` once, so it fails too.
    let failed = updates.iter().map(Result::is_err).collect::<Vec<_>>();
    assert_eq!(failed, [true, true, false, false, false], "{updates:#?}");
    assert!(
      matches!(&updates[3], Ok(HmrUpdate::Changed { stale_ids, .. }) if stale_ids == &["x.js"]),
      "{:#?}",
      updates[3]
    );
    assert!(
      matches!(
        &updates[4],
        Ok(HmrUpdate::FullReload { reason }) if reason == "an earlier hot update failed"
      ),
      "{:#?}",
      updates[4]
    );
  }

  #[cfg(feature = "testing")]
  struct SaveAfterTheHmrStage<'a> {
    name: &'a str,
    /// The files before the first build. `main.js` is the entry.
    initial: &'a [(&'a str, &'a str)],
    first_task: &'a [(&'a str, &'a str, rolldown_common::WatcherChangeKind)],
    /// Written in the `on_hmr_updates` callback of the first task.
    save: Option<(&'a str, &'static str)>,
    /// The file the second task updates, and the content to write before it, if any.
    second_task: (&'a str, Option<&'a str>),
    /// Per task: the sorted stale ids of its update, or `None` for `Noop`.
    stale_ids: [Option<&'a [&'a str]>; 2],
    /// The strings that a patch pulled for the second update must contain.
    second_patch: &'a [&'a str],
  }

  /// Runs `first_task`, writes `save` in its `on_hmr_updates` callback, then runs `second_task`.
  /// Checks the update of each task against `stale_ids`. Then pulls the second update as a
  /// client that holds no factory of its stale modules.
  #[cfg(feature = "testing")]
  async fn save_after_the_hmr_stage(case: SaveAfterTheHmrStage<'_>) {
    use std::sync::Mutex;

    use rolldown_common::{
      ClientHave, HmrNumSet, HmrPatch, HmrPullResponse, HmrUpdate, WatcherChangeKind,
    };
    use rolldown_utils::indexmap::FxIndexMap;

    let updates = Arc::new(Mutex::new(Vec::<HmrUpdate>::new()));
    // Set once the fixture has made the dir.
    let save = Arc::new(Mutex::new(None::<(std::path::PathBuf, &'static str)>));
    let on_hmr_updates = {
      let updates = Arc::clone(&updates);
      let save = Arc::clone(&save);
      Arc::new(move |result: BuildResult<(HmrUpdate, Vec<String>)>| {
        let (update, _) = result.unwrap();
        let mut updates = updates.lock().unwrap();
        updates.push(update);
        if updates.len() == 1
          && let Some((file, content)) = save.lock().unwrap().take()
        {
          std::fs::write(file, content).unwrap();
        }
        Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
      }) as crate::OnHmrUpdatesCallback
    };
    let (dir, engine) = rebuild_fixture_with_files(
      &format!("save-after-hmr-stage-{}", case.name),
      case.initial,
      Some(on_hmr_updates),
      None,
      crate::RebuildStrategy::Always,
      false,
    );
    *save.lock().unwrap() = case.save.map(|(file, content)| (dir.join(file), content));
    engine.set_hmr_epoch_for_testing(7).await;
    engine.run().await.unwrap();

    let mut changed = FxIndexMap::default();
    for (file, content, kind) in case.first_task {
      std::fs::write(dir.join(file), content).unwrap();
      changed.insert(dir.join(file), *kind);
    }
    engine.ensure_task_with_changed_files(changed).await;
    let (second_file, second_content) = case.second_task;
    if let Some(content) = second_content {
      std::fs::write(dir.join(second_file), content).unwrap();
    }
    engine
      .ensure_task_with_changed_files(FxIndexMap::from_iter([(
        dir.join(second_file),
        WatcherChangeKind::Update,
      )]))
      .await;

    let updates = std::mem::take(&mut *updates.lock().unwrap());
    let stale_ids = updates
      .iter()
      .map(|update| match update {
        HmrUpdate::Changed { stale_ids, .. } => {
          let mut ids = stale_ids.clone();
          ids.sort();
          Some(ids)
        }
        HmrUpdate::Noop => None,
        HmrUpdate::FullReload { reason } => {
          panic!("{}: unexpected full reload: {reason}", case.name)
        }
      })
      .collect::<Vec<Option<Vec<String>>>>();
    let expected = case
      .stale_ids
      .iter()
      .map(|ids| ids.map(|ids| ids.iter().map(ToString::to_string).collect()))
      .collect::<Vec<Option<Vec<String>>>>();
    assert_eq!(stale_ids, expected, "{}", case.name);

    if let Some(HmrUpdate::Changed { stale_ids, generation, .. }) = updates.get(1) {
      let have = {
        let bundler = engine.bundler.lock().await;
        let session = bundler.hmr_session().lock();
        ClientHave {
          epoch: 7,
          generation: *generation,
          update: HmrNumSet::from_nums(stale_ids.iter().map(|id| session.num_of(id).unwrap())),
          ..ClientHave::default()
        }
      };
      let code = match engine.render_patch(&have.to_query()).await.unwrap() {
        HmrPullResponse::Payload(HmrPatch { code, .. }) => code,
        HmrPullResponse::Reload { reason } => panic!("{}: unexpected reload: {reason}", case.name),
      };
      assert!(case.second_patch.iter().all(|part| code.contains(part)), "{}: {code}", case.name);
    }

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  #[cfg(feature = "testing")]
  const LAZY_FILES: &[(&str, &str)] = &[
    ("main.js", "import('./lazy.js');\n"),
    ("lazy.js", "import { dep } from './dep.js';\nexport const value = dep;\n"),
    ("dep.js", "export const dep = 1;\n"),
  ];

  /// A temp dir with `main.js` -> `import('./lazy.js')` -> `dep.js`, and a dev engine with lazy
  /// compilation and sourcemaps on. The caller runs the engine.
  #[cfg(feature = "testing")]
  fn lazy_fixture(name: &str) -> (std::path::PathBuf, super::DevEngine) {
    lazy_fixture_with_files(name, LAZY_FILES)
  }

  /// `files` must include `main.js`, the entry.
  #[cfg(feature = "testing")]
  fn lazy_fixture_with_files(
    name: &str,
    files: &[(&str, &str)],
  ) -> (std::path::PathBuf, super::DevEngine) {
    let (dir, engine, _) = lazy_fixture_reported(name, files, |_| {});
    (dir, engine)
  }

  /// What the engine reported through its callbacks.
  #[cfg(feature = "testing")]
  #[derive(Default)]
  struct Reported {
    /// The `on_output` calls that carried a build.
    builds: std::sync::atomic::AtomicUsize,
    /// Every update that `on_hmr_updates` delivered.
    hmr_updates: std::sync::Mutex<Vec<rolldown_common::HmrUpdate>>,
    /// Every error that `on_hmr_updates` delivered.
    hmr_errors: std::sync::Mutex<Vec<String>>,
    /// The file names that `on_additional_assets` delivered.
    assets: std::sync::Mutex<Vec<String>>,
    /// How often the `resolveId` hook ran. See `CountResolveCalls`.
    resolve_calls: Arc<std::sync::atomic::AtomicUsize>,
  }

  #[cfg(feature = "testing")]
  impl Reported {
    fn builds(&self) -> usize {
      self.builds.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn resolve_calls(&self) -> usize {
      self.resolve_calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn has_full_reload(&self) -> bool {
      self.hmr_updates.lock().unwrap().iter().any(rolldown_common::HmrUpdate::is_full_reload)
    }

    /// Whether an update announced a change of the module with this stable id.
    fn patched(&self, stable_id: &str) -> bool {
      self.hmr_updates.lock().unwrap().iter().any(|update| {
        matches!(update, rolldown_common::HmrUpdate::Changed { changed_ids, .. }
          if changed_ids.iter().any(|id| id == stable_id))
      })
    }
  }

  /// Counts the `resolveId` calls. A lazy compile resolves only when it scans: user plugins
  /// never see the proxy itself, but they resolve the call that the proxy replaced.
  #[cfg(feature = "testing")]
  #[derive(Debug)]
  struct CountResolveCalls(Arc<std::sync::atomic::AtomicUsize>);

  #[cfg(feature = "testing")]
  impl rolldown::plugin::Plugin for CountResolveCalls {
    fn name(&self) -> std::borrow::Cow<'static, str> {
      "count-resolve-calls".into()
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
      rolldown::plugin::HookUsage::ResolveId
    }

    async fn resolve_id(
      &self,
      _ctx: &rolldown::plugin::PluginContext,
      _args: &rolldown::plugin::HookResolveIdArgs<'_>,
    ) -> rolldown::plugin::HookResolveIdReturn {
      self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
      Ok(None)
    }
  }

  /// Like `lazy_fixture_with_files`. `configure` can change the bundler options, and the
  /// returned `Reported` records what the engine reported.
  #[cfg(feature = "testing")]
  fn lazy_fixture_reported(
    name: &str,
    files: &[(&str, &str)],
    configure: impl FnOnce(&mut BundlerOptions),
  ) -> (std::path::PathBuf, super::DevEngine, Arc<Reported>) {
    lazy_fixture_with_plugins(name, files, configure, Vec::new())
  }

  /// Like `lazy_fixture_reported`, with `plugins` after the counting plugin.
  #[cfg(feature = "testing")]
  fn lazy_fixture_with_plugins(
    name: &str,
    files: &[(&str, &str)],
    configure: impl FnOnce(&mut BundlerOptions),
    plugins: Vec<rolldown::plugin::__inner::SharedPluginable>,
  ) -> (std::path::PathBuf, super::DevEngine, Arc<Reported>) {
    use rolldown::{DevModeOptions, ExperimentalOptions};
    use rolldown_common::SourceMapType;

    let dir = std::env::temp_dir().join(format!("rolldown-dev-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The resolver returns real paths, and the temp dir can sit behind a symlink.
    let dir = dunce::canonicalize(&dir).unwrap();
    for (file, content) in files {
      std::fs::write(dir.join(file), content).unwrap();
    }

    let mut options = BundlerOptions {
      input: Some(vec!["./main.js".to_string().into()]),
      cwd: Some(dir.clone()),
      sourcemap: Some(SourceMapType::File),
      experimental: Some(ExperimentalOptions {
        dev_mode: Some(DevModeOptions { lazy: Some(true), ..Default::default() }),
        ..Default::default()
      }),
      ..Default::default()
    };
    configure(&mut options);
    let reported = Arc::new(Reported::default());
    let on_output = Arc::clone(&reported);
    let on_hmr_updates = Arc::clone(&reported);
    let on_additional_assets = Arc::clone(&reported);
    let engine = super::DevEngine::new(
      BundlerConfig::new(
        options,
        std::iter::once(rolldown::plugin::Plugin::new_shared(CountResolveCalls(Arc::clone(
          &reported.resolve_calls,
        ))))
        .chain(plugins)
        .collect(),
      ),
      crate::DevOptions {
        on_output: Some(Arc::new(move |result| {
          if result.is_ok() {
            on_output.builds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
          }
        })),
        on_hmr_updates: Some(Arc::new(move |result| {
          match result {
            Ok((update, _)) => on_hmr_updates.hmr_updates.lock().unwrap().push(update),
            Err(err) => on_hmr_updates.hmr_errors.lock().unwrap().push(format!("{err:?}")),
          }
          Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
        })),
        on_additional_assets: Some(Arc::new(move |output| {
          on_additional_assets
            .assets
            .lock()
            .unwrap()
            .extend(output.assets.iter().map(|asset| asset.filename().to_owned()));
        })),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();
    (dir, engine, reported)
  }

  #[cfg(feature = "testing")]
  fn lazy_proxy_id(dir: &std::path::Path) -> String {
    format!("{}?rolldown-lazy=1", dir.join("lazy.js").to_string_lossy())
  }

  #[cfg(feature = "testing")]
  fn changed(
    dir: &std::path::Path,
    file: &str,
    kind: rolldown_common::WatcherChangeKind,
  ) -> rolldown_utils::indexmap::FxIndexMap<std::path::PathBuf, rolldown_common::WatcherChangeKind>
  {
    rolldown_utils::indexmap::FxIndexMap::from_iter([(dir.join(file), kind)])
  }

  /// A first visit merges the route into the graph and queues no build: no page loads a lazy
  /// route from the build output. The coordinator still watches the route's files, so an edit
  /// of one gives an HMR update.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_first_visit_queues_no_rebuild() {
    use rolldown_common::WatcherChangeKind;

    let (dir, engine, reported) = lazy_fixture_reported("lazy-first-visit", LAZY_FILES, |_| {});
    engine.run().await.unwrap();

    visit(&engine, "lazy.js").await.unwrap();
    let state = engine.get_bundle_state().await.unwrap();
    let watched = engine.get_watched_files().await.unwrap();
    let builds = reported.builds();
    std::fs::write(dir.join("dep.js"), "export const dep = 2;\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "dep.js", WatcherChangeKind::Update)).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(!state.has_stale_output, "the first visit leaves the build output current");
    assert_eq!(builds, 1, "only the initial build ran");
    assert!(watched.contains(dir.join("dep.js").to_string_lossy().as_ref()), "{watched:#?}");
    assert!(reported.patched("dep.js"), "the edit of a route file gives an update");
  }

  /// A repeat visit of a fetched route does not scan: the graph already holds the route. It
  /// serves the same code and sourcemap as the first visit.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_repeat_visit_skips_the_scan_and_the_rebuild() {
    let (dir, engine, reported) = lazy_fixture_reported("lazy-repeat-visit", LAZY_FILES, |_| {});
    engine.run().await.unwrap();

    let first = visit(&engine, "lazy.js").await.unwrap();
    let resolves_after_first = reported.resolve_calls();
    let repeat = visit(&engine, "lazy.js").await.unwrap();
    let state_after_repeat = engine.get_bundle_state().await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(reported.resolve_calls(), resolves_after_first, "the repeat visit scans");
    assert!(!state_after_repeat.has_stale_output, "no visit queues a rebuild");
    assert!(first.sourcemap.is_some());
    assert_eq!((repeat.code, repeat.sourcemap), (first.code, first.sourcemap));
  }

  /// A failed first compile never merges the fetched proxy, so the next compile scans again
  /// and sees the fixed file. The proxy is read again, but it is not a lost update. The failed
  /// scan queued the proxy for a rescan, and the retry takes it out of the queue, so a third
  /// visit does not scan.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_compile_scans_again_after_a_failed_first_compile() {
    let (dir, engine, reported) =
      lazy_fixture_reported("lazy-retry-first-compile", LAZY_FILES, |_| {});
    engine.run().await.unwrap();

    std::fs::write(dir.join("dep.js"), "export const dep = ;\n").unwrap();
    let failed = visit(&engine, "lazy.js").await;
    std::fs::write(dir.join("dep.js"), "export const dep = 'fixed';\n").unwrap();
    let retry = visit(&engine, "lazy.js").await;
    let state_after_retry = engine.get_bundle_state().await.unwrap();
    let resolves_after_retry = reported.resolve_calls();
    let third = visit(&engine, "lazy.js").await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    failed.expect_err("the first compile hits the broken file");
    let retry = retry.unwrap();
    assert!(retry.code.contains("'fixed'") || retry.code.contains("\"fixed\""), "{}", retry.code);
    assert!(!state_after_retry.has_stale_output, "the retry queues no rebuild");
    assert!(!reported.has_full_reload());
    third.unwrap();
    assert_eq!(reported.resolve_calls(), resolves_after_retry, "the third visit scans");
  }

  /// A failed first visit of `b.js` queues its proxy for a rescan. A visit of `c.js` scans only
  /// its own proxy, so the broken `b.js` does not fail it.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_visit_is_served_after_a_failed_visit_of_another_route() {
    let (dir, engine, reported) = lazy_fixture_reported(
      "lazy-visit-after-failed-route",
      &[
        ("main.js", "import('./b.js');\nimport('./c.js');\n"),
        ("b.js", "export const b = ;\n"),
        ("c.js", "export const c = 'c-value';\n"),
      ],
      |_| {},
    );
    engine.run().await.unwrap();

    let failed = visit(&engine, "b.js").await;
    let other = visit(&engine, "c.js").await;
    let state = engine.get_bundle_state().await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    failed.expect_err("b.js is broken");
    let other = other.unwrap();
    assert!(other.code.contains("c-value"), "{}", other.code);
    assert!(!state.has_stale_output);
    assert!(!reported.has_full_reload());
  }

  /// A compile that fails after it merged the route keeps the route in the graph. It still
  /// delivers the route's asset and watches the route's files. The repeat visit serves the
  /// route with no rebuild.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_compile_failed_past_its_merge_keeps_the_route() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use rolldown_common::{SourceMapIgnoreList, WatcherChangeKind};
    use rustc_hash::FxHashMap;

    let fail = Arc::new(AtomicBool::new(false));
    let fail_in_callback = Arc::clone(&fail);
    let (dir, engine, reported) = lazy_fixture_reported(
      "lazy-failed-past-merge",
      &[
        ("main.js", "import('./lazy.js');\n"),
        (
          "lazy.js",
          "import { dep } from './dep.js';\nimport image from './image.png';\nexport const value = [dep, image];\n",
        ),
        ("dep.js", "export const dep = 1;\n"),
        ("image.png", "not really a png"),
      ],
      move |options| {
        options.module_types =
          Some(FxHashMap::from_iter([(".png".to_string(), rolldown_common::ModuleType::Asset)]));
        // The sourcemap step runs after the merge.
        options.sourcemap_ignore_list =
          Some(SourceMapIgnoreList::new(Arc::new(move |sources, _| {
            let fail = fail_in_callback.load(Ordering::Relaxed);
            Box::pin(async move {
              if fail {
                anyhow::bail!("sourcemapIgnoreList failed");
              }
              Ok(vec![false; sources.len()])
            })
          })));
      },
    );
    engine.run().await.unwrap();

    fail.store(true, Ordering::Relaxed);
    let failed = visit(&engine, "lazy.js").await;
    let assets_after_failure = reported.assets.lock().unwrap().clone();
    let watched = engine.get_watched_files().await.unwrap();
    fail.store(false, Ordering::Relaxed);
    let repeat = visit(&engine, "lazy.js").await;
    let state_after_repeat = engine.get_bundle_state().await.unwrap();
    std::fs::write(dir.join("dep.js"), "export const dep = 2;\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "dep.js", WatcherChangeKind::Update)).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    failed.expect_err("the sourcemap step fails");
    assert!(
      assets_after_failure.iter().any(|name| name.ends_with(".png")),
      "{assets_after_failure:#?}"
    );
    assert!(watched.contains(dir.join("dep.js").to_string_lossy().as_ref()), "{watched:#?}");
    let repeat = repeat.unwrap();
    assert!(repeat.code.contains("lazy.js"), "{}", repeat.code);
    assert!(!state_after_repeat.has_stale_output, "the repeat visit queues no rebuild");
    assert_eq!(reported.builds(), 1, "only the initial build ran");
    assert!(reported.patched("dep.js"), "the edit of a route file gives an update");
  }

  /// A failed HMR scan of `other.js` queues it for a rescan, and the graph keeps its last good
  /// code. Lazy visits do not retry it: a repeat visit and a first visit of another route are
  /// both served.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_visits_are_served_while_an_unrelated_file_is_broken() {
    use rolldown_common::WatcherChangeKind;

    let (dir, engine) = lazy_fixture_with_files(
      "lazy-visits-unrelated-broken",
      &[
        ("main.js", "import './other.js';\nimport('./lazy.js');\nimport('./second.js');\n"),
        ("other.js", "export const other = 1;\n"),
        ("lazy.js", "import { dep } from './dep.js';\nexport const value = dep;\n"),
        ("dep.js", "export const dep = 1;\n"),
        ("second.js", "export const second = 'second-value';\n"),
      ],
    );
    engine.run().await.unwrap();

    visit(&engine, "lazy.js").await.unwrap();
    std::fs::write(dir.join("other.js"), "export const other = ;\n").unwrap();
    engine
      .ensure_task_with_changed_files(changed(&dir, "other.js", WatcherChangeKind::Update))
      .await;
    let state_after_break = engine.get_bundle_state().await.unwrap();
    let repeat = visit(&engine, "lazy.js").await;
    let second = visit(&engine, "second.js").await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(state_after_break.last_build_errored, "the HMR scan of the broken file fails");
    let repeat = repeat.unwrap();
    assert!(repeat.code.contains("lazy.js"), "{}", repeat.code);
    let second = second.unwrap();
    assert!(second.code.contains("second-value"), "{}", second.code);
  }

  /// A failed HMR scan queues `other.js`. A failed visit of `b.js` adds its own proxy to the
  /// queue and keeps `other.js` there. So the next HMR task retries `other.js`, although no
  /// event announced its fix.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_failed_visit_keeps_the_other_queued_files() {
    use rolldown_common::WatcherChangeKind;

    let (dir, engine, reported) = lazy_fixture_reported(
      "lazy-failed-visit-keeps-queue",
      &[
        ("main.js", "import './other.js';\nimport './x.js';\nimport('./b.js');\n"),
        ("other.js", "export const other = 1;\n"),
        ("x.js", "export const x = 1;\n"),
        ("b.js", "export const b = ;\n"),
      ],
      |_| {},
    );
    engine.run().await.unwrap();

    std::fs::write(dir.join("other.js"), "export const other = ;\n").unwrap();
    engine
      .ensure_task_with_changed_files(changed(&dir, "other.js", WatcherChangeKind::Update))
      .await;
    let state_after_break = engine.get_bundle_state().await.unwrap();
    let failed = visit(&engine, "b.js").await;
    // Fixed with no watch event: only the queue can bring `other.js` to the next HMR task.
    std::fs::write(dir.join("other.js"), "export const other = 'fixed';\n").unwrap();
    std::fs::write(dir.join("b.js"), "export const b = 1;\n").unwrap();
    std::fs::write(dir.join("x.js"), "export const x = 2;\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "x.js", WatcherChangeKind::Update)).await;
    let state = engine.get_bundle_state().await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(state_after_break.last_build_errored, "the HMR scan of the broken file fails");
    failed.expect_err("b.js is broken");
    assert!(!state.last_build_errored);
    assert!(reported.patched("other.js"), "the HMR task retries the queued other.js");
  }

  /// An HMR update fails after its merge, so it is lost. A repeat visit is served from the
  /// graph, and the build it queues becomes the full build that reloads every client.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_visit_with_a_lost_update_reloads_every_client() {
    use rolldown_common::WatcherChangeKind;
    use rolldown_utils::indexmap::FxIndexMap;

    let (dir, engine, reported) =
      lazy_fixture_reported("lazy-visit-lost-update", LAZY_FILES, |_| {});
    engine.run().await.unwrap();

    visit(&engine, "lazy.js").await.unwrap();
    // The update merges the edit, and no client receives it.
    std::fs::write(dir.join("dep.js"), "export const dep = 'lost';\n").unwrap();
    {
      let mut bundler = engine.bundler.lock().await;
      bundler
        .compute_hmr_update_for_file_changes(
          &FxIndexMap::from_iter([(
            dir.join("dep.js").to_string_lossy().into_owned(),
            WatcherChangeKind::Update,
          )]),
          false,
          false,
        )
        .await
        .unwrap();
      bundler.lose_hmr_update_for_testing();
    }
    let repeat = visit(&engine, "lazy.js").await;
    // Wait for the task that the visit queued.
    engine.ensure_task_with_changed_files(FxIndexMap::default()).await;
    let state_after_visit = engine.get_bundle_state().await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let repeat = repeat.unwrap();
    assert!(repeat.code.contains("'lost'") || repeat.code.contains("\"lost\""), "{}", repeat.code);
    assert!(reported.has_full_reload(), "every client reloads");
    assert_eq!(reported.builds(), 2, "the initial build and the full build");
    assert!(!state_after_visit.last_build_errored && !state_after_visit.has_stale_output);
  }

  /// A lazy pull reads the lost-update flag under the bundler lock, so its `LazyCompiled` can
  /// reach the coordinator after another task already recovered the update. The build it queues
  /// must not absorb the next edit.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_late_lazy_recovery_does_not_absorb_the_next_edit() {
    use rolldown_common::WatcherChangeKind;

    use crate::types::coordinator_msg::CoordinatorMsg;
    use rolldown_utils::indexmap::FxIndexMap;

    let (dir, engine, reported) = lazy_fixture_reported("lazy-late-recovery", LAZY_FILES, |_| {});
    engine.run().await.unwrap();
    visit(&engine, "lazy.js").await.unwrap();

    {
      // Hold the lock as a pull does: the task of the first message waits for it, and the second
      // message and the edit queue up behind that task.
      let _bundler = engine.bundler.lock().await;
      for _ in 0..2 {
        let _ = engine.coordinator_sender.unbounded_send(CoordinatorMsg::LazyCompiled {
          watch_files: Arc::default(),
          recover_lost_update: true,
          reply: futures::channel::oneshot::channel().0,
        });
      }
      std::fs::write(dir.join("dep.js"), "export const dep = 2;\n").unwrap();
      let _ = engine.coordinator_sender.unbounded_send(CoordinatorMsg::WatchEvent(vec![
        rolldown_fs_watcher::FsEvent::new(dir.join("dep.js"), WatcherChangeKind::Update),
      ]));
      // The coordinator handles messages in order, so it handled the ones above when it answers.
      engine.get_bundle_state().await.unwrap();
    }
    for _ in 0..3 {
      engine.ensure_task_with_changed_files(FxIndexMap::default()).await;
    }

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let updates = reported.hmr_updates.lock().unwrap();
    assert!(
      updates.iter().any(|update| matches!(
        update,
        HmrUpdate::Changed { changed_ids, .. } if changed_ids.iter().any(|id| id == "dep.js")
      )),
      "{updates:#?}"
    );
  }

  /// Deleting a fetched route's file puts the file in `ScanStageCache::deleted_paths`, and the
  /// HMR stage does not fetch the proxy. So the next lazy pull scans and reports the missing file
  /// instead of serving the deleted module from the graph.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_repeat_visit_reports_a_deleted_route_file() {
    use rolldown_common::WatcherChangeKind;

    let (dir, engine) = lazy_fixture("lazy-repeat-visit-deleted");
    engine.run().await.unwrap();

    visit(&engine, "lazy.js").await.unwrap();
    std::fs::remove_file(dir.join("lazy.js")).unwrap();
    engine
      .ensure_task_with_changed_files(changed(&dir, "lazy.js", WatcherChangeKind::Delete))
      .await;
    let repeat = visit(&engine, "lazy.js").await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let errors = format!("{:?}", repeat.expect_err("the deleted file must not be served"));
    assert!(errors.contains("UNRESOLVED_IMPORT") && errors.contains("lazy.js"), "{errors}");
  }

  /// Like Vite's load fallback: loads a `file?query` id from `file` and watches `file`. The lazy
  /// plugin loads the proxies.
  #[cfg(feature = "testing")]
  #[derive(Debug)]
  struct QueryLoadFallback;

  #[cfg(feature = "testing")]
  impl rolldown::plugin::Plugin for QueryLoadFallback {
    fn name(&self) -> std::borrow::Cow<'static, str> {
      "query-load-fallback".into()
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
      rolldown::plugin::HookUsage::Load
    }

    async fn load(
      &self,
      ctx: rolldown::plugin::SharedLoadPluginContext,
      args: &rolldown::plugin::HookLoadArgs<'_>,
    ) -> rolldown::plugin::HookLoadReturn {
      if args.id.contains("rolldown-lazy") {
        return Ok(None);
      }
      let Some(index) = args.id.find(['?', '#']) else { return Ok(None) };
      let path = &args.id[..index];
      let Ok(code) = std::fs::read_to_string(path) else { return Ok(None) };
      ctx.add_watch_file(path);
      Ok(Some(rolldown::plugin::HookLoadOutput { code: code.into(), ..Default::default() }))
    }
  }

  /// `main.js` lazily imports `x.js`, `x.js` lazily imports `dep.js?split`, and both routes were
  /// visited. One batch removes the import from `main.js` and deletes `dep.js`. The update fetches
  /// `x.js`, which imports the deleted variant, so it fails. No entry reaches `x.js` any more, so
  /// the failed scan does not queue it, and the next update works, as a fresh build of the same
  /// files does.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_deleted_variant_behind_two_routes() {
    use rolldown_common::WatcherChangeKind;

    let (dir, engine, reported) = lazy_fixture_with_plugins(
      "deleted-variant-two-lazy-routes",
      &[
        ("main.js", "import('./x.js');\n"),
        ("x.js", "import('./dep.js?split');\n"),
        ("dep.js", "export const value = 1;\n"),
      ],
      |_| {},
      vec![rolldown::plugin::Plugin::new_shared(QueryLoadFallback)],
    );
    engine.run().await.unwrap();
    visit(&engine, "x.js").await.unwrap();
    visit(&engine, "dep.js?split").await.unwrap();

    std::fs::write(dir.join("main.js"), "console.log(1);\n").unwrap();
    std::fs::remove_file(dir.join("dep.js")).unwrap();
    engine
      .ensure_task_with_changed_files(rolldown_utils::indexmap::FxIndexMap::from_iter([
        (dir.join("main.js"), WatcherChangeKind::Update),
        (dir.join("dep.js"), WatcherChangeKind::Delete),
      ]))
      .await;
    let errors_of_the_delete = reported.hmr_errors.lock().unwrap().clone();
    std::fs::write(dir.join("main.js"), "console.log(2);\n").unwrap();
    engine
      .ensure_task_with_changed_files(changed(&dir, "main.js", WatcherChangeKind::Update))
      .await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(
      errors_of_the_delete.len() == 1 && errors_of_the_delete[0].contains("dep.js"),
      "{errors_of_the_delete:#?}"
    );
    let errors = reported.hmr_errors.lock().unwrap();
    assert_eq!(errors.len(), 1, "a later update must not fail: {errors:#?}");
    assert!(reported.patched("main.js"), "the later update patches main.js");
  }

  /// `app.js` imports `a.js`, `a.js` imports `b.js`, and the lazy route `r.js` imports `b.js`.
  /// A tab ran `b.js`. An edit makes `b.js` import a missing `c.js`, then `app.js` drops its
  /// import of `a.js`, so `b.js` is marked. `c.js` is created. When the tab visits `r.js`, the
  /// compile fetches `b.js` again, and its code changed. The lazy chunk cannot make the tab run
  /// `b.js` again, so every client reloads through a full build.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_compile_reloads_when_a_marked_module_changed() {
    let app = "export const load = () => import('./r.js');\nimport.meta.hot.accept();\n";
    let (dir, engine, reported) = lazy_fixture_with_plugins(
      "lazy-marked-module-changed",
      &[
        ("main.js", "import './app.js';\n"),
        ("app.js", &format!("import './a.js';\n{app}")),
        ("a.js", "import './b.js';\n"),
        ("b.js", "export const b = 'old';\n"),
        ("r.js", "import { b } from './b.js';\nexport const r = b;\n"),
      ],
      |_| {},
      Vec::new(),
    );
    engine.run().await.unwrap();

    let mut errors = Vec::new();
    for edits in [
      [("b.js", Some("import './c.js';\nexport const b = 'new';\n"))],
      [("app.js", Some(app))],
      [("c.js", Some("export const c = 1;\n"))],
    ] {
      errors.push(edit_and_update(&engine, &reported, &dir, &edits).await);
    }
    let visited = visit(&engine, "r.js").await;
    // Wait for the task that the visit queued.
    engine.ensure_task_with_changed_files(rolldown_utils::indexmap::FxIndexMap::default()).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let failed = errors.iter().map(|errors| !errors.is_empty()).collect::<Vec<_>>();
    assert_eq!(failed, [true, true, false], "{errors:#?}");
    visited.unwrap();
    assert!(reported.has_full_reload(), "every client reloads");
    assert_eq!(reported.builds(), 2, "the initial build and the full build");
  }

  /// `app.js` imports `a.js`, `a.js` imports `b.js`, and the lazy route `r.js` imports `a.js`. An
  /// edit breaks `b.js`, then `app.js` drops its import of `a.js`, so `a.js` and `b.js` are
  /// marked. The edit that fixes `b.js` fetches it, so only `a.js` stays marked. The visit fetches
  /// `a.js` again with the same code, so no client reloads.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_compile_keeps_clients_when_a_marked_module_is_unchanged() {
    let app = "export const load = () => import('./r.js');\nimport.meta.hot.accept();\n";
    let (dir, engine, reported) = lazy_fixture_with_plugins(
      "lazy-marked-module-unchanged",
      &[
        ("main.js", "import './app.js';\n"),
        ("app.js", &format!("import './a.js';\n{app}")),
        ("a.js", "import './b.js';\nexport const a = 1;\n"),
        ("b.js", "export const b = 1;\n"),
        ("r.js", "import { a } from './a.js';\nexport const r = a;\n"),
      ],
      |_| {},
      Vec::new(),
    );
    engine.run().await.unwrap();

    let mut errors = Vec::new();
    for edits in [
      [("b.js", Some("export const b = ;\n"))],
      [("app.js", Some(app))],
      [("b.js", Some("export const b = 2;\n"))],
    ] {
      errors.push(edit_and_update(&engine, &reported, &dir, &edits).await);
    }
    let visited = visit(&engine, "r.js").await;
    // Run any task that the visit queued.
    engine.ensure_task_with_changed_files(rolldown_utils::indexmap::FxIndexMap::default()).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let failed = errors.iter().map(|errors| !errors.is_empty()).collect::<Vec<_>>();
    assert_eq!(failed, [true, true, false], "{errors:#?}");
    visited.unwrap();
    assert!(!reported.has_full_reload(), "no client reloads");
    assert_eq!(reported.builds(), 1, "only the initial build");
  }

  /// `app.js` imports `a.js` and lazily imports `r.js`, and `a.js` imports `r.js`, so the proxy
  /// of `r.js` stays a stub. An edit makes `r.js` import a missing `c.js`, then `app.js` drops its
  /// import of `a.js`, so `a.js` and `r.js` are marked and the graph keeps the old `r.js`. `c.js`
  /// is created. A visit of `r.js` must scan, because the graph's copy is stale. The scan fetches
  /// `r.js` again, and its code changed, so every client reloads through a full build.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_pull_of_a_marked_target_scans_and_reloads() {
    let app = "export const load = () => import('./r.js');\nimport.meta.hot.accept();\n";
    let (dir, engine, reported) = lazy_fixture_with_plugins(
      "lazy-marked-target",
      &[
        ("main.js", "import './app.js';\n"),
        ("app.js", &format!("import './a.js';\n{app}")),
        ("a.js", "import './r.js';\n"),
        ("r.js", "export const r = 'old-r';\n"),
      ],
      |_| {},
      Vec::new(),
    );
    engine.run().await.unwrap();

    let mut errors = Vec::new();
    for edits in [
      [("r.js", Some("import './c.js';\nexport const r = 'new-r';\n"))],
      [("app.js", Some(app))],
      [("c.js", Some("export const c = 1;\n"))],
    ] {
      errors.push(edit_and_update(&engine, &reported, &dir, &edits).await);
    }
    let visited = visit(&engine, "r.js").await;
    // Wait for the task that the visit queued.
    engine.ensure_task_with_changed_files(rolldown_utils::indexmap::FxIndexMap::default()).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let failed = errors.iter().map(|errors| !errors.is_empty()).collect::<Vec<_>>();
    assert_eq!(failed, [true, true, false], "{errors:#?}");
    let payload = visited.unwrap();
    assert!(payload.code.contains("new-r") && !payload.code.contains("old-r"), "{}", payload.code);
    assert!(reported.has_full_reload(), "every client reloads");
    assert_eq!(reported.builds(), 2, "the initial build and the full build");
  }

  /// Runs one HMR task for `edits`, each a file and its new content, or `None` for a delete.
  /// Returns the errors of that task.
  #[cfg(feature = "testing")]
  async fn edit_and_update(
    engine: &super::DevEngine,
    reported: &Reported,
    dir: &std::path::Path,
    edits: &[(&str, Option<&str>)],
  ) -> Vec<String> {
    use rolldown_common::WatcherChangeKind;

    let errors_before = reported.hmr_errors.lock().unwrap().len();
    let mut changed_files = rolldown_utils::indexmap::FxIndexMap::default();
    for (file, content) in edits {
      let path = dir.join(file);
      let kind = if let Some(content) = content {
        let kind =
          if path.exists() { WatcherChangeKind::Update } else { WatcherChangeKind::Create };
        std::fs::write(&path, content).unwrap();
        kind
      } else {
        std::fs::remove_file(&path).unwrap();
        WatcherChangeKind::Delete
      };
      changed_files.insert(path, kind);
    }
    engine.ensure_task_with_changed_files(changed_files).await;
    reported.hmr_errors.lock().unwrap()[errors_before..].to_vec()
  }

  /// `main.js` lazily imports `x.js`, and `x.js` lazily imports `y.js`. `y.js` lazily imports
  /// `dep.js?split`, and all three routes were visited. One batch removes the import from
  /// `main.js` and deletes `dep.js`. That update fails, because it fetches `y.js`. No entry
  /// reaches `y.js` any more, so the failed scan does not queue it, and the next update works.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_deleted_variant_behind_three_routes() {
    let (dir, engine, reported) = lazy_fixture_with_plugins(
      "deleted-variant-three-lazy-routes",
      &[
        ("main.js", "import('./x.js');\n"),
        ("x.js", "import('./y.js');\n"),
        ("y.js", "import('./dep.js?split');\n"),
        ("dep.js", "export const value = 1;\n"),
      ],
      |_| {},
      vec![rolldown::plugin::Plugin::new_shared(QueryLoadFallback)],
    );
    engine.run().await.unwrap();
    for target in ["x.js", "y.js", "dep.js?split"] {
      visit(&engine, target).await.unwrap();
    }

    let delete =
      edit_and_update(&engine, &reported, &dir, &[("main.js", Some("1;\n")), ("dep.js", None)])
        .await;
    let edit = edit_and_update(&engine, &reported, &dir, &[("main.js", Some("2;\n"))]).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(delete.len() == 1 && delete[0].contains("dep.js"), "{delete:#?}");
    assert!(edit.is_empty(), "a later update must not fail: {edit:#?}");
  }

  /// Like `lazy_deleted_variant_behind_three_routes`, with static imports:
  /// `main.js` -> `x.js` -> `y.js` -> `dep.js?split`.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn deleted_variant_behind_two_unused_modules() {
    let (dir, engine, reported) = lazy_fixture_with_plugins(
      "deleted-variant-two-unused-modules",
      &[
        ("main.js", "import './x.js';\nimport.meta.hot.accept();\n"),
        ("x.js", "import './y.js';\n"),
        ("y.js", "import './dep.js?split';\n"),
        ("dep.js", "export const value = 1;\n"),
      ],
      |_| {},
      vec![rolldown::plugin::Plugin::new_shared(QueryLoadFallback)],
    );
    engine.run().await.unwrap();

    let main = "import.meta.hot.accept();\n";
    let delete =
      edit_and_update(&engine, &reported, &dir, &[("main.js", Some(main)), ("dep.js", None)]).await;
    let main = "console.log(2);\nimport.meta.hot.accept();\n";
    let edit = edit_and_update(&engine, &reported, &dir, &[("main.js", Some(main))]).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(delete.len() == 1 && delete[0].contains("dep.js"), "{delete:#?}");
    assert!(edit.is_empty(), "a later update must not fail: {edit:#?}");
  }

  /// `main.js` -> `a.js` -> `b.js`. A broken `b.js` stays out of the retry queue once `main.js`
  /// stops importing `a.js`, so the next edit works. When `main.js` imports `a.js` again, the
  /// update fetches `a.js` and `b.js` again. So the error of `b.js` comes back, and it stays until
  /// `b.js` is fixed.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dropped_file_reports_its_error_when_its_import_comes_back() {
    let with_a = "import './a.js';\nimport.meta.hot.accept();\n";
    let (dir, engine, reported) = lazy_fixture_with_plugins(
      "dropped-file-import-comes-back",
      &[("main.js", with_a), ("a.js", "import './b.js';\n"), ("b.js", "export const b = 1;\n")],
      |_| {},
      Vec::new(),
    );
    engine.run().await.unwrap();

    let mut errors = Vec::new();
    for edits in [
      [("b.js", Some("export const b = ;\n"))],
      [("main.js", Some("import.meta.hot.accept();\n"))],
      [("main.js", Some("console.log(0);\nimport.meta.hot.accept();\n"))],
      [("main.js", Some(with_a))],
      [("main.js", Some("import './a.js';\nconsole.log(1);\nimport.meta.hot.accept();\n"))],
      [("b.js", Some("export const b = 2;\n"))],
    ] {
      errors.push(edit_and_update(&engine, &reported, &dir, &edits).await);
    }

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    // Only `b.js` has a syntax error.
    let failed = errors
      .iter()
      .map(|errors| errors.iter().any(|error| error.contains("PARSE_ERROR")))
      .collect::<Vec<_>>();
    assert_eq!(failed, [true, true, false, true, true, false], "{errors:#?}");
    assert!(reported.patched("b.js"), "the fix of b.js is patched");
  }

  /// `main.js` -> `a.js` -> `b.js`. An edit makes `b.js` import a missing `c.js`. Once `main.js`
  /// stops importing `a.js`, `b.js` stays out of the retry queue. Then `c.js` is created, which
  /// changes no module. When `main.js` imports `a.js` again, the update fetches `b.js` again with
  /// success, and the patch carries the new `b.js`. `a.js` did not change, so the patch leaves it
  /// out.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dropped_file_fetched_again_is_patched() {
    let with_a = "import './a.js';\nimport.meta.hot.accept();\n";
    let (dir, engine, reported) = lazy_fixture_with_plugins(
      "dropped-file-fetched-again",
      &[("main.js", with_a), ("a.js", "import './b.js';\n"), ("b.js", "export const b = 1;\n")],
      |_| {},
      Vec::new(),
    );
    engine.run().await.unwrap();

    let mut errors = Vec::new();
    for edits in [
      [("b.js", Some("import './c.js';\nexport const b = 2;\n"))],
      [("main.js", Some("import.meta.hot.accept();\n"))],
      [("c.js", Some("export const c = 1;\n"))],
    ] {
      errors.push(edit_and_update(&engine, &reported, &dir, &edits).await);
    }
    assert!(!reported.patched("b.js"), "b.js is not patched before its import comes back");
    errors.push(edit_and_update(&engine, &reported, &dir, &[("main.js", Some(with_a))]).await);

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let failed = errors.iter().map(|errors| !errors.is_empty()).collect::<Vec<_>>();
    assert_eq!(failed, [true, true, false, false], "{errors:#?}");
    assert!(reported.patched("b.js"), "the patch carries the new b.js");
    assert!(!reported.patched("a.js"), "a.js did not change");
  }

  /// Native build warnings such as `EVAL` and `UNRESOLVED_IMPORT` must be forwarded
  /// to `on_log` in dev mode, matching the normal and watch build paths (#12004).
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_calls_on_log_for_native_warnings() {
    use rolldown::{CodeSplittingMode, DevModeOptions, ExperimentalOptions};
    use rolldown_common::{Log, LogLevel, OnLog};

    let dir =
      std::env::temp_dir().join(format!("rolldown-dev-native-warnings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(
      dir.join("entry.js"),
      "import { x } from 'missing-pkg';\neval('1');\nconsole.log(x);\n",
    )
    .unwrap();

    let logs = Arc::new(std::sync::Mutex::new(Vec::<(LogLevel, Option<String>)>::new()));
    let logs_clone = Arc::clone(&logs);
    let on_log = OnLog::new(Arc::new(move |level: LogLevel, log: Log| {
      let logs_clone = Arc::clone(&logs_clone);
      Box::pin(async move {
        logs_clone.lock().unwrap().push((level, log.code));
        Ok(())
      })
    }));

    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./entry.js".to_string().into()]),
          cwd: Some(dir.clone()),
          code_splitting: Some(CodeSplittingMode::Bool(false)),
          on_log: Some(on_log),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let recorded = logs.lock().unwrap();
    assert!(
      recorded.iter().any(|(lvl, code)| *lvl == LogLevel::Warn && code.as_deref() == Some("EVAL")),
      "expected EVAL warning via on_log, got: {recorded:?}"
    );
    assert!(
      recorded
        .iter()
        .any(|(lvl, code)| *lvl == LogLevel::Warn && code.as_deref() == Some("UNRESOLVED_IMPORT")),
      "expected UNRESOLVED_IMPORT warning via on_log, got: {recorded:?}"
    );
  }

  /// Returning an error from `on_log` promotes a native warning to a build error:
  /// `on_output` receives `Err` and `get_bundle_state()` marks `last_build_errored`.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_on_log_error_promotes_native_warning_to_build_error() {
    use rolldown::{CodeSplittingMode, DevModeOptions, ExperimentalOptions};
    use rolldown_common::{Log, LogLevel, OnLog};

    let dir =
      std::env::temp_dir().join(format!("rolldown-dev-onlog-promote-error-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("entry.js"), "import { x } from 'missing-pkg';\nconsole.log(x);\n")
      .unwrap();

    let on_log = OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
      Box::pin(async move {
        if log.code.as_deref() == Some("UNRESOLVED_IMPORT") {
          anyhow::bail!("promoted unresolved import");
        }
        Ok(())
      })
    }));

    let outputs = Arc::new(std::sync::Mutex::new(Vec::<Result<(), String>>::new()));
    let outputs_clone = Arc::clone(&outputs);
    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./entry.js".to_string().into()]),
          cwd: Some(dir.clone()),
          code_splitting: Some(CodeSplittingMode::Bool(false)),
          on_log: Some(on_log),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        on_output: Some(Arc::new(move |res| {
          outputs_clone.lock().unwrap().push(res.map(|_| ()).map_err(|err| format!("{err:?}")));
        })),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();
    let state = engine.get_bundle_state().await.unwrap();
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let recorded = outputs.lock().unwrap();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    let err = recorded[0].as_ref().expect_err("promoted warning must fail on_output");
    assert!(err.contains("promoted unresolved import"), "{err}");
    assert!(state.last_build_errored, "promoted warning must mark last_build_errored");
  }

  /// `log_level: Silent` suppresses all native warnings, and `checks` filters disabled kinds.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_respects_log_level_and_checks_for_native_warnings() {
    use rolldown::{ChecksOptions, CodeSplittingMode, DevModeOptions, ExperimentalOptions};
    use rolldown_common::{Log, LogLevel, OnLog};

    let dir =
      std::env::temp_dir().join(format!("rolldown-dev-warnings-filter-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(
      dir.join("entry.js"),
      "import { x } from 'missing-pkg';\neval('1');\nconsole.log(x);\n",
    )
    .unwrap();

    // Case 1: log_level == Silent suppresses everything.
    let silent_logs = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let silent_logs_clone = Arc::clone(&silent_logs);
    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./entry.js".to_string().into()]),
          cwd: Some(dir.clone()),
          code_splitting: Some(CodeSplittingMode::Bool(false)),
          log_level: Some(LogLevel::Silent),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            let silent_logs_clone = Arc::clone(&silent_logs_clone);
            Box::pin(async move {
              silent_logs_clone.lock().unwrap().push(log.code);
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();
    engine.run().await.unwrap();
    engine.close().await.unwrap();
    assert!(silent_logs.lock().unwrap().is_empty(), "{:?}", silent_logs.lock().unwrap());

    // Case 2: checks.eval = false filters EVAL while keeping UNRESOLVED_IMPORT.
    let filtered_logs = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let filtered_logs_clone = Arc::clone(&filtered_logs);
    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./entry.js".to_string().into()]),
          cwd: Some(dir.clone()),
          code_splitting: Some(CodeSplittingMode::Bool(false)),
          checks: Some(ChecksOptions { eval: Some(false), ..Default::default() }),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            let filtered_logs_clone = Arc::clone(&filtered_logs_clone);
            Box::pin(async move {
              filtered_logs_clone.lock().unwrap().push(log.code);
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();
    engine.run().await.unwrap();
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let recorded = filtered_logs.lock().unwrap();
    assert!(
      !recorded.iter().any(|code| code.as_deref() == Some("EVAL")),
      "EVAL must be filtered when checks.eval is false: {recorded:?}"
    );
    assert!(
      recorded.iter().any(|code| code.as_deref() == Some("UNRESOLVED_IMPORT")),
      "UNRESOLVED_IMPORT must still be reported: {recorded:?}"
    );
  }

  /// Native warnings introduced by an edit must reach `on_log` once during both HMR-only
  /// updates (`RebuildStrategy::Never`) and `HmrRebuild` (`RebuildStrategy::Always`), without
  /// emitting scan-stage warnings twice while still emitting post-scan rebuild warnings.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_calls_on_log_for_hmr_and_partial_rebuild_warnings() {
    use rolldown::{DevModeOptions, ExperimentalOptions};
    use rolldown_common::{Log, LogLevel, OnLog, WatcherChangeKind};

    // Part 1: HMR-only (`RebuildStrategy::Never`).
    let dir = std::env::temp_dir()
      .join(format!("rolldown-dev-hmr-rebuild-warnings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("main.js"), "import './dep.js';\n").unwrap();
    std::fs::write(dir.join("dep.js"), "export const v = 1;\n").unwrap();

    let logs = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let logs_clone = Arc::clone(&logs);
    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            let logs_clone = Arc::clone(&logs_clone);
            Box::pin(async move {
              logs_clone.lock().unwrap().push(log.code);
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        rebuild_strategy: Some(crate::RebuildStrategy::Never),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();
    assert!(logs.lock().unwrap().is_empty(), "initial clean build has no warnings");

    std::fs::write(
      dir.join("dep.js"),
      "import { x } from 'missing-hmr-pkg';\neval('1');\nexport const v = x;\n",
    )
    .unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "dep.js", WatcherChangeKind::Update)).await;
    {
      let recorded = logs.lock().unwrap();
      assert_eq!(
        recorded.iter().filter(|c| c.as_deref() == Some("EVAL")).count(),
        1,
        "HMR stage must emit EVAL once: {recorded:?}"
      );
      assert_eq!(
        recorded.iter().filter(|c| c.as_deref() == Some("UNRESOLVED_IMPORT")).count(),
        1,
        "HMR stage must emit UNRESOLVED_IMPORT once: {recorded:?}"
      );
    }
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    // Part 2: `HmrRebuild` (`RebuildStrategy::Always`) through `DevEngine`.
    let dir = std::env::temp_dir()
      .join(format!("rolldown-dev-always-rebuild-warnings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("main.js"), "import { v } from './dep.js';\nexport const m = v;\n")
      .unwrap();
    std::fs::write(dir.join("dep.js"), "export const v = 1;\n").unwrap();

    let logs = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let logs_clone = Arc::clone(&logs);
    let output_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let output_count_clone = Arc::clone(&output_count);
    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          checks: Some(rolldown::ChecksOptions {
            circular_dependency: Some(true),
            ..Default::default()
          }),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            let logs_clone = Arc::clone(&logs_clone);
            Box::pin(async move {
              logs_clone.lock().unwrap().push(log.code);
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        rebuild_strategy: Some(crate::RebuildStrategy::Always),
        on_output: Some(Arc::new(move |res| {
          if let Err(err) = res {
            panic!("rebuild should succeed: {err:?}");
          }
          output_count_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();
    assert_eq!(output_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(logs.lock().unwrap().is_empty(), "initial clean build has no warnings");

    // Edit dep.js to introduce scan warnings (EVAL, UNRESOLVED_IMPORT) and a link-stage warning
    // (CIRCULAR_DEPENDENCY). Each warning must reach `on_log` exactly once.
    std::fs::write(
      dir.join("dep.js"),
      "import { m } from './main.js';\nimport { y } from 'missing-rebuild-pkg';\neval('2');\nexport const v = [m, y];\n",
    )
    .unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "dep.js", WatcherChangeKind::Update)).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(
      output_count.load(std::sync::atomic::Ordering::SeqCst),
      2,
      "partial rebuild must run through BundlingTask::rebuild()"
    );
    let recorded = logs.lock().unwrap();
    assert_eq!(
      recorded.iter().filter(|c| c.as_deref() == Some("EVAL")).count(),
      1,
      "HmrRebuild must emit EVAL once, not twice: {recorded:?}"
    );
    assert_eq!(
      recorded.iter().filter(|c| c.as_deref() == Some("UNRESOLVED_IMPORT")).count(),
      1,
      "HmrRebuild must emit UNRESOLVED_IMPORT once, not twice: {recorded:?}"
    );
    assert_eq!(
      recorded.iter().filter(|c| c.as_deref() == Some("CIRCULAR_DEPENDENCY")).count(),
      1,
      "HmrRebuild must still emit link-stage CIRCULAR_DEPENDENCY warning once: {recorded:?}"
    );
  }

  /// The warnings of a failed build reach `on_log` once: when the first build fails, when the HMR
  /// stage and the rebuild of one task fail to scan the same edit, and when the rebuild fails to
  /// link an edit whose scan warnings the HMR stage already sent.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_calls_on_log_once_for_the_warnings_of_a_failed_build() {
    use rolldown::{DevModeOptions, ExperimentalOptions};
    use rolldown_common::{Log, LogLevel, OnLog, WatcherChangeKind};

    let dir =
      std::env::temp_dir().join(format!("rolldown-dev-failed-warnings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    let unresolved = "import './absent.js';\neval('1');\n";
    let missing_export = "import { absent } from './dep.js';\neval('1');\nconsole.log(absent);\n";
    std::fs::write(dir.join("main.js"), unresolved).unwrap();
    std::fs::write(dir.join("dep.js"), "export const dep = 1;\n").unwrap();

    let logs = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let logs_clone = Arc::clone(&logs);
    let failed = Arc::new(std::sync::Mutex::new(Vec::<bool>::new()));
    let failed_clone = Arc::clone(&failed);
    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            let logs_clone = Arc::clone(&logs_clone);
            Box::pin(async move {
              logs_clone.lock().unwrap().push(log.code);
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        rebuild_strategy: Some(crate::RebuildStrategy::Always),
        on_hmr_updates: Some(Arc::new(|_| Box::pin(std::future::ready(())))),
        on_output: Some(Arc::new(move |res| failed_clone.lock().unwrap().push(res.is_err()))),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();
    assert_eq!(std::mem::take(&mut *logs.lock().unwrap()), [Some("EVAL".to_string())]);

    for source in ["eval('1');\n", unresolved, "eval('2');\n", missing_export] {
      std::fs::write(dir.join("main.js"), source).unwrap();
      engine
        .ensure_task_with_changed_files(changed(&dir, "main.js", WatcherChangeKind::Update))
        .await;
      let codes = std::mem::take(&mut *logs.lock().unwrap());
      assert_eq!(codes, [Some("EVAL".to_string())], "{source}");
    }

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(*failed.lock().unwrap(), [true, false, true, false, true]);
  }

  /// A failed HMR-only scan still sends the warnings collected before its error.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_calls_on_log_for_failed_hmr_scan_without_rebuild() {
    use rolldown::{DevModeOptions, ExperimentalOptions};
    use rolldown_common::{Log, LogLevel, OnLog, WatcherChangeKind};

    let dir = std::env::temp_dir()
      .join(format!("rolldown-dev-failed-hmr-scan-never-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("main.js"), "eval('1');\n").unwrap();

    let logs = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let logs_clone = Arc::clone(&logs);
    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            let logs_clone = Arc::clone(&logs_clone);
            Box::pin(async move {
              logs_clone.lock().unwrap().push(log.code);
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        rebuild_strategy: Some(crate::RebuildStrategy::Never),
        on_hmr_updates: Some(Arc::new(|_| Box::pin(std::future::ready(())))),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();
    assert_eq!(std::mem::take(&mut *logs.lock().unwrap()), [Some("EVAL".to_string())]);
    std::fs::write(dir.join("main.js"), "import './absent.js';\neval('1');\n").unwrap();
    engine
      .ensure_task_with_changed_files(changed(&dir, "main.js", WatcherChangeKind::Update))
      .await;
    let codes = std::mem::take(&mut *logs.lock().unwrap());

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(codes, [Some("EVAL".to_string())]);
  }

  /// When `on_log` promotes a warning to an error during `RebuildStrategy::Always`, the partial
  /// scan must not be committed to the cache: a subsequent unrelated edit must still fail until
  /// the offending file is fixed, and each edit must invoke `on_log` only once.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_rebuild_promoted_warning_persists_across_unrelated_edit() {
    use rolldown::{CodeSplittingMode, DevModeOptions, ExperimentalOptions};
    use rolldown_common::{Log, LogLevel, OnLog, Output, WatcherChangeKind};

    let dir = std::env::temp_dir()
      .join(format!("rolldown-dev-rebuild-promoted-warning-persist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(
      dir.join("main.js"),
      "import { a } from './a.js';\nimport { b } from './b.js';\nconsole.log(a, b);\n",
    )
    .unwrap();
    std::fs::write(dir.join("a.js"), "export const a = 'a1';\n").unwrap();
    std::fs::write(dir.join("b.js"), "export const b = 'b1';\n").unwrap();

    let logs = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let logs_clone = Arc::clone(&logs);
    let outputs = Arc::new(std::sync::Mutex::new(Vec::<Result<String, String>>::new()));
    let outputs_clone = Arc::clone(&outputs);
    let hmr_results = Arc::new(std::sync::Mutex::new(Vec::<Result<(), String>>::new()));
    let hmr_results_clone = Arc::clone(&hmr_results);

    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          code_splitting: Some(CodeSplittingMode::Bool(false)),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            let logs_clone = Arc::clone(&logs_clone);
            Box::pin(async move {
              logs_clone.lock().unwrap().push(log.code.clone());
              if log.code.as_deref() == Some("UNRESOLVED_IMPORT") {
                anyhow::bail!("promoted unresolved import");
              }
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        rebuild_strategy: Some(crate::RebuildStrategy::Always),
        on_hmr_updates: Some(Arc::new(move |res| {
          hmr_results_clone.lock().unwrap().push(res.map(|_| ()).map_err(|err| format!("{err:?}")));
          Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
        })),
        on_output: Some(Arc::new(move |res| {
          let entry = res
            .map(|output| {
              output
                .assets
                .into_iter()
                .filter_map(|asset| match asset {
                  Output::Chunk(chunk) => Some(chunk.code.clone()),
                  Output::Asset(_) => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
            })
            .map_err(|err| format!("{err:?}"));
          outputs_clone.lock().unwrap().push(entry);
        })),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();
    assert_eq!(outputs.lock().unwrap().len(), 1);
    outputs.lock().unwrap()[0].as_ref().unwrap();

    // Step 1: Edit a.js to add an unresolved import. Both HMR and rebuild fail, and on_log runs once.
    std::fs::write(dir.join("a.js"), "import 'missing-x';\nexport const a = 'a-bad';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "a.js", WatcherChangeKind::Update)).await;
    let state_after_a = engine.get_bundle_state().await.unwrap();
    assert!(state_after_a.last_build_errored);
    assert_eq!(
      logs.lock().unwrap().iter().filter(|c| c.as_deref() == Some("UNRESOLVED_IMPORT")).count(),
      1,
      "edit to a.js must invoke on_log once, not twice: {:?}",
      logs.lock().unwrap()
    );
    hmr_results.lock().unwrap().last().unwrap().as_ref().unwrap_err();
    outputs.lock().unwrap().last().unwrap().as_ref().unwrap_err();

    // Step 2: Edit unrelated b.js. a.js must be rescanned so the build still fails instead of
    // succeeding with `missing-x` in the output.
    logs.lock().unwrap().clear();
    std::fs::write(dir.join("b.js"), "export const b = 'b2';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "b.js", WatcherChangeKind::Update)).await;
    let state_after_b = engine.get_bundle_state().await.unwrap();
    assert!(state_after_b.last_build_errored, "unrelated edit must not clear rejected warning");
    assert_eq!(
      logs.lock().unwrap().iter().filter(|c| c.as_deref() == Some("UNRESOLVED_IMPORT")).count(),
      1,
      "unrelated edit must re-check a.js via on_log once: {:?}",
      logs.lock().unwrap()
    );
    hmr_results.lock().unwrap().last().unwrap().as_ref().unwrap_err();
    outputs.lock().unwrap().last().unwrap().as_ref().unwrap_err();

    // Step 3: Fix a.js. Both a.js and the queued b.js edit now build cleanly.
    logs.lock().unwrap().clear();
    std::fs::write(dir.join("a.js"), "export const a = 'a2';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "a.js", WatcherChangeKind::Update)).await;
    let state_after_fix = engine.get_bundle_state().await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(!state_after_fix.last_build_errored);
    assert!(logs.lock().unwrap().is_empty());
    let final_code = outputs.lock().unwrap().last().unwrap().as_ref().unwrap().clone();
    assert!(final_code.contains("a2") && final_code.contains("b2"), "{final_code}");
    assert!(!final_code.contains("missing-x"), "{final_code}");
  }

  /// When a file changes on disk between the HMR scan and the rebuild scan of the same
  /// `HmrRebuild` task, warnings from a newly discovered (or re-edited) module must still reach
  /// `on_log` and revert the partial scan if `on_log` throws, rather than being dropped and
  /// cached forever.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_hmr_rebuild_emits_warning_for_module_discovered_after_hmr_scan() {
    use rolldown::{CodeSplittingMode, DevModeOptions, ExperimentalOptions};
    use rolldown_common::{Log, LogLevel, OnLog, Output, WatcherChangeKind};
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = std::env::temp_dir()
      .join(format!("rolldown-dev-hmr-rebuild-mid-task-edit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("main.js"), "import { a } from './a.js';\nconsole.log(a);\n").unwrap();
    std::fs::write(dir.join("a.js"), "export const a = 'a1';\n").unwrap();
    std::fs::write(dir.join("c.js"), "eval('1');\nexport const c = 'c1';\n").unwrap();

    let logs: Arc<std::sync::Mutex<Vec<Option<String>>>> =
      Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_clone = Arc::clone(&logs);
    let hmr_results: Arc<std::sync::Mutex<Vec<Result<(), String>>>> =
      Arc::new(std::sync::Mutex::new(Vec::new()));
    let hmr_results_clone = Arc::clone(&hmr_results);
    let outputs: Arc<std::sync::Mutex<Vec<Result<String, String>>>> =
      Arc::new(std::sync::Mutex::new(Vec::new()));
    let outputs_clone = Arc::clone(&outputs);

    let inject_edit_once = Arc::new(AtomicBool::new(true));
    let inject_edit_once_clone = Arc::clone(&inject_edit_once);
    let a_path = dir.join("a.js");

    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          cwd: Some(dir.clone()),
          input: Some(vec!["./main.js".to_string().into()]),
          code_splitting: Some(CodeSplittingMode::Bool(false)),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            let logs_clone = Arc::clone(&logs_clone);
            Box::pin(async move {
              logs_clone.lock().unwrap().push(log.code.clone());
              if log.code.as_deref() == Some("EVAL") {
                anyhow::bail!("promoted eval warning");
              }
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        rebuild_strategy: Some(crate::RebuildStrategy::Always),
        on_hmr_updates: Some(Arc::new(move |res| {
          hmr_results_clone.lock().unwrap().push(res.map(|_| ()).map_err(|err| format!("{err:?}")));
          // Simulate a save arriving after the HMR scan completes and before `rebuild()` scans
          // in the same `HmrRebuild` task.
          if inject_edit_once_clone.swap(false, Ordering::SeqCst) {
            std::fs::write(&a_path, "import { c } from './c.js';\nexport const a = c + '-a3';\n")
              .unwrap();
          }
          Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
        })),
        on_output: Some(Arc::new(move |res| {
          let entry = res
            .map(|output| {
              output
                .assets
                .into_iter()
                .filter_map(|asset| match asset {
                  Output::Chunk(chunk) => Some(chunk.code.clone()),
                  Output::Asset(_) => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
            })
            .map_err(|err| format!("{err:?}"));
          outputs_clone.lock().unwrap().push(entry);
        })),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();
    outputs.lock().unwrap()[0].as_ref().unwrap();

    // Step 1: Save clean a.js. HMR scan sees no warning and succeeds, then on_hmr_updates writes
    // the new a.js importing c.js (which has eval('1')) before rebuild() scans.
    std::fs::write(dir.join("a.js"), "export const a = 'a2';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "a.js", WatcherChangeKind::Update)).await;
    let state_after_step1 = engine.get_bundle_state().await.unwrap();
    hmr_results.lock().unwrap().last().unwrap().as_ref().unwrap();
    outputs.lock().unwrap().last().unwrap().as_ref().unwrap_err();
    assert!(state_after_step1.last_build_errored);
    assert_eq!(
      logs.lock().unwrap().iter().filter(|c| c.as_deref() == Some("EVAL")).count(),
      1,
      "rebuild must emit EVAL for newly discovered c.js: {:?}",
      logs.lock().unwrap()
    );

    // Step 2: Resave a.js still importing c.js. Because rebuild() reverted c.js rather than
    // caching it, c.js must be scanned again and still trigger EVAL.
    logs.lock().unwrap().clear();
    std::fs::write(dir.join("a.js"), "import { c } from './c.js';\nexport const a = c + '-a4';\n")
      .unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "a.js", WatcherChangeKind::Update)).await;
    let state_after_step2 = engine.get_bundle_state().await.unwrap();
    outputs.lock().unwrap().last().unwrap().as_ref().unwrap_err();
    assert!(state_after_step2.last_build_errored);
    assert_eq!(
      logs.lock().unwrap().iter().filter(|c| c.as_deref() == Some("EVAL")).count(),
      1,
      "c.js must not be cached after rebuild rejected it: {:?}",
      logs.lock().unwrap()
    );

    // Step 3: Remove eval from c.js and resave a.js; build recovers cleanly.
    logs.lock().unwrap().clear();
    std::fs::write(dir.join("c.js"), "export const c = 'c2';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "a.js", WatcherChangeKind::Update)).await;
    let state_after_fix = engine.get_bundle_state().await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(!state_after_fix.last_build_errored);
    assert!(logs.lock().unwrap().is_empty());
    let final_code = outputs.lock().unwrap().last().unwrap().as_ref().unwrap().clone();
    assert!(final_code.contains("c2") && final_code.contains("-a4"), "{final_code}");
  }

  /// Exercises the partial-scan revert inside `BundlingTask::rebuild()` directly: a `hotUpdate`
  /// hook returns `[]` so the HMR stage does not scan the changed file at all, leaving `rebuild()`
  /// as the first scan to see the warning. When `on_log` throws, `rebuild()` must revert the
  /// partial scan and queue the file in `pending_rescans` so an unrelated edit still fails.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_rebuild_only_promoted_warning_reverts_partial_scan() {
    use rolldown::plugin::{
      HookHotUpdateArgs, HookHotUpdateReturn, HookUsage, Plugin, PluginContext,
    };
    use rolldown::{CodeSplittingMode, DevModeOptions, ExperimentalOptions};
    use rolldown_common::{HmrUpdate, Log, LogLevel, OnLog, Output, WatcherChangeKind};
    use std::borrow::Cow;

    #[derive(Debug)]
    struct SuppressHotUpdatePlugin;

    impl Plugin for SuppressHotUpdatePlugin {
      fn name(&self) -> Cow<'static, str> {
        Cow::Borrowed("suppress-hot-update")
      }

      fn register_hook_usage(&self) -> HookUsage {
        HookUsage::HotUpdate
      }

      async fn hot_update(
        &self,
        _ctx: &PluginContext,
        _args: &HookHotUpdateArgs,
      ) -> HookHotUpdateReturn {
        Ok(Some(vec![]))
      }
    }

    let dir = std::env::temp_dir()
      .join(format!("rolldown-dev-rebuild-only-promoted-warning-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(
      dir.join("main.js"),
      "import { a } from './a.js';\nimport { b } from './b.js';\nconsole.log(a, b);\n",
    )
    .unwrap();
    std::fs::write(dir.join("a.js"), "export const a = 'a1';\n").unwrap();
    std::fs::write(dir.join("b.js"), "export const b = 'b1';\n").unwrap();

    let logs: Arc<std::sync::Mutex<Vec<Option<String>>>> =
      Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_clone = Arc::clone(&logs);
    let hmr_all_noop: Arc<std::sync::Mutex<Vec<Result<bool, String>>>> =
      Arc::new(std::sync::Mutex::new(Vec::new()));
    let hmr_all_noop_clone = Arc::clone(&hmr_all_noop);
    let outputs: Arc<std::sync::Mutex<Vec<Result<String, String>>>> =
      Arc::new(std::sync::Mutex::new(Vec::new()));
    let outputs_clone = Arc::clone(&outputs);

    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          cwd: Some(dir.clone()),
          input: Some(vec!["./main.js".to_string().into()]),
          code_splitting: Some(CodeSplittingMode::Bool(false)),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            let logs_clone = Arc::clone(&logs_clone);
            Box::pin(async move {
              logs_clone.lock().unwrap().push(log.code.clone());
              if log.code.as_deref() == Some("UNRESOLVED_IMPORT") {
                anyhow::bail!("promoted unresolved import");
              }
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![Plugin::new_shared(SuppressHotUpdatePlugin)],
      ),
      crate::DevOptions {
        hot_update: Some(true),
        rebuild_strategy: Some(crate::RebuildStrategy::Always),
        on_hmr_updates: Some(Arc::new(move |res| {
          let entry = res
            .map(|(update, _)| matches!(update, HmrUpdate::Noop))
            .map_err(|err| format!("{err:?}"));
          hmr_all_noop_clone.lock().unwrap().push(entry);
          Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
        })),
        on_output: Some(Arc::new(move |res| {
          let entry = res
            .map(|output| {
              output
                .assets
                .into_iter()
                .filter_map(|asset| match asset {
                  Output::Chunk(chunk) => Some(chunk.code.clone()),
                  Output::Asset(_) => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
            })
            .map_err(|err| format!("{err:?}"));
          outputs_clone.lock().unwrap().push(entry);
        })),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();
    outputs.lock().unwrap()[0].as_ref().unwrap();

    // Step 1: Edit a.js to add an unresolved import. hotUpdate returns [], so HMR is a Noop and
    // rebuild() is the first scan to see UNRESOLVED_IMPORT.
    std::fs::write(dir.join("a.js"), "import 'missing-x';\nexport const a = 'a-bad';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "a.js", WatcherChangeKind::Update)).await;
    let state_after_a = engine.get_bundle_state().await.unwrap();
    assert!(*hmr_all_noop.lock().unwrap().last().unwrap().as_ref().unwrap());
    outputs.lock().unwrap().last().unwrap().as_ref().unwrap_err();
    assert!(state_after_a.last_build_errored);
    assert_eq!(
      logs.lock().unwrap().iter().filter(|c| c.as_deref() == Some("UNRESOLVED_IMPORT")).count(),
      1,
      "rebuild must report UNRESOLVED_IMPORT once: {:?}",
      logs.lock().unwrap()
    );

    // Step 2: Edit unrelated b.js. Because rebuild() reverted the partial scan in Step 1 and
    // queued a.js in pending_rescans, Step 2 rescans queued a.js and fails again instead of
    // succeeding with `missing-x` in the output.
    logs.lock().unwrap().clear();
    std::fs::write(dir.join("b.js"), "export const b = 'b2';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "b.js", WatcherChangeKind::Update)).await;
    let state_after_b = engine.get_bundle_state().await.unwrap();
    hmr_all_noop.lock().unwrap().last().unwrap().as_ref().unwrap_err();
    outputs.lock().unwrap().last().unwrap().as_ref().unwrap_err();
    assert!(state_after_b.last_build_errored, "unrelated edit must not clear rebuild revert");
    assert_eq!(
      logs.lock().unwrap().iter().filter(|c| c.as_deref() == Some("UNRESOLVED_IMPORT")).count(),
      1,
      "unrelated edit must rescan queued a.js once: {:?}",
      logs.lock().unwrap()
    );

    // Step 3: Fix a.js. Both a.js and queued b.js now build cleanly.
    logs.lock().unwrap().clear();
    std::fs::write(dir.join("a.js"), "export const a = 'a2';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "a.js", WatcherChangeKind::Update)).await;
    let state_after_fix = engine.get_bundle_state().await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(!state_after_fix.last_build_errored);
    assert!(logs.lock().unwrap().is_empty());
    let final_code = outputs.lock().unwrap().last().unwrap().as_ref().unwrap().clone();
    assert!(final_code.contains("a2") && final_code.contains("b2"), "{final_code}");
    assert!(!final_code.contains("missing-x"), "{final_code}");
  }

  /// Native warnings inside a lazily compiled route reach `on_log`, and an `on_log` error
  /// fails the lazy compile without allowing a repeat visit to bypass the warning check.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_calls_on_log_for_lazy_compile_warnings() {
    use rolldown_common::{Log, LogLevel, OnLog};
    use std::sync::atomic::{AtomicBool, Ordering};

    let promote = Arc::new(AtomicBool::new(true));
    let promote_clone = Arc::clone(&promote);
    let logs = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let logs_clone = Arc::clone(&logs);

    let (dir, engine, _reported) = lazy_fixture_reported(
      "lazy-compile-warnings",
      &[
        ("main.js", "import('./lazy.js');\n"),
        ("lazy.js", "import { x } from 'missing-lazy-pkg';\neval('1');\nexport const v = x;\n"),
      ],
      |options| {
        options.on_log = Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
          let logs_clone = Arc::clone(&logs_clone);
          let promote_clone = Arc::clone(&promote_clone);
          Box::pin(async move {
            logs_clone.lock().unwrap().push(log.code.clone());
            if promote_clone.load(Ordering::Relaxed)
              && log.code.as_deref() == Some("UNRESOLVED_IMPORT")
            {
              anyhow::bail!("promoted lazy unresolved import");
            }
            Ok(())
          })
        })));
      },
    );

    engine.run().await.unwrap();

    // First visit: on_log promotes UNRESOLVED_IMPORT to an error.
    let first = visit(&engine, "lazy.js").await;
    let first_err = format!("{:?}", first.expect_err("promoted warning must fail lazy compile"));
    assert!(first_err.contains("promoted lazy unresolved import"), "{first_err}");

    // Repeat visit while still promoting: must not silently serve the merged route.
    let second = visit(&engine, "lazy.js").await;
    let second_err = format!("{:?}", second.expect_err("repeat visit must re-check warnings"));
    assert!(second_err.contains("promoted lazy unresolved import"), "{second_err}");

    // Once on_log stops throwing, lazy compile succeeds and emits both warnings.
    logs.lock().unwrap().clear();
    promote.store(false, Ordering::Relaxed);
    visit(&engine, "lazy.js").await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let recorded = logs.lock().unwrap();
    assert!(
      recorded.iter().any(|c| c.as_deref() == Some("EVAL")),
      "lazy compile must emit EVAL warning: {recorded:?}"
    );
    assert!(
      recorded.iter().any(|c| c.as_deref() == Some("UNRESOLVED_IMPORT")),
      "lazy compile must emit UNRESOLVED_IMPORT warning: {recorded:?}"
    );
  }

  /// A lazy scan sends the warnings it collected before failing; no rebuild follows the pull.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_calls_on_log_for_failed_lazy_scan() {
    use rolldown_common::{Log, LogLevel, OnLog};

    let logs = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let logs_clone = Arc::clone(&logs);
    let (dir, engine, _reported) = lazy_fixture_reported(
      "lazy-failed-scan-warnings",
      &[("main.js", "import('./lazy.js');\n"), ("lazy.js", "export const value = 1;\n")],
      |options| {
        options.on_log = Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
          let logs_clone = Arc::clone(&logs_clone);
          Box::pin(async move {
            logs_clone.lock().unwrap().push(log.code);
            Ok(())
          })
        })));
      },
    );

    engine.run().await.unwrap();
    std::fs::write(dir.join("lazy.js"), "import './absent.js';\neval('1');\n").unwrap();
    let failed = format!("{:?}", visit(&engine, "lazy.js").await.expect_err("broken lazy route"));
    let codes = std::mem::take(&mut *logs.lock().unwrap());

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(failed.contains("UNRESOLVED_IMPORT"), "{failed}");
    assert_eq!(codes, [Some("EVAL".to_string())]);
  }

  /// Helper plugin that emits a clean asset and two conflicting assets when transforming a
  /// matching module, causing `file_emitter.add_additional_files` to produce `FILE_NAME_CONFLICT`.
  #[cfg(feature = "testing")]
  #[derive(Debug)]
  struct EmitConflictingAssetsPlugin {
    target_suffix: &'static str,
    marker: &'static str,
  }

  #[cfg(feature = "testing")]
  impl rolldown::plugin::Plugin for EmitConflictingAssetsPlugin {
    fn name(&self) -> std::borrow::Cow<'static, str> {
      "emit-conflicting-assets".into()
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
      rolldown::plugin::HookUsage::Transform
    }

    async fn transform(
      &self,
      ctx: rolldown::plugin::SharedTransformPluginContext,
      args: &rolldown::plugin::HookTransformArgs<'_>,
    ) -> rolldown::plugin::HookTransformReturn {
      if args.id.ends_with(self.target_suffix) && args.code.contains(self.marker) {
        ctx
          .emit_file_async(rolldown_common::EmittedAsset {
            name: None,
            original_file_name: None,
            file_name: Some("good.txt".into()),
            immutable: false,
            source: "good".to_string().into(),
          })
          .await?;
        ctx
          .emit_file_async(rolldown_common::EmittedAsset {
            name: None,
            original_file_name: None,
            file_name: Some("conflict.txt".into()),
            immutable: false,
            source: "first".to_string().into(),
          })
          .await?;
        ctx
          .emit_file_async(rolldown_common::EmittedAsset {
            name: None,
            original_file_name: None,
            file_name: Some("CONFLICT.txt".into()),
            immutable: false,
            source: "second".to_string().into(),
          })
          .await?;
      }
      Ok(None)
    }
  }

  /// When `on_log` throws on a warning from `file_emitter.add_additional_files` during HMR:
  /// 1. `on_hmr_updates` receives the error and `on_additional_assets` still delivers the
  ///    already-flushed assets so they are not lost permanently.
  /// 2. The bundler marks the merged update as lost, so the next HMR task upgrades to a full
  ///    build and sends a full reload to clients instead of leaving them with stale `a.js`.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_hmr_still_delivers_additional_assets_when_on_log_throws() {
    use rolldown::{CodeSplittingMode, DevModeOptions, ExperimentalOptions};
    use rolldown_common::{HmrUpdate, Log, LogLevel, OnLog, Output, WatcherChangeKind};

    let dir = std::env::temp_dir()
      .join(format!("rolldown-dev-hmr-assets-onlog-throw-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(
      dir.join("main.js"),
      "import { a } from './a.js';\nimport { b } from './b.js';\nconsole.log(a, b);\n",
    )
    .unwrap();
    std::fs::write(dir.join("a.js"), "export const a = 'a1';\n").unwrap();
    std::fs::write(dir.join("b.js"), "export const b = 'b1';\n").unwrap();

    let delivered_assets = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let delivered_assets_clone = Arc::clone(&delivered_assets);
    let hmr_events = Arc::new(std::sync::Mutex::new(Vec::<Result<Vec<HmrUpdate>, String>>::new()));
    let hmr_events_clone = Arc::clone(&hmr_events);
    let outputs = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let outputs_clone = Arc::clone(&outputs);

    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          code_splitting: Some(CodeSplittingMode::Bool(false)),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            Box::pin(async move {
              if log.code.as_deref() == Some("FILE_NAME_CONFLICT") {
                anyhow::bail!("promoted hmr filename conflict");
              }
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![rolldown::plugin::Plugin::new_shared(EmitConflictingAssetsPlugin {
          target_suffix: "a.js",
          marker: "EMIT_CONFLICT",
        })],
      ),
      crate::DevOptions {
        rebuild_strategy: Some(crate::RebuildStrategy::Never),
        on_hmr_updates: Some(Arc::new(move |res| {
          let recorded = res.map(|(update, _)| vec![update]).map_err(|err| format!("{err:?}"));
          hmr_events_clone.lock().unwrap().push(recorded);
          Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
        })),
        on_output: Some(Arc::new(move |res| {
          if let Ok(output) = res {
            let code = output
              .assets
              .into_iter()
              .filter_map(|asset| match asset {
                Output::Chunk(chunk) => Some(chunk.code.clone()),
                Output::Asset(_) => None,
              })
              .collect::<Vec<_>>()
              .join("\n");
            outputs_clone.lock().unwrap().push(code);
          }
        })),
        on_additional_assets: Some(Arc::new(move |output| {
          delivered_assets_clone
            .lock()
            .unwrap()
            .extend(output.assets.iter().map(|asset| asset.filename().to_owned()));
        })),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();
    assert!(delivered_assets.lock().unwrap().is_empty());

    // Step 1: Edit a.js so add_additional_files triggers FILE_NAME_CONFLICT and on_log throws.
    std::fs::write(dir.join("a.js"), "// EMIT_CONFLICT\nexport const a = 'a2';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "a.js", WatcherChangeKind::Update)).await;
    let state_after_a = engine.get_bundle_state().await.unwrap();

    assert!(state_after_a.last_build_errored, "promoted warning must mark last_build_errored");
    {
      let events = hmr_events.lock().unwrap();
      assert_eq!(events.len(), 1, "{events:?}");
      let err = events[0].as_ref().expect_err("HMR update must fail when on_log throws");
      assert!(err.contains("promoted hmr filename conflict"), "{err}");
    }
    {
      let assets = delivered_assets.lock().unwrap();
      assert!(
        assets.iter().any(|name| name == "good.txt"),
        "good.txt must be delivered: {assets:?}"
      );
      assert!(
        assets.iter().any(|name| name == "conflict.txt"),
        "conflict.txt must be delivered: {assets:?}"
      );
    }

    // Step 2: Edit unrelated b.js. Because a.js was merged into the graph without reaching the
    // client, the lost-update flag must upgrade this task to a full build and full reload.
    std::fs::write(dir.join("b.js"), "export const b = 'b2';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "b.js", WatcherChangeKind::Update)).await;
    let state_after_b = engine.get_bundle_state().await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(!state_after_b.last_build_errored);
    let events = hmr_events.lock().unwrap();
    assert_eq!(events.len(), 2, "{events:?}");
    let reload_updates = events[1].as_ref().expect("recovery task must deliver full reload");
    assert!(
      reload_updates.iter().any(HmrUpdate::is_full_reload),
      "lost HMR patch must trigger FullReload on next edit: {reload_updates:?}"
    );
    let outputs = outputs.lock().unwrap();
    assert_eq!(outputs.len(), 2, "initial build + full recovery rebuild");
    assert!(
      outputs[1].contains("a2") && outputs[1].contains("b2"),
      "full recovery rebuild must contain both a2 and b2: {}",
      outputs[1]
    );
  }

  /// When `on_log` throws on a warning from `file_emitter.add_additional_files` during lazy
  /// compilation, `render_patch` still returns the error AND `on_additional_assets` still
  /// delivers the already-flushed assets so later visits do not miss them.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn dev_engine_lazy_compile_still_delivers_additional_assets_when_on_log_throws() {
    use rolldown::{DevModeOptions, ExperimentalOptions};
    use rolldown_common::{Log, LogLevel, OnLog};

    let dir = std::env::temp_dir()
      .join(format!("rolldown-dev-lazy-assets-onlog-throw-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("main.js"), "import('./lazy.js');\n").unwrap();
    std::fs::write(dir.join("lazy.js"), "// EMIT_CONFLICT\nexport const v = 1;\n").unwrap();

    let delivered_assets = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let delivered_assets_clone = Arc::clone(&delivered_assets);

    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          on_log: Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
            Box::pin(async move {
              if log.code.as_deref() == Some("FILE_NAME_CONFLICT") {
                anyhow::bail!("promoted lazy filename conflict");
              }
              Ok(())
            })
          }))),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions { lazy: Some(true), ..Default::default() }),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![rolldown::plugin::Plugin::new_shared(EmitConflictingAssetsPlugin {
          target_suffix: "lazy.js",
          marker: "EMIT_CONFLICT",
        })],
      ),
      crate::DevOptions {
        on_additional_assets: Some(Arc::new(move |output| {
          delivered_assets_clone
            .lock()
            .unwrap()
            .extend(output.assets.iter().map(|asset| asset.filename().to_owned()));
        })),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    engine.run().await.unwrap();

    let first = visit(&engine, "lazy.js").await;
    let first_err = format!("{:?}", first.expect_err("promoted warning must fail lazy compile"));
    assert!(first_err.contains("promoted lazy filename conflict"), "{first_err}");

    let assets_after_first = delivered_assets.lock().unwrap().clone();
    assert!(
      assets_after_first.iter().any(|name| name == "good.txt"),
      "good.txt must be delivered on first compile: {assets_after_first:?}"
    );
    assert!(
      assets_after_first.iter().any(|name| name == "conflict.txt"),
      "conflict.txt must be delivered on first compile: {assets_after_first:?}"
    );

    // Repeat visit serves the already-merged route without re-scanning; assets were already delivered.
    visit(&engine, "lazy.js").await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// Controls `WatchDepPlugin`. While `fail_build_end` is set, `buildEnd` fails. A failing
  /// `buildEnd` that finds `build_end_gate` set first signals its sender and then waits for its
  /// receiver.
  #[cfg(feature = "testing")]
  #[derive(Debug, Default)]
  struct WatchDepControl {
    fail_build_end: std::sync::atomic::AtomicBool,
    build_end_gate: std::sync::Mutex<
      Option<(futures::channel::oneshot::Sender<()>, futures::channel::oneshot::Receiver<()>)>,
    >,
  }

  /// Registers `dep.txt` as a watch file of `b.ts`. See `WatchDepControl` for `buildEnd`.
  #[cfg(feature = "testing")]
  #[derive(Debug)]
  struct WatchDepPlugin {
    dep: String,
    control: Arc<WatchDepControl>,
  }

  #[cfg(feature = "testing")]
  impl rolldown::plugin::Plugin for WatchDepPlugin {
    fn name(&self) -> std::borrow::Cow<'static, str> {
      "watch-dep".into()
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
      rolldown::plugin::HookUsage::Transform | rolldown::plugin::HookUsage::BuildEnd
    }

    async fn transform(
      &self,
      ctx: rolldown::plugin::SharedTransformPluginContext,
      args: &rolldown::plugin::HookTransformArgs<'_>,
    ) -> rolldown::plugin::HookTransformReturn {
      if args.id.ends_with("b.ts") {
        ctx.add_watch_file(&self.dep);
      }
      Ok(None)
    }

    async fn build_end(
      &self,
      _ctx: &rolldown::plugin::PluginContext,
      _args: Option<&rolldown::plugin::HookBuildEndArgs<'_>>,
    ) -> rolldown::plugin::HookNoopReturn {
      if !self.control.fail_build_end.load(std::sync::atomic::Ordering::SeqCst) {
        return Ok(());
      }
      let gate = self.control.build_end_gate.lock().unwrap().take();
      if let Some((entered, release)) = gate {
        let _ = entered.send(());
        let _ = release.await;
      }
      anyhow::bail!("buildEnd failed");
    }
  }

  /// One `on_hmr_updates` or `on_output` call, in the order the engine made them.
  #[cfg(feature = "testing")]
  #[derive(Debug)]
  enum DevEvent {
    /// The updates and the changed files, or the error.
    Hmr(Result<(Vec<rolldown_common::HmrUpdate>, Vec<String>), String>),
    /// The code of all chunks, or the error.
    Output(Result<String, String>),
  }

  #[cfg(feature = "testing")]
  #[derive(Default)]
  struct DevEvents(std::sync::Mutex<Vec<DevEvent>>);

  #[cfg(feature = "testing")]
  impl DevEvents {
    /// The events since the last call.
    fn take(&self) -> Vec<DevEvent> {
      std::mem::take(&mut *self.0.lock().unwrap())
    }
  }

  #[cfg(feature = "testing")]
  fn assert_full_reload(event: &DevEvent, reason: &str, changed_files: &[std::path::PathBuf]) {
    let DevEvent::Hmr(Ok((updates, files))) = event else {
      panic!("expected a full reload, got {event:?}");
    };
    assert!(
      matches!(
        updates.as_slice(),
        [rolldown_common::HmrUpdate::FullReload { reason: actual }] if actual == reason
      ),
      "expected one `FullReload` with reason {reason:?}, got {updates:?}"
    );
    let expected =
      changed_files.iter().map(|path| path.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert_eq!(files, &expected);
  }

  #[cfg(feature = "testing")]
  fn assert_output_ok(event: &DevEvent, expected_code: &str) {
    let DevEvent::Output(Ok(code)) = event else {
      panic!("expected a successful output, got {event:?}");
    };
    assert!(code.contains(expected_code), "{code}");
  }

  #[cfg(feature = "testing")]
  fn assert_output_err(event: &DevEvent, expected_error: &str) {
    let DevEvent::Output(Err(err)) = event else {
      panic!("expected a failed output, got {event:?}");
    };
    assert!(err.contains(expected_error), "{err}");
  }

  /// A `.ts` project under a `tsconfig.json`: `main.ts` imports `b.ts`, and `WatchDepPlugin`
  /// registers `dep.txt` as a watch file of `b.ts`. HMR tasks do not rebuild
  /// (`RebuildStrategy::Never`). The initial build has run, and one client is connected.
  #[cfg(feature = "testing")]
  async fn watch_dep_fixture(
    name: &str,
    control: Arc<WatchDepControl>,
    configure: impl FnOnce(&mut BundlerOptions),
  ) -> (std::path::PathBuf, super::DevEngine, Arc<DevEvents>) {
    use rolldown::{CodeSplittingMode, DevModeOptions, ExperimentalOptions};
    use rolldown_common::Output;

    let dir = std::env::temp_dir().join(format!("rolldown-dev-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("tsconfig.json"), "{}\n").unwrap();
    std::fs::write(dir.join("main.ts"), "import { b } from './b.ts';\nconsole.log(b);\n").unwrap();
    std::fs::write(dir.join("b.ts"), "export const b: string = 'b1';\n").unwrap();
    std::fs::write(dir.join("dep.txt"), "1\n").unwrap();

    let mut options = BundlerOptions {
      input: Some(vec!["./main.ts".to_string().into()]),
      cwd: Some(dir.clone()),
      code_splitting: Some(CodeSplittingMode::Bool(false)),
      experimental: Some(ExperimentalOptions {
        dev_mode: Some(DevModeOptions { lazy: Some(false), ..Default::default() }),
        ..Default::default()
      }),
      ..Default::default()
    };
    configure(&mut options);
    let events = Arc::new(DevEvents::default());
    let on_hmr_updates = Arc::clone(&events);
    let on_output = Arc::clone(&events);
    let engine = super::DevEngine::new(
      BundlerConfig::new(
        options,
        vec![rolldown::plugin::Plugin::new_shared(WatchDepPlugin {
          dep: dir.join("dep.txt").to_string_lossy().into_owned(),
          control,
        })],
      ),
      crate::DevOptions {
        rebuild_strategy: Some(crate::RebuildStrategy::Never),
        on_hmr_updates: Some(Arc::new(move |result| {
          let result = result
            .map(|(update, changed_files)| (vec![update], changed_files))
            .map_err(|err| format!("{err:?}"));
          on_hmr_updates.0.lock().unwrap().push(DevEvent::Hmr(result));
          Box::pin(std::future::ready(())) as crate::HmrUpdatesHandled
        })),
        on_output: Some(Arc::new(move |result| {
          let code = result
            .map(|output| {
              output
                .assets
                .into_iter()
                .filter_map(|asset| match asset {
                  Output::Chunk(chunk) => Some(chunk.code.clone()),
                  Output::Asset(_) => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
            })
            .map_err(|err| format!("{err:?}"));
          on_output.0.lock().unwrap().push(DevEvent::Output(code));
        })),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();
    engine.run().await.unwrap();
    let initial = events.take();
    assert!(matches!(initial.as_slice(), [DevEvent::Output(Ok(_))]), "{initial:?}");
    (dir, engine, events)
  }

  /// A full build that fails in `buildEnd` empties the scan cache, but the `addWatchFile` entries
  /// that the failed build registered stay. A change of such a file must reload the clients and
  /// run a full build, which recovers once the cause is fixed.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn watch_file_change_after_build_end_failed_full_build_reloads_clients() {
    use rolldown_common::{HmrUpdate, WatcherChangeKind};

    let control = Arc::new(WatchDepControl::default());
    let (dir, engine, events) =
      watch_dep_fixture("no-snapshot-build-end", Arc::clone(&control), |_| {}).await;

    // 1. A tsconfig change upgrades the task to a full build, which fails in `buildEnd`.
    control.fail_build_end.store(true, std::sync::atomic::Ordering::SeqCst);
    std::fs::write(dir.join("tsconfig.json"), "{ \"compilerOptions\": {} }\n").unwrap();
    engine
      .ensure_task_with_changed_files(changed(&dir, "tsconfig.json", WatcherChangeKind::Update))
      .await;
    let step = events.take();
    assert_eq!(step.len(), 2, "{step:?}");
    assert_full_reload(&step[0], "tsconfig change", &[dir.join("tsconfig.json")]);
    assert_output_err(&step[1], "buildEnd failed");
    assert!(
      !engine.bundler().lock().await.has_snapshot(),
      "the failed full build empties the cache"
    );

    // 2. The cause is fixed, then the watched file changes: reload, then a full build.
    control.fail_build_end.store(false, std::sync::atomic::Ordering::SeqCst);
    std::fs::write(dir.join("dep.txt"), "2\n").unwrap();
    engine
      .ensure_task_with_changed_files(changed(&dir, "dep.txt", WatcherChangeKind::Update))
      .await;
    let step = events.take();
    assert_eq!(step.len(), 2, "{step:?}");
    assert_full_reload(&step[0], "the last full build failed", &[dir.join("dep.txt")]);
    assert_output_ok(&step[1], "b1");
    assert!(!engine.get_bundle_state().await.unwrap().last_build_errored);
    assert!(engine.bundler().lock().await.has_snapshot());

    // 3. HMR works again.
    std::fs::write(dir.join("b.ts"), "export const b: string = 'b2';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "b.ts", WatcherChangeKind::Update)).await;
    let step = events.take();
    assert!(
      matches!(
        step.as_slice(),
        [DevEvent::Hmr(Ok((updates, _)))] if matches!(updates.as_slice(), [HmrUpdate::Changed { .. }])
      ),
      "{step:?}"
    );

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// The same as `watch_file_change_after_build_end_failed_full_build_reloads_clients`, but the
  /// full build fails because `on_log` throws on a post-scan warning (`CIRCULAR_DEPENDENCY`).
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn watch_file_change_after_on_log_failed_full_build_reloads_clients() {
    use rolldown_common::{Log, LogLevel, OnLog, WatcherChangeKind};

    let (dir, engine, events) =
      watch_dep_fixture("no-snapshot-on-log", Arc::new(WatchDepControl::default()), |options| {
        options.checks =
          Some(rolldown::ChecksOptions { circular_dependency: Some(true), ..Default::default() });
        options.on_log = Some(OnLog::new(Arc::new(move |_level: LogLevel, log: Log| {
          Box::pin(async move {
            if log.code.as_deref() == Some("CIRCULAR_DEPENDENCY") {
              anyhow::bail!("promoted circular dependency");
            }
            Ok(())
          })
        })));
      })
      .await;

    // 1. `b.ts` adds a cycle, and the tsconfig change in the same batch upgrades the task to a
    //    full build. `on_log` throws on the cycle warning.
    std::fs::write(dir.join("b.ts"), "import './main.ts';\nexport const b: string = 'b2';\n")
      .unwrap();
    std::fs::write(dir.join("tsconfig.json"), "{ \"compilerOptions\": {} }\n").unwrap();
    engine
      .ensure_task_with_changed_files(rolldown_utils::indexmap::FxIndexMap::from_iter([
        (dir.join("b.ts"), WatcherChangeKind::Update),
        (dir.join("tsconfig.json"), WatcherChangeKind::Update),
      ]))
      .await;
    let step = events.take();
    assert_eq!(step.len(), 2, "{step:?}");
    assert_full_reload(&step[0], "tsconfig change", &[dir.join("b.ts"), dir.join("tsconfig.json")]);
    assert_output_err(&step[1], "promoted circular dependency");
    assert!(
      !engine.bundler().lock().await.has_snapshot(),
      "the failed full build empties the cache"
    );

    // 2. The watched file changes while the cycle is still there. The full build fails again.
    std::fs::write(dir.join("dep.txt"), "2\n").unwrap();
    engine
      .ensure_task_with_changed_files(changed(&dir, "dep.txt", WatcherChangeKind::Update))
      .await;
    let step = events.take();
    assert_eq!(step.len(), 2, "{step:?}");
    assert_full_reload(&step[0], "the last full build failed", &[dir.join("dep.txt")]);
    assert_output_err(&step[1], "promoted circular dependency");
    assert!(!engine.bundler().lock().await.has_snapshot());

    // 3. The cycle is removed. The build recovers.
    std::fs::write(dir.join("b.ts"), "export const b: string = 'b3';\n").unwrap();
    engine.ensure_task_with_changed_files(changed(&dir, "b.ts", WatcherChangeKind::Update)).await;
    let step = events.take();
    assert_eq!(step.len(), 2, "{step:?}");
    assert_full_reload(&step[0], "the last full build failed", &[dir.join("b.ts")]);
    assert_output_ok(&step[1], "b3");
    assert!(!engine.get_bundle_state().await.unwrap().last_build_errored);

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// The server pushes ids only. A client that cannot run its update asks for a patch and
  /// describes what it holds; the patch carries the update's modules it holds no current
  /// factory of, and the static deps below them, and tells a client that is behind what it
  /// missed.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn render_patch_carries_what_the_client_cannot_run() {
    use rolldown_common::{
      ClientHave, HmrNumSet, HmrPatch, HmrPullResponse, HmrUpdate, WatcherChangeKind,
    };
    use rolldown_utils::indexmap::FxIndexMap;

    let (dir, engine) = lazy_fixture_with_files(
      "render-patch",
      &[
        ("main.js", "import './a.js';\nimport './b.js';\n"),
        ("a.js", "export const a = 1;\nimport.meta.hot.accept();\n"),
        (
          "b.js",
          "import { u } from './utils.js';\nexport const value = u;\nimport.meta.hot.accept();\n",
        ),
        ("utils.js", "export const u = 1;\n"),
      ],
    );
    engine.set_hmr_epoch_for_testing(7).await;
    engine.run().await.unwrap();

    std::fs::write(dir.join("utils.js"), "export const u = 2;\n").unwrap();
    let update = engine
      .bundler
      .lock()
      .await
      .compute_hmr_update_for_file_changes(
        &FxIndexMap::from_iter([(
          dir.join("utils.js").to_string_lossy().into_owned(),
          WatcherChangeKind::Update,
        )]),
        false,
        false,
      )
      .await
      .unwrap();
    let HmrUpdate::Changed { changed_ids, stale_ids, generation } = update else {
      panic!("expected a changed update, got {update:?}");
    };
    assert_eq!(
      (changed_ids.as_slice(), stale_ids.as_slice(), generation),
      (&["utils.js".to_owned()][..], &["utils.js".to_owned()][..], 1)
    );

    let nums = |ids: &[&str]| {
      let bundler = engine.bundler.try_lock().unwrap();
      let session = bundler.hmr_session().lock();
      HmrNumSet::from_nums(ids.iter().map(|id| session.num_of(id).unwrap()))
    };
    let request = |generation: u32, factories: &[&str]| ClientHave {
      epoch: 7,
      generation,
      update: nums(&["b.js", "utils.js"]),
      executed: nums(&["main.js", "a.js"]),
      factories: nums(factories),
      ..ClientHave::default()
    };
    let patch = async |query: String| match engine.render_patch(&query).await.unwrap() {
      HmrPullResponse::Payload(HmrPatch { code, .. }) => code,
      HmrPullResponse::Reload { reason } => panic!("unexpected reload: {reason}"),
    };
    let prelude = "const __rolldown_payload__ = __rolldown_runtime__.beginPayload(1);";

    let code = patch(request(1, &[]).to_query()).await;
    assert!(code.starts_with(prelude), "{code}");
    assert!(code.contains(r#"registerGraph({ids:["b.js","utils.js"],localCount:2"#), "{code}");
    assert!(!code.contains("catchUp"), "{code}");
    // Payload rows carry no epoch, no generation and no stamps.
    assert!(!code.contains("epoch:") && !code.contains("gen:"), "{code}");

    // `b.js` did not change, so the factory the client holds is current.
    let code = patch(request(1, &["b.js"]).to_query()).await;
    assert!(code.contains(r#"ids:["utils.js"],localCount:1"#), "{code}");

    // The client missed generation 1, so the patch tells it what changed. `b.js` is still
    // current: it was stamped at no generation after 0.
    let code = patch(request(0, &["b.js"]).to_query()).await;
    assert!(
      code.starts_with(&format!(
        "{prelude}\n{}",
        r#"__rolldown_payload__.catchUp([{gen:1,changedIds:["utils.js"],staleIds:["utils.js"]}]);"#
      )),
      "{code}"
    );
    assert!(code.contains(r#"ids:["utils.js"],localCount:1"#), "{code}");

    // A request that names no module gets only the prelude.
    assert_eq!(patch("s=7&g=1".to_owned()).await, prelude);

    let other_engine = ClientHave { epoch: 8, ..request(1, &[]) };
    assert!(matches!(
      engine.render_patch(&other_engine.to_query()).await.unwrap(),
      HmrPullResponse::Reload { .. }
    ));
    assert!(matches!(engine.render_patch("g=1").await.unwrap(), HmrPullResponse::Reload { .. }));
    // Number 1000 was never given out: as a gap list (the varint e8 07), and as a bitset whose
    // byte 125 is 01.
    for unknown in ["d6Ac".to_owned(), format!("b{}B", "A".repeat(167))] {
      assert!(matches!(
        engine.render_patch(&format!("s=7&g=1&u={unknown}")).await.unwrap(),
        HmrPullResponse::Reload { .. }
      ));
    }

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// A change that arrives while a full build runs is queued as an `Hmr` task, which runs no
  /// build of its own. If the full build fails and empties the scan cache, that task must still
  /// become a full build, so the clients reload onto new output.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn change_queued_during_failing_full_build_runs_a_full_build() {
    use rolldown_common::WatcherChangeKind;

    let control = Arc::new(WatchDepControl::default());
    let (dir, engine, events) =
      watch_dep_fixture("no-snapshot-queued", Arc::clone(&control), |_| {}).await;

    // A tsconfig change upgrades the task to a full build. While its `buildEnd` waits, the cause
    // is fixed and the watched file changes, so the coordinator (state `InProgress`) queues the
    // change as `Hmr`. Then `buildEnd` fails.
    let (entered_tx, entered_rx) = futures::channel::oneshot::channel();
    let (release_tx, release_rx) = futures::channel::oneshot::channel();
    *control.build_end_gate.lock().unwrap() = Some((entered_tx, release_rx));
    control.fail_build_end.store(true, std::sync::atomic::Ordering::SeqCst);
    std::fs::write(dir.join("tsconfig.json"), "{ \"compilerOptions\": {} }\n").unwrap();
    futures::join!(
      engine.ensure_task_with_changed_files(changed(
        &dir,
        "tsconfig.json",
        WatcherChangeKind::Update
      )),
      async {
        entered_rx.await.unwrap();
        control.fail_build_end.store(false, std::sync::atomic::Ordering::SeqCst);
        std::fs::write(dir.join("dep.txt"), "2\n").unwrap();
        engine
          .coordinator_sender
          .unbounded_send(crate::types::coordinator_msg::CoordinatorMsg::WatchEvent(vec![
            rolldown_fs_watcher::FsEvent::new(dir.join("dep.txt"), WatcherChangeKind::Update),
          ]))
          .unwrap();
        release_tx.send(()).unwrap();
      },
    );
    // Wait for the queued task, which the coordinator starts when the full build ends.
    engine.ensure_task_with_changed_files(rolldown_utils::indexmap::FxIndexMap::default()).await;

    let all = events.take();
    assert_eq!(all.len(), 4, "{all:?}");
    assert_full_reload(&all[0], "tsconfig change", &[dir.join("tsconfig.json")]);
    assert_output_err(&all[1], "buildEnd failed");
    assert_full_reload(&all[2], "the last full build failed", &[dir.join("dep.txt")]);
    assert_output_ok(&all[3], "b1");
    let state = engine.get_bundle_state().await.unwrap();
    assert!(!state.last_build_errored);
    assert!(!state.has_stale_output);
    assert!(engine.bundler().lock().await.has_snapshot());

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// A change that arrives while a full build runs can be the fix for that build. If the build
  /// fails, the change starts the next full build.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn change_during_a_failing_full_build_starts_the_next_full_build() {
    use rolldown_common::WatcherChangeKind;

    let control = Arc::new(WatchDepControl::default());
    let (dir, engine, events) =
      watch_dep_fixture("change-during-failing-full-build", Arc::clone(&control), |_| {}).await;
    events.take();

    let (entered_tx, entered_rx) = futures::channel::oneshot::channel();
    let (release_tx, release_rx) = futures::channel::oneshot::channel();
    *control.build_end_gate.lock().unwrap() = Some((entered_tx, release_rx));
    control.fail_build_end.store(true, std::sync::atomic::Ordering::SeqCst);
    engine.trigger_full_build().unwrap();
    entered_rx.await.unwrap();
    // The fix arrives while the build still runs (`FullBuildInProgress`).
    control.fail_build_end.store(false, std::sync::atomic::Ordering::SeqCst);
    std::fs::write(dir.join("dep.txt"), "2\n").unwrap();
    engine
      .coordinator_sender
      .unbounded_send(crate::types::coordinator_msg::CoordinatorMsg::WatchEvent(vec![
        rolldown_fs_watcher::FsEvent::new(dir.join("dep.txt"), WatcherChangeKind::Update),
      ]))
      .unwrap();
    release_tx.send(()).unwrap();
    engine.wait_for_ongoing_bundle().await.unwrap();
    engine.wait_for_ongoing_bundle().await.unwrap();
    engine.wait_for_ongoing_bundle().await.unwrap();

    let all = events.take();
    let state = engine.get_bundle_state().await.unwrap();
    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_output_err(&all[0], "buildEnd failed");
    assert_output_ok(all.last().unwrap(), "b1");
    assert!(!state.last_build_errored, "{all:?}");
  }

  /// Starts a full build and queues a lost-update recovery while it runs, then waits for every
  /// task that starts with no further event. Returns the events of those tasks.
  #[cfg(feature = "testing")]
  async fn recover_during_full_build(
    engine: &super::DevEngine,
    events: &DevEvents,
  ) -> Vec<DevEvent> {
    // The coordinator reads its messages in order, so the recovery arrives while the full build
    // runs (`FullBuildInProgress`).
    engine.trigger_full_build().unwrap();
    engine
      .coordinator_sender
      .unbounded_send(crate::types::coordinator_msg::CoordinatorMsg::RecoverLostHmrUpdate)
      .unwrap();
    // A task sends `BundleCompleted` before its future resolves, so each wait reads the state
    // after the last task completed. The waits start no task.
    engine.wait_for_ongoing_bundle().await.unwrap();
    engine.wait_for_ongoing_bundle().await.unwrap();
    engine.wait_for_ongoing_bundle().await.unwrap();
    events.take()
  }

  /// A recovery queued while a full build runs starts when that build completes.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn recovery_queued_during_a_full_build_runs_after_it() {
    let control = Arc::new(WatchDepControl::default());
    let (dir, engine, events) =
      watch_dep_fixture("recovery-during-full-build", Arc::clone(&control), |_| {}).await;

    let all = recover_during_full_build(&engine, &events).await;
    assert_eq!(all.len(), 2, "the full build and the recovery: {all:?}");
    assert_output_ok(&all[0], "b1");
    assert_output_ok(&all[1], "b1");
    let state = engine.get_bundle_state().await.unwrap();
    assert!(!state.last_build_errored);
    assert!(!state.has_stale_output);

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// The same as `recovery_queued_during_a_full_build_runs_after_it`, but every build fails and
  /// an update is lost. The recovery still runs once, as a full build that reloads the clients,
  /// and then no build starts again.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn recovery_queued_during_a_failing_full_build_runs_once() {
    let control = Arc::new(WatchDepControl::default());
    let (dir, engine, events) =
      watch_dep_fixture("recovery-during-failing-full-build", Arc::clone(&control), |_| {}).await;
    control.fail_build_end.store(true, std::sync::atomic::Ordering::SeqCst);
    engine.bundler().lock().await.lose_hmr_update_for_testing();

    let all = recover_during_full_build(&engine, &events).await;
    assert_eq!(all.len(), 4, "the full build and the recovery: {all:?}");
    let any_file = [std::path::PathBuf::from("*")];
    assert_full_reload(&all[0], "an earlier hot update failed", &any_file);
    assert_output_err(&all[1], "buildEnd failed");
    assert_full_reload(&all[2], "an earlier hot update failed", &any_file);
    assert_output_err(&all[3], "buildEnd failed");
    let state = engine.get_bundle_state().await.unwrap();
    assert!(state.last_build_errored);
    assert!(state.has_stale_output);

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// A module the client holds a current factory of but never ran is not carried, but the walk
  /// goes on to its static deps: running the factory runs them too.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn render_patch_walks_through_a_held_factory_that_never_ran() {
    use rolldown_common::{ClientHave, HmrNumSet, HmrPatch, HmrPullResponse};

    let (dir, engine) = lazy_fixture_with_files(
      "render-patch-held",
      &[
        ("main.js", "import './b.js';\n"),
        ("b.js", "import './mid.js';\nimport.meta.hot.accept();\n"),
        ("mid.js", "import './leaf.js';\n"),
        ("leaf.js", "export const leaf = 1;\n"),
      ],
    );
    engine.set_hmr_epoch_for_testing(7).await;
    engine.run().await.unwrap();

    let nums = |ids: &[&str]| {
      let bundler = engine.bundler.try_lock().unwrap();
      let session = bundler.hmr_session().lock();
      HmrNumSet::from_nums(ids.iter().map(|id| session.num_of(id).unwrap()))
    };
    let have = ClientHave {
      epoch: 7,
      generation: 0,
      update: nums(&["b.js"]),
      executed: nums(&["main.js"]),
      factories: nums(&["mid.js"]),
      ..ClientHave::default()
    };
    let HmrPullResponse::Payload(HmrPatch { code, .. }) =
      engine.render_patch(&have.to_query()).await.unwrap()
    else {
      panic!("expected a patch");
    };
    assert!(code.contains(r#"__rolldown_payload__.registerFactory("b.js""#), "{code}");
    assert!(code.contains(r#"__rolldown_payload__.registerFactory("leaf.js""#), "{code}");
    assert!(!code.contains(r#"registerFactory("mid.js""#), "{code}");

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// Whether a visit marked the proxy of `lazy.js` as fetched.
  #[cfg(feature = "testing")]
  async fn is_fetched(engine: &super::DevEngine, dir: &std::path::Path) -> bool {
    let bundler = engine.bundler.lock().await;
    bundler
      .lazy_compilation_context
      .as_ref()
      .unwrap()
      .fetched_entries
      .contains(lazy_proxy_id(dir).as_str())
  }

  /// A lazy pull answers like any pull: a client that must reload gets a reload and changes
  /// nothing, and a client that is behind gets a catch-up first.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_lazy_pull_reloads_or_catches_up_the_client() {
    use rolldown_common::{ClientHave, HmrNumSet, HmrPullResponse, HmrUpdate, WatcherChangeKind};
    use rolldown_utils::indexmap::FxIndexMap;

    let (dir, engine) = lazy_fixture_with_files(
      "lazy-reload",
      &[
        ("main.js", "import './utils.js';\nimport('./lazy.js');\n"),
        ("lazy.js", "import { u } from './utils.js';\nexport const value = u;\n"),
        ("utils.js", "export const u = 1;\n"),
      ],
    );
    engine.set_hmr_epoch_for_testing(7).await;
    engine.run().await.unwrap();
    let have = |generation: u32| {
      let bundler = engine.bundler.try_lock().unwrap();
      let session = bundler.hmr_session().lock();
      let nums =
        |ids: &[&str]| HmrNumSet::from_nums(ids.iter().map(|id| session.num_of(id).unwrap()));
      ClientHave {
        epoch: 7,
        generation,
        lazy: nums(&["lazy.js"]),
        executed: nums(&["main.js", "utils.js"]),
        ..ClientHave::default()
      }
    };

    let other_engine = ClientHave { epoch: 8, ..have(0) };
    let response = engine.render_patch(&other_engine.to_query()).await;
    assert!(matches!(response.unwrap(), HmrPullResponse::Reload { .. }));
    assert!(!is_fetched(&engine, &dir).await);

    // Generation 1 reloads every client, so generation 0 is too old.
    engine.bundler.lock().await.begin_hmr_full_reload();
    let response = engine.render_patch(&have(0).to_query()).await;
    assert!(matches!(response.unwrap(), HmrPullResponse::Reload { .. }));
    assert!(!is_fetched(&engine, &dir).await);
    // A query with no `g` is read as of the last output, which is still the one of generation 0.
    let no_generation = have(0).to_query().replace("&g=0", "");
    let response = engine.render_patch(&no_generation).await;
    assert!(
      matches!(response.unwrap(), HmrPullResponse::Reload { reason } if reason == "generation 0 is too old to catch up")
    );
    assert!(!is_fetched(&engine, &dir).await);

    std::fs::write(dir.join("utils.js"), "export const u = 2;\n").unwrap();
    let update = engine
      .bundler
      .lock()
      .await
      .compute_hmr_update_for_file_changes(
        &FxIndexMap::from_iter([(
          dir.join("utils.js").to_string_lossy().into_owned(),
          WatcherChangeKind::Update,
        )]),
        false,
        false,
      )
      .await
      .unwrap();
    assert!(matches!(update, HmrUpdate::Changed { generation: 2, .. }), "{update:?}");

    // The client knows generation 1 and missed generation 2.
    let code = expect_payload(engine.render_patch(&have(1).to_query()).await.unwrap()).code;
    assert!(
      code.starts_with(
        r#"const __rolldown_payload__ = __rolldown_runtime__.beginPayload(2);
__rolldown_payload__.catchUp([{gen:2,changedIds:["utils.js"],staleIds:["utils.js"]}]);"#
      ),
      "{code}"
    );
    assert!(code.contains(r#"__rolldown_payload__.registerFactory("lazy.js""#), "{code}");
    assert!(is_fetched(&engine, &dir).await);

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
  }

  /// The server reads only the numbers it gave out, and looks them up in the graph. A number
  /// whose module is no longer in the graph gets the not-found error and marks nothing as
  /// fetched (#9969).
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_lazy_pull_of_a_module_not_in_the_graph_fails() {
    let (dir, engine) = lazy_fixture_with_files(
      "lazy-not-found",
      &[
        ("main.js", "import './gone.js';\nimport('./lazy.js');\n"),
        ("gone.js", ""),
        ("lazy.js", ""),
      ],
    );
    engine.run().await.unwrap();
    let query = lazy_query(&engine, "gone.js").await;
    // A full build starts the graph again, and the numbers stay.
    std::fs::write(dir.join("main.js"), "import('./lazy.js');\n").unwrap();
    engine.trigger_full_build().unwrap();
    engine.ensure_latest_bundle_output().await.unwrap();

    let response = engine.render_patch(&query).await;
    let fetched =
      engine.bundler.lock().await.lazy_compilation_context.as_ref().unwrap().fetched_entries.len();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let errors = format!("{:?}", response.expect_err("gone.js is not in the graph"));
    assert!(errors.contains("Lazy entry module not found in cache. module_id=gone.js"), "{errors}");
    assert_eq!(fetched, 0);
  }

  /// A lazy target that a static import already put in the graph is served from the graph. The
  /// proxy stays a stub.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_lazy_pull_of_a_module_in_the_graph_does_not_scan() {
    let (dir, engine, reported) = lazy_fixture_reported(
      "lazy-static-target",
      &[
        ("main.js", "import './lazy.js';\nimport('./lazy.js');\n"),
        ("lazy.js", "export const value = 'static-target';\n"),
      ],
      |_| {},
    );
    engine.run().await.unwrap();
    let resolves_before = reported.resolve_calls();

    let payload = visit(&engine, "lazy.js").await;
    let fetched = is_fetched(&engine, &dir).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let payload = payload.unwrap();
    assert!(payload.code.contains("static-target"), "{}", payload.code);
    assert_eq!(reported.resolve_calls(), resolves_before, "the visit scans");
    assert!(!fetched);
  }

  #[cfg(feature = "testing")]
  async fn render_cache_hits(engine: &super::DevEngine) -> rolldown::RenderCacheHits {
    engine.bundler.lock().await.hmr_render_cache_hits_for_testing()
  }

  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn close_releases_the_lazy_graph_and_plugins_after_a_hook_error() {
    use rolldown::plugin::{HookCloseBundleArgs, HookNoopReturn, HookUsage, Plugin, PluginContext};

    #[derive(Debug)]
    struct CloseBundle;

    impl Plugin for CloseBundle {
      fn name(&self) -> std::borrow::Cow<'static, str> {
        "close-bundle".into()
      }

      fn register_hook_usage(&self) -> HookUsage {
        HookUsage::CloseBundle
      }

      async fn close_bundle(
        &self,
        _ctx: &PluginContext,
        _args: Option<&HookCloseBundleArgs<'_>>,
      ) -> HookNoopReturn {
        anyhow::bail!("closeBundle failed for the test");
      }
    }

    let plugin = Plugin::new_shared(CloseBundle);
    let plugin_ref = std::sync::Arc::downgrade(&plugin);
    let (dir, engine, _) =
      lazy_fixture_with_plugins("close-lazy-graph-hook-error", LAZY_FILES, |_| {}, vec![plugin]);
    engine.run().await.unwrap();
    visit(&engine, "lazy.js").await.unwrap();
    visit(&engine, "lazy.js").await.unwrap();
    assert!(render_cache_hits(&engine).await.payloads > 0);
    assert!(engine.bundler.lock().await.has_snapshot());

    let close_result = engine.close().await;
    let has_snapshot = engine.bundler.lock().await.has_snapshot();
    let hits = render_cache_hits(&engine).await;
    std::fs::remove_dir_all(dir).unwrap();

    let error = close_result.unwrap_err().to_string();
    assert!(error.contains("closeBundle failed for the test"), "{error}");
    assert!(!has_snapshot, "closing retained the scan snapshot");
    assert_eq!(hits, rolldown::RenderCacheHits::default());
    assert!(plugin_ref.upgrade().is_none(), "closing retained the plugins");
  }

  #[cfg(feature = "testing")]
  async fn update_of(
    engine: &super::DevEngine,
    dir: &std::path::Path,
    file: &str,
  ) -> BuildResult<HmrUpdate> {
    engine
      .bundler
      .lock()
      .await
      .compute_hmr_update_for_file_changes(
        &rolldown_utils::indexmap::FxIndexMap::from_iter([(
          dir.join(file).to_string_lossy().into_owned(),
          rolldown_common::WatcherChangeKind::Update,
        )]),
        false,
        false,
      )
      .await
  }

  /// Tabs in the same state get the same payload, and tabs in other states share the factories.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn lazy_visits_of_other_tabs_use_the_render_cache() {
    use rolldown_common::{ClientHave, HmrNumSet};

    let (dir, engine) = lazy_fixture("lazy-render-cache");
    engine.run().await.unwrap();

    let first = visit(&engine, "lazy.js").await.unwrap();
    let after_first = render_cache_hits(&engine).await;
    let same_state = visit(&engine, "lazy.js").await.unwrap();
    let after_same_state = render_cache_hits(&engine).await;
    // This tab holds the factory of `dep.js`, so its payload carries only `lazy.js`.
    let query = {
      let bundler = engine.bundler.lock().await;
      let session = bundler.hmr_session().lock();
      ClientHave {
        epoch: session.epoch(),
        generation: session.generation(),
        lazy: HmrNumSet::from_nums([session.num_of("lazy.js").unwrap()]),
        factories: HmrNumSet::from_nums([session.num_of("dep.js").unwrap()]),
        ..ClientHave::default()
      }
      .to_query()
    };
    let other_state = expect_payload(engine.render_patch(&query).await.unwrap());
    let after_other_state = render_cache_hits(&engine).await;

    engine.close().await.unwrap();
    let has_snapshot = engine.bundler.lock().await.has_snapshot();
    let after_close = render_cache_hits(&engine).await;
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(after_first, rolldown::RenderCacheHits::default());
    assert_eq!((same_state.code, same_state.sourcemap), (first.code, first.sourcemap));
    assert_eq!(after_same_state.payloads, 1);
    assert!(!other_state.code.contains("registerFactory(\"dep.js\""), "{}", other_state.code);
    assert_eq!(after_other_state.payloads, 1);
    assert!(after_other_state.factories > after_same_state.factories);
    assert!(!has_snapshot, "closing retained the scan snapshot");
    assert_eq!(after_close, rolldown::RenderCacheHits::default());
  }

  /// The runtime matches a payload to its request by the nonce. Two tabs in the same state share
  /// the cached payload, and each still gets its own nonce in the prelude.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_cached_payload_names_the_nonce_of_each_request() {
    use rolldown_common::{ClientHave, HmrNumSet};

    let (dir, engine) = lazy_fixture("lazy-render-cache-nonce");
    engine.run().await.unwrap();
    // The first visit compiles the route and fills the cache.
    visit(&engine, "lazy.js").await.unwrap();

    let (generation, query) = {
      let bundler = engine.bundler.lock().await;
      let session = bundler.hmr_session().lock();
      let have = ClientHave {
        epoch: session.epoch(),
        generation: session.generation(),
        lazy: HmrNumSet::from_nums([session.num_of("lazy.js").unwrap()]),
        ..ClientHave::default()
      };
      (session.generation(), move |nonce| ClientHave { nonce, ..have.clone() }.to_query())
    };
    let first = expect_payload(engine.render_patch(&query(Some(3))).await.unwrap());
    let second = expect_payload(engine.render_patch(&query(Some(4))).await.unwrap());
    let no_nonce = expect_payload(engine.render_patch(&query(None)).await.unwrap());
    let hits = render_cache_hits(&engine).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let prelude = |args: &str| {
      format!("const __rolldown_payload__ = __rolldown_runtime__.beginPayload({args});\n")
    };
    let body = |code: &str, args: &str| code.strip_prefix(&prelude(args)).map(str::to_owned);
    assert_eq!(hits.payloads, 3);
    let first_body = body(&first.code, &format!("{generation}, 3")).expect(&first.code);
    assert_eq!(body(&second.code, &format!("{generation}, 4")).as_ref(), Some(&first_body));
    assert_eq!(body(&no_nonce.code, &generation.to_string()).as_ref(), Some(&first_body));
    assert_eq!(second.sourcemap, first.sourcemap);
  }

  /// The check for unchanged output renders the changed modules after the merge. The cache keeps
  /// those renders, so the first pull after the push does not render them again.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn the_first_pull_after_an_update_uses_the_render_of_the_unchanged_output_check() {
    use rolldown_common::{ClientHave, HmrNumSet};

    let (dir, engine) = lazy_fixture_with_files(
      "render-cache-recheck",
      &[
        ("main.js", "import './a.js';\n"),
        ("a.js", "export const a = 1;\nimport.meta.hot.accept();\n"),
      ],
    );
    engine.run().await.unwrap();

    std::fs::write(dir.join("a.js"), "export const a = 2;\nimport.meta.hot.accept();\n").unwrap();
    let update = update_of(&engine, &dir, "a.js").await.unwrap();
    let before_pull = render_cache_hits(&engine).await;
    let query = {
      let bundler = engine.bundler.lock().await;
      let session = bundler.hmr_session().lock();
      ClientHave {
        epoch: session.epoch(),
        generation: session.generation(),
        update: HmrNumSet::from_nums([session.num_of("a.js").unwrap()]),
        executed: HmrNumSet::from_nums([session.num_of("main.js").unwrap()]),
        ..ClientHave::default()
      }
      .to_query()
    };
    let patch = expect_payload(engine.render_patch(&query).await.unwrap());
    let after_pull = render_cache_hits(&engine).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(matches!(update, HmrUpdate::Changed { .. }), "{update:?}");
    assert!(patch.code.contains("a = 2"), "{}", patch.code);
    assert!(patch.sourcemap.is_some());
    assert_eq!(after_pull.factories, before_pull.factories + 1);
  }

  /// A large change set (a branch switch) is checked without sourcemaps, and the cache keeps none
  /// of those renders: most of them would never be pulled.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn the_unchanged_output_check_of_a_large_change_set_keeps_no_render() {
    use std::fmt::Write as _;

    use rolldown_common::{ClientHave, HmrNumSet};

    const COUNT: usize = 33;
    let names = (0..COUNT).map(|i| format!("m{i}.js")).collect::<Vec<_>>();
    let main = names.iter().fold(String::new(), |mut main, name| {
      writeln!(main, "import './{name}';").unwrap();
      main
    });
    let source = |value: usize| format!("export const v = {value};\nimport.meta.hot.accept();\n");
    let mut files = vec![("main.js".to_owned(), main)];
    files.extend(names.iter().map(|name| (name.clone(), source(1))));
    let files = files.iter().map(|(name, code)| (name.as_str(), code.as_str())).collect::<Vec<_>>();
    let (dir, engine) = lazy_fixture_with_files("render-cache-large-recheck", &files);
    engine.run().await.unwrap();

    for name in &names {
      std::fs::write(dir.join(name), source(2)).unwrap();
    }
    let changes = names
      .iter()
      .map(|name| {
        (dir.join(name).to_string_lossy().into_owned(), rolldown_common::WatcherChangeKind::Update)
      })
      .collect::<rolldown_utils::indexmap::FxIndexMap<_, _>>();
    let update = engine
      .bundler
      .lock()
      .await
      .compute_hmr_update_for_file_changes(&changes, false, false)
      .await
      .unwrap();
    let query = {
      let bundler = engine.bundler.lock().await;
      let session = bundler.hmr_session().lock();
      ClientHave {
        epoch: session.epoch(),
        generation: session.generation(),
        update: HmrNumSet::from_nums(names.iter().map(|name| session.num_of(name).unwrap())),
        executed: HmrNumSet::from_nums([session.num_of("main.js").unwrap()]),
        ..ClientHave::default()
      }
      .to_query()
    };
    let before_pull = render_cache_hits(&engine).await;
    let patch = expect_payload(engine.render_patch(&query).await.unwrap());
    let after_pull = render_cache_hits(&engine).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(matches!(update, HmrUpdate::Changed { .. }), "{update:?}");
    assert_eq!(patch.code.matches("v = 2").count(), COUNT, "{}", patch.code);
    assert_eq!(after_pull.factories, before_pull.factories);
  }

  /// An edit that only moves code down renders the same code, so the HMR stage stamps nothing.
  /// The sourcemap changes all the same, so the cache must not keep the old factory.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn an_edit_that_renders_the_same_code_gets_a_fresh_sourcemap() {
    use rolldown_common::{ClientHave, HmrNumSet};

    let (dir, engine) = lazy_fixture_with_files(
      "render-cache-moved-code",
      &[
        ("main.js", "import './a.js';\n"),
        ("a.js", "export const a = 1;\nimport.meta.hot.accept();\n"),
      ],
    );
    engine.set_hmr_epoch_for_testing(7).await;
    engine.run().await.unwrap();
    let query = {
      let bundler = engine.bundler.lock().await;
      let session = bundler.hmr_session().lock();
      ClientHave {
        epoch: 7,
        update: HmrNumSet::from_nums([session.num_of("a.js").unwrap()]),
        executed: HmrNumSet::from_nums([session.num_of("main.js").unwrap()]),
        ..ClientHave::default()
      }
      .to_query()
    };

    let before = expect_payload(engine.render_patch(&query).await.unwrap());
    std::fs::write(dir.join("a.js"), "\n\nexport const a = 1;\nimport.meta.hot.accept();\n")
      .unwrap();
    let update = update_of(&engine, &dir, "a.js").await.unwrap();
    let after = expect_payload(engine.render_patch(&query).await.unwrap());

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(matches!(update, HmrUpdate::Noop), "{update:?}");
    assert_eq!(after.code, before.code);
    assert!(before.sourcemap.is_some());
    assert_ne!(after.sourcemap, before.sourcemap);
  }

  /// A failed HMR scan queues its file in `pending_rescans`, and the next partial scan reads it
  /// again. Until then a pull renders the old graph into the render cache. A build reads the
  /// queued file again and stamps nothing, so a lazy visit after it would get the cached factory,
  /// unless the build drops the factories of every module it reads again.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_lazy_visit_does_not_serve_a_cached_factory_of_a_rescanned_file() {
    use rolldown_common::ScanMode;

    let (dir, engine) = lazy_fixture_with_files(
      "lazy-rescan-cache",
      &[
        ("main.js", "import('./lazy.js');\n"),
        ("lazy.js", "import { dep } from './dep.js';\nexport const value = dep;\n"),
        ("dep.js", "export const dep = 'before';\n"),
      ],
    );
    engine.run().await.unwrap();
    let first = visit(&engine, "lazy.js").await.unwrap();

    std::fs::write(dir.join("dep.js"), "export const dep = ;\n").unwrap();
    let broken = update_of(&engine, &dir, "dep.js").await;
    // A visit renders `dep.js` from the graph, which still holds the code from before.
    let while_broken = visit(&engine, "lazy.js").await.unwrap();

    // Fixed with no watch event: only the queued rescan reads it again.
    std::fs::write(dir.join("dep.js"), "export const dep = 'fixed';\n").unwrap();
    let main = dir.join("main.js").to_string_lossy().into_owned();
    let build =
      engine.bundler.lock().await.incremental_generate(ScanMode::Partial(vec![main.into()])).await;
    let after_build = visit(&engine, "lazy.js").await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(first.code.contains("before"), "{}", first.code);
    assert!(broken.is_err(), "the scan of the broken file fails: {broken:?}");
    assert!(while_broken.code.contains("before"), "{}", while_broken.code);
    build.unwrap();
    assert!(
      after_build.code.contains("fixed") && !after_build.code.contains("before"),
      "{}",
      after_build.code
    );
  }

  #[cfg(feature = "testing")]
  const MARKED_APP: &str = "export const load1 = () => import('./r1.js');\n\
    export const load2 = () => import('./r2.js');\nimport.meta.hot.accept();\n";
  #[cfg(feature = "testing")]
  const MARKED_B: &str = "import { c } from './c.js';\nexport const b = 'old-b' + c;\n";

  /// `app.js` lazily imports `r1.js` and `r2.js`. Both import `b.js`, and `b.js` imports
  /// `c.js`. A visit of `r1.js` caches the factory of `b.js`. Then an update drops the import of
  /// `r1.js` and breaks `c.js`. It fails, and no entry reaches `c.js`, so `c.js` and the modules
  /// above it (`b.js`, `r1.js` and its proxy) are marked. That scan did not read `b.js`, so its
  /// factory stays cached. A second update fixes `c.js`. Returns the first visit of `r1.js`.
  #[cfg(feature = "testing")]
  async fn marked_module_with_a_cached_factory(
    name: &str,
  ) -> (std::path::PathBuf, super::DevEngine, HmrPatch) {
    let (dir, engine, reported) = lazy_fixture_with_plugins(
      name,
      &[
        ("main.js", "import './app.js';\n"),
        ("app.js", MARKED_APP),
        ("r1.js", "import { b } from './b.js';\nexport const r1 = b;\n"),
        ("r2.js", "import { b } from './b.js';\nexport const r2 = b;\n"),
        ("b.js", MARKED_B),
        ("c.js", "export const c = 1;\n"),
      ],
      |_| {},
      Vec::new(),
    );
    engine.run().await.unwrap();
    let first = visit(&engine, "r1.js").await.unwrap();

    let (_, load2) = MARKED_APP.split_once('\n').unwrap();
    let marked = edit_and_update(
      &engine,
      &reported,
      &dir,
      &[("app.js", Some(load2)), ("c.js", Some("export const c = ;\n"))],
    )
    .await;
    let fixed =
      edit_and_update(&engine, &reported, &dir, &[("c.js", Some("export const c = 1;\n"))]).await;
    assert!(!marked.is_empty() && fixed.is_empty(), "{marked:#?} {fixed:#?}");
    assert!(first.code.contains("old-b"), "{}", first.code);
    (dir, engine, first)
  }

  /// A lazy visit of `r2.js` scans, and the scan fetches the marked `b.js` again. The fetch keeps
  /// the stamp of `b.js`, so the payload must not use the factory cached from its old copy.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_lazy_scan_drops_the_cached_factory_of_a_marked_module_it_fetches_again() {
    let (dir, engine, _) =
      marked_module_with_a_cached_factory("render-cache-marked-lazy-scan").await;
    // Saved, but its watch event has not run yet.
    std::fs::write(dir.join("b.js"), MARKED_B.replace("old-b", "new-b")).unwrap();
    let visited = visit(&engine, "r2.js").await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let visited = visited.unwrap();
    assert!(visited.code.contains("new-b") && !visited.code.contains("old-b"), "{}", visited.code);
  }

  /// An update adds the import of `r1.js` back, so its scan fetches the marked `b.js` again.
  /// Only lines moved in `b.js`, so its output is the same and the update does not stamp it. The
  /// sourcemap changed all the same, so a later visit must not use the cached factory.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn an_update_drops_the_cached_factory_of_a_marked_module_it_fetches_again() {
    let (dir, engine, first) =
      marked_module_with_a_cached_factory("render-cache-marked-update").await;
    // Saved, but its watch event has not run yet.
    std::fs::write(dir.join("b.js"), format!("\n\n{MARKED_B}")).unwrap();
    std::fs::write(dir.join("app.js"), MARKED_APP).unwrap();
    let update = update_of(&engine, &dir, "app.js").await;
    let visited = visit(&engine, "r1.js").await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let update = update.unwrap();
    let HmrUpdate::Changed { stale_ids, .. } = &update else { panic!("{update:?}") };
    assert!(!stale_ids.iter().any(|id| id == "b.js"), "{stale_ids:?}");
    let visited = visited.unwrap();
    assert!(first.sourcemap.is_some());
    assert_ne!(visited.sourcemap, first.sourcemap);
  }

  /// A partial build reads `app.js`, which imports `r1.js` again, so the build fetches the marked
  /// `b.js` again. A build stamps nothing, so a later visit must not use the cached factory.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_build_drops_the_cached_factory_of_a_marked_module_it_fetches_again() {
    use rolldown_common::ScanMode;

    let (dir, engine, _) = marked_module_with_a_cached_factory("render-cache-marked-build").await;
    // Changed with no watch event: only the build reads them again.
    std::fs::write(dir.join("b.js"), MARKED_B.replace("old-b", "new-b")).unwrap();
    std::fs::write(dir.join("app.js"), MARKED_APP).unwrap();
    let path = dir.join("app.js").to_string_lossy().into_owned();
    let build =
      engine.bundler.lock().await.incremental_generate(ScanMode::Partial(vec![path.into()])).await;
    let visited = visit(&engine, "r1.js").await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    build.unwrap();
    let visited = visited.unwrap();
    assert!(visited.code.contains("new-b") && !visited.code.contains("old-b"), "{}", visited.code);
  }

  /// Fails `buildEnd` while the flag is set.
  #[cfg(feature = "testing")]
  #[derive(Debug)]
  struct FailBuildEnd(Arc<std::sync::atomic::AtomicBool>);

  #[cfg(feature = "testing")]
  impl rolldown::plugin::Plugin for FailBuildEnd {
    fn name(&self) -> std::borrow::Cow<'static, str> {
      "fail-build-end".into()
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
      rolldown::plugin::HookUsage::BuildEnd
    }

    async fn build_end(
      &self,
      _ctx: &rolldown::plugin::PluginContext,
      _args: Option<&rolldown::plugin::HookBuildEndArgs<'_>>,
    ) -> rolldown::plugin::HookNoopReturn {
      if self.0.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(anyhow::anyhow!("buildEnd fails"));
      }
      Ok(())
    }
  }

  /// A build that fails in `buildEnd` keeps its scan in the graph and queues its files in
  /// `pending_build_rescans`. The next build reads them again and stamps nothing, so it must drop
  /// their cached factories too.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_build_drops_the_cached_factories_of_an_earlier_failed_build() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use rolldown_common::ScanMode;

    let fail = Arc::new(AtomicBool::new(false));
    let (dir, engine, _) = lazy_fixture_with_plugins(
      "render-cache-failed-build",
      &[
        ("main.js", "import('./lazy.js');\n"),
        ("lazy.js", "import { dep } from './dep.js';\nexport const value = dep;\n"),
        ("dep.js", "export const dep = 'v1';\n"),
      ],
      |_| {},
      vec![rolldown::plugin::Plugin::new_shared(FailBuildEnd(Arc::clone(&fail)))],
    );
    engine.run().await.unwrap();
    // The visit puts `dep.js` in the graph.
    visit(&engine, "lazy.js").await.unwrap();
    let build = async |file: &str| {
      let path = dir.join(file).to_string_lossy().into_owned();
      engine.bundler.lock().await.incremental_generate(ScanMode::Partial(vec![path.into()])).await
    };

    fail.store(true, Ordering::SeqCst);
    std::fs::write(dir.join("dep.js"), "export const dep = 'v2';\n").unwrap();
    let failed = build("dep.js").await;
    let after_failed = visit(&engine, "lazy.js").await.unwrap();

    fail.store(false, Ordering::SeqCst);
    // Changed with no watch event: only the queued rescan reads it again.
    std::fs::write(dir.join("dep.js"), "export const dep = 'v3';\n").unwrap();
    let next = build("main.js").await;
    let after_next = visit(&engine, "lazy.js").await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(failed.is_err(), "buildEnd fails");
    assert!(after_failed.code.contains("v2"), "{}", after_failed.code);
    next.unwrap();
    assert!(after_next.code.contains("v3"), "{}", after_next.code);
  }

  /// A build that reads `dep.js` again with no stamp turns it into CommonJS. `lazy.js` is not
  /// read again and keeps its stamp, but its factory must now wrap `dep.js` in `__toESM`.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn an_importee_that_changes_its_kind_misses_the_cached_factory() {
    use rolldown_common::ScanMode;

    let (dir, engine) = lazy_fixture_with_files(
      "render-cache-importee-kind",
      &[
        ("main.js", "import('./lazy.js');\n"),
        ("lazy.js", "import { dep } from './dep.js';\nexport const value = dep;\n"),
        ("dep.js", "export const dep = 1;\n"),
      ],
    );
    engine.run().await.unwrap();
    let first = visit(&engine, "lazy.js").await.unwrap();
    // Changed with no watch event: only the build reads it again.
    std::fs::write(dir.join("dep.js"), "module.exports = { dep: 1 };\n").unwrap();
    let path = dir.join("dep.js").to_string_lossy().into_owned();
    let build =
      engine.bundler.lock().await.incremental_generate(ScanMode::Partial(vec![path.into()])).await;
    let after_build = visit(&engine, "lazy.js").await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let dep_import = |code: &str| {
      code.lines().find(|line| line.contains("loadExports(\"dep.js\")")).map(str::to_owned)
    };
    let before = dep_import(&first.code).unwrap_or_else(|| panic!("{}", first.code));
    assert!(!before.contains("__toESM"), "{before}");
    build.unwrap();
    let after = dep_import(&after_build.code).unwrap_or_else(|| panic!("{}", after_build.code));
    assert!(after.contains("__toESM"), "{after}");
  }

  /// A full build reads every file again and stamps nothing, so it drops every cached factory.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_full_build_drops_every_cached_factory() {
    use rolldown_common::ScanMode;

    let (dir, engine) = lazy_fixture("render-cache-full-build");
    engine.run().await.unwrap();
    let first = visit(&engine, "lazy.js").await.unwrap();
    // Changed with no watch event: only the full build reads it again.
    std::fs::write(dir.join("dep.js"), "export const dep = 'full';\n").unwrap();
    let build = engine.bundler.lock().await.incremental_generate(ScanMode::Full).await;
    let after_build = visit(&engine, "lazy.js").await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(!first.code.contains("full"), "{}", first.code);
    build.unwrap();
    assert!(after_build.code.contains("full"), "{}", after_build.code);
  }

  /// A failed first scan undoes its mark as fetched. Otherwise the next full build would load the
  /// fetched template, and the broken route that no page loaded would fail it.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn a_failed_first_lazy_visit_leaves_the_proxy_a_stub() {
    let (dir, engine) = lazy_fixture_with_files(
      "lazy-failed-unmark",
      &[("main.js", "import('./lazy.js');\n"), ("lazy.js", "export const value = ;\n")],
    );
    engine.run().await.unwrap();

    let failed = visit(&engine, "lazy.js").await;
    let fetched = is_fetched(&engine, &dir).await;
    engine.trigger_full_build().unwrap();
    engine.ensure_latest_bundle_output().await.unwrap();
    let state = engine.get_bundle_state().await.unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    failed.expect_err("lazy.js is broken");
    assert!(!fetched);
    assert!(!state.last_build_errored, "the full build loads the stub");
  }

  /// Helper for coordinator-level trailing debounce tests: creates `main.js`, `foo.js`, and
  /// `bar.js` with HMR enabled and filesystem watching disabled so tests drive `WatchEvent`
  /// messages directly with deterministic timing.
  #[cfg(feature = "testing")]
  #[expect(clippy::type_complexity)]
  fn debounce_fixture(
    name: &str,
    use_debounce: bool,
    debounce_delay: u64,
  ) -> (
    std::path::PathBuf,
    super::DevEngine,
    Arc<std::sync::Mutex<Vec<(HmrUpdate, Vec<String>)>>>,
    Arc<std::sync::Mutex<Vec<String>>>,
    Arc<event_listener::Event>,
  ) {
    use rolldown::{DevModeOptions, ExperimentalOptions};
    use rolldown_common::WatcherFileWatcherOptions;

    let dir = std::env::temp_dir().join(format!("rolldown-dev-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dunce::canonicalize(&dir).unwrap();
    std::fs::write(
      dir.join("main.js"),
      "import { foo } from './foo.js';\nimport { bar } from './bar.js';\nconsole.log(foo, bar);\nif (import.meta.hot) { import.meta.hot.accept(['./foo.js', './bar.js'], () => {}); }\n",
    )
    .unwrap();
    std::fs::write(dir.join("foo.js"), "export const foo = 'foo-v1';\n").unwrap();
    std::fs::write(dir.join("bar.js"), "export const bar = 'bar-v1';\n").unwrap();

    let updates = Arc::new(std::sync::Mutex::new(Vec::new()));
    let outputs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let notify = Arc::new(event_listener::Event::new());

    let updates_cb = Arc::clone(&updates);
    let notify_cb = Arc::clone(&notify);
    let outputs_cb = Arc::clone(&outputs);

    let engine = super::DevEngine::new(
      BundlerConfig::new(
        BundlerOptions {
          input: Some(vec!["./main.js".to_string().into()]),
          cwd: Some(dir.clone()),
          experimental: Some(ExperimentalOptions {
            dev_mode: Some(DevModeOptions::default()),
            ..Default::default()
          }),
          ..Default::default()
        },
        vec![],
      ),
      crate::DevOptions {
        on_hmr_updates: Some(Arc::new(move |res| {
          if let Ok(item) = res {
            updates_cb.lock().unwrap().push(item);
            notify_cb.notify(usize::MAX);
          }
          Box::pin(async {})
        })),
        on_output: Some(Arc::new(move |res| {
          if let Ok(bundle) = res {
            let code = bundle
              .assets
              .iter()
              .filter_map(|o| match o {
                rolldown_common::Output::Chunk(c) => Some(c.code.as_str()),
                rolldown_common::Output::Asset(_) => None,
              })
              .collect::<Vec<_>>()
              .join("\n");
            outputs_cb.lock().unwrap().push(code);
          }
        })),
        watch: Some(crate::DevWatchOptions {
          enabled: Some(false),
          skip_write: true,
          watcher: Some(WatcherFileWatcherOptions {
            use_debounce: Some(use_debounce),
            debounce_delay: Some(debounce_delay),
            ..Default::default()
          }),
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .unwrap();

    (dir, engine, updates, outputs, notify)
  }

  /// Separate `WatchEvent` deliveries for two files within the trailing debounce window must
  /// coalesce into one HMR update carrying both files — never two half-applied updates.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn trailing_debounce_batches_separate_file_events_into_single_hmr_update() {
    use std::time::Duration;

    use rolldown_common::WatcherChangeKind;
    use rolldown_fs_watcher::FsEvent;

    use crate::types::coordinator_msg::CoordinatorMsg;

    let (dir, engine, updates, _outputs, notify) =
      debounce_fixture("trailing-debounce-batch", true, 120);
    engine.run().await.unwrap();

    let foo = dir.join("foo.js");
    let bar = dir.join("bar.js");
    std::fs::write(&foo, "export const foo = 'foo-v2';\n").unwrap();
    engine
      .coordinator_sender
      .unbounded_send(CoordinatorMsg::WatchEvent(vec![FsEvent::new(
        foo.clone(),
        WatcherChangeKind::Update,
      )]))
      .unwrap();

    // Pending debounced edit marks bundle output stale before the timer fires.
    let state = engine.get_bundle_state().await.unwrap();
    assert!(state.has_stale_output);

    // Second file arrives within the trailing window (simulating a second poll tick).
    tokio::time::sleep(Duration::from_millis(40)).await;
    std::fs::write(&bar, "export const bar = 'bar-v2';\n").unwrap();
    let listener = notify.listen();
    engine
      .coordinator_sender
      .unbounded_send(CoordinatorMsg::WatchEvent(vec![FsEvent::new(
        bar.clone(),
        WatcherChangeKind::Update,
      )]))
      .unwrap();

    tokio::time::timeout(Duration::from_secs(5), listener)
      .await
      .expect("debounced HMR update should fire");

    // Give a second stale update (if the batch had been split) time to appear.
    tokio::time::sleep(Duration::from_millis(200)).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let recorded = updates.lock().unwrap();
    assert_eq!(recorded.len(), 1, "expected a single coalesced HMR update, got: {recorded:#?}");
    let (update, changed_files) = &recorded[0];
    assert!(
      matches!(update, HmrUpdate::Changed { .. }),
      "expected Changed update, got: {update:#?}"
    );
    assert!(changed_files.iter().any(|p| p.ends_with("foo.js")), "{changed_files:?}");
    assert!(changed_files.iter().any(|p| p.ends_with("bar.js")), "{changed_files:?}");
  }

  /// Create followed by Delete for the same path inside a debounce window cancels out without
  /// triggering an HMR update or leaving stale state behind.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn trailing_debounce_create_then_delete_cancels_out() {
    use std::time::Duration;

    use rolldown_common::WatcherChangeKind;
    use rolldown_fs_watcher::FsEvent;

    use crate::types::coordinator_msg::CoordinatorMsg;

    let (dir, engine, updates, _outputs, _notify) =
      debounce_fixture("trailing-debounce-cancel", true, 60);
    engine.run().await.unwrap();

    let tmp = dir.join("ephemeral.js");
    engine
      .coordinator_sender
      .unbounded_send(CoordinatorMsg::WatchEvent(vec![FsEvent::new(
        tmp.clone(),
        WatcherChangeKind::Create,
      )]))
      .unwrap();
    engine
      .coordinator_sender
      .unbounded_send(CoordinatorMsg::WatchEvent(vec![FsEvent::new(
        tmp,
        WatcherChangeKind::Delete,
      )]))
      .unwrap();

    let state = engine.get_bundle_state().await.unwrap();
    assert!(!state.has_stale_output);

    tokio::time::sleep(Duration::from_millis(120)).await;

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(updates.lock().unwrap().is_empty());
  }

  /// `ensure_latest_bundle_output` flushes pending debounced edits immediately instead of
  /// returning stale output or stalling for the full debounce delay.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn ensure_latest_bundle_output_flushes_pending_debounced_events() {
    use std::time::Duration;

    use rolldown_common::WatcherChangeKind;
    use rolldown_fs_watcher::FsEvent;

    use crate::types::coordinator_msg::CoordinatorMsg;

    let (dir, engine, updates, outputs, _notify) =
      debounce_fixture("trailing-debounce-ensure-latest", true, 5_000);
    engine.run().await.unwrap();

    let foo = dir.join("foo.js");
    std::fs::write(&foo, "export const foo = 'foo-flushed';\n").unwrap();
    engine
      .coordinator_sender
      .unbounded_send(CoordinatorMsg::WatchEvent(vec![FsEvent::new(
        foo,
        WatcherChangeKind::Update,
      )]))
      .unwrap();

    tokio::time::timeout(Duration::from_secs(2), engine.ensure_latest_bundle_output())
      .await
      .expect("ensure_latest_bundle_output should flush without waiting for the 5s debounce")
      .unwrap();

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(updates.lock().unwrap().len(), 1);
    let last_output = outputs.lock().unwrap().last().cloned().unwrap_or_default();
    assert!(last_output.contains("foo-flushed"), "{last_output}");
  }

  /// With `use_debounce: false`, `WatchEvent`s dispatch immediately regardless of `debounce_delay`.
  #[cfg(feature = "testing")]
  #[tokio::test]
  async fn use_debounce_false_dispatches_watch_events_immediately() {
    use std::time::Duration;

    use rolldown_common::WatcherChangeKind;
    use rolldown_fs_watcher::FsEvent;

    use crate::types::coordinator_msg::CoordinatorMsg;

    let (dir, engine, updates, _outputs, notify) =
      debounce_fixture("trailing-debounce-disabled", false, 5_000);
    engine.run().await.unwrap();

    let foo = dir.join("foo.js");
    std::fs::write(&foo, "export const foo = 'foo-immediate';\n").unwrap();
    let listener = notify.listen();
    engine
      .coordinator_sender
      .unbounded_send(CoordinatorMsg::WatchEvent(vec![FsEvent::new(
        foo,
        WatcherChangeKind::Update,
      )]))
      .unwrap();

    tokio::time::timeout(Duration::from_secs(2), listener)
      .await
      .expect("use_debounce: false must not wait for debounce_delay");

    engine.close().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(updates.lock().unwrap().len(), 1);
  }
}
