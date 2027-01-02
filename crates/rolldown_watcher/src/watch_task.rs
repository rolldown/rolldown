use std::{
  path::Path,
  sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
  },
  time::{Instant, UNIX_EPOCH},
};

use arcstr::ArcStr;
use async_lock::Mutex as TokioMutex;
use rolldown::{Bundler, BundlerBuilder, BundlerConfig};
use rolldown_common::{BundleMode, NormalizedBundlerOptions, ScanMode, WatcherChangeKind};
use rolldown_error::{BatchedBuildDiagnostic, BuildDiagnostic, BuildResult};
use rolldown_fs::FileStat;
use rolldown_fs_watcher::{FsWatcher, FsWatcherConfig};
use rolldown_utils::{indexmap::FxIndexMap, pattern_filter};
use sugar_path::SugarPath;

use crate::{
  event::{BundleEndEventData, BundleStartEventData, WatchErrorEventData},
  file_change_event::FileChangeEvent,
  task_fs_event_handler::TaskFsEventHandler,
};

oxc_index::define_index_type! {
  pub struct WatchTaskIdx = u32;
}

/// Per-task data container that owns a bundler and its file-system watcher.
pub struct WatchTask {
  bundler: Arc<TokioMutex<Bundler>>,
  options: Arc<NormalizedBundlerOptions>,
  fs_watcher: std::sync::Mutex<FsWatcher>,
  pub(crate) needs_rebuild: bool,
  /// The changed files of the last rebuild, from before it read them.
  pub(crate) built_changes: Arc<FxIndexMap<String, FileStat>>,
  closed: Arc<AtomicBool>,
}

impl WatchTask {
  pub(crate) fn new(
    config: BundlerConfig,
    fs_handler: TaskFsEventHandler,
    fs_watcher_config: &FsWatcherConfig,
    closed: &Arc<AtomicBool>,
  ) -> BuildResult<Self> {
    // Validation: dev_mode not allowed with watch
    if config.options.experimental.as_ref().and_then(|e| e.dev_mode.as_ref()).is_some() {
      return Err(
        BuildDiagnostic::bundler_initialize_error(
          "The \"experimental.devMode\" option is only supported with the \"dev\" API. \
           It cannot be used with \"watch\". Please use the \"dev\" API for dev mode functionality."
            .to_string(),
          None,
        )
        .into(),
      );
    }

    let bundler = BundlerBuilder::default()
      .with_options(config.options)
      .with_plugins(config.plugins)
      .build()?;

    let options = Arc::clone(bundler.options());
    let watcher = options.watch.watcher.clone().unwrap_or_default();
    let fs_watcher = FsWatcher::new(
      fs_handler,
      &FsWatcherConfig {
        use_polling: watcher.use_polling.unwrap_or(fs_watcher_config.use_polling),
        poll_interval: watcher.poll_interval.unwrap_or(fs_watcher_config.poll_interval),
        compare_contents_for_polling: watcher
          .compare_contents_for_polling
          .unwrap_or(fs_watcher_config.compare_contents_for_polling),
        use_debounce: watcher.use_debounce.unwrap_or(fs_watcher_config.use_debounce),
        debounce_delay: watcher.debounce_delay.unwrap_or(fs_watcher_config.debounce_delay),
        debounce_tick_rate: watcher.debounce_tick_rate.or(fs_watcher_config.debounce_tick_rate),
        ignored: options.watch.exclude.clone(),
        cwd: options.cwd.clone(),
        ..fs_watcher_config.clone()
      },
    )?;
    Ok(Self {
      bundler: Arc::new(TokioMutex::new(bundler)),
      options,
      fs_watcher: std::sync::Mutex::new(fs_watcher),
      needs_rebuild: true,
      built_changes: Arc::default(),
      closed: Arc::clone(closed),
    })
  }

  /// Run a build and return the outcome for the caller to emit events.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(crate) async fn build(&mut self, task_index: WatchTaskIdx) -> BuildResult<BuildOutcome> {
    if !self.needs_rebuild {
      return Ok(BuildOutcome::Skipped);
    }

    let start_time = Instant::now();

    let skip_write = self.options.watch.skip_write;
    // Use field-level borrows so the closure can capture fs_watcher/options
    // without conflicting with the &mut self borrow on bundler.
    let fs_watcher_ref = &self.fs_watcher;
    let options_ref = &*self.options;

    // Scope the bundler lock to minimize lock duration
    let closed = Arc::clone(&self.closed);
    let (result, new_watch_files, bundle_handle) = {
      let mut bundler = self.bundler.lock().await;

      // Clear stale plugin driver state from previous build.
      if let Some(last_bundle_handle) = &bundler.last_bundle_handle {
        last_bundle_handle.clear_for_next_build();
      }

      // Always clear the resolver and tsconfig caches before each rebuild in
      // watch mode to avoid stale resolution and transform results from
      // modified package.json/tsconfig/export maps.
      bundler.clear_resolver_cache();
      bundler.clear_transform_tsconfig_cache();

      // Use with_cached_bundle_experimental to register FS watches between scan and write phases.
      // This ensures changes made during render hooks (e.g. renderStart modifying a file)
      // are detected by the FS watcher.
      let result = bundler
        .with_cached_bundle_experimental(BundleMode::FullBuild, async |bundle| {
          let scan_result = bundle.scan_modules(ScanMode::Full).await;

          // Register watch files discovered during scan BEFORE checking scan errors
          // (so files are watched even on error — enables recovery when user fixes the issue)
          let watch_files: Vec<ArcStr> = bundle.get_watch_files().files();
          Self::update_watch_files_from(fs_watcher_ref, options_ref, &watch_files)?;

          let scan_output = scan_result?;

          // Watcher closed mid-build: signal cancellation to the caller via `None`.
          if closed.load(Ordering::Relaxed) {
            return Ok(None);
          }

          let output = if skip_write {
            bundle.bundle_generate(scan_output).await?
          } else {
            bundle.bundle_write(scan_output).await?
          };
          Ok(Some(output))
        })
        .await;

      // Extract the bundle handle for event data (watch files + close support)
      let bundle_handle =
        bundler.last_bundle_handle.clone().expect("bundle handle should exist after build");

      // Collect watch files while we have the lock (may include render-phase files)
      let new_watch_files: Vec<ArcStr> = bundle_handle.watch_files().files();

      (result, new_watch_files, bundle_handle)
    };

    // Also register any files discovered during render/write phase
    self.update_watch_files(&new_watch_files)?;

    #[expect(clippy::cast_possible_truncation)]
    let duration = start_time.elapsed().as_millis() as u32;

    self.needs_rebuild = false;

    match result {
      Ok(None) => Ok(BuildOutcome::Closed),
      Ok(Some(output)) => {
        // Emit build warnings (e.g. CIRCULAR_DEPENDENCY) via the on_log callback,
        // matching the behavior of the non-watch build path.
        if let Err(err) = rolldown::emit_warnings(&output.warnings, &self.options).await {
          return Ok(BuildOutcome::Error(WatchErrorEventData {
            task_index,
            diagnostics: Arc::from(BatchedBuildDiagnostic::from(err).into_vec()),
            cwd: self.options.cwd.clone(),
            bundle_handle,
          }));
        }
        Ok(BuildOutcome::Success(BundleEndEventData {
          task_index,
          output: self
            .options
            .cwd
            .join(self.options.file.as_deref().unwrap_or(&self.options.out_dir))
            .absolutize()
            .to_string_lossy()
            .into_owned(),
          duration,
          bundle_handle,
        }))
      }
      Err(errs) => Ok(BuildOutcome::Error(WatchErrorEventData {
        task_index,
        diagnostics: Arc::from(errs.into_vec()),
        cwd: self.options.cwd.clone(),
        bundle_handle,
      })),
    }
  }

  /// Start event data for this task
  pub(crate) fn start_event_data(&self, task_index: WatchTaskIdx) -> BundleStartEventData {
    BundleStartEventData { task_index }
  }

  /// Update watched files by adding new ones to the fs watcher.
  fn update_watch_files(&self, files: &[ArcStr]) -> BuildResult<()> {
    Self::update_watch_files_from(&self.fs_watcher, &self.options, files)
  }

  /// Static helper: update FS watcher with newly discovered files.
  /// Separated from `&self` to allow calling from closures during build.
  fn update_watch_files_from(
    fs_watcher: &std::sync::Mutex<FsWatcher>,
    options: &NormalizedBundlerOptions,
    files: &[ArcStr],
  ) -> BuildResult<()> {
    let cwd = options.cwd.to_string_lossy();
    fs_watcher.lock().expect("fs_watcher lock poisoned").watch_paths(
      files.iter().map(ArcStr::as_str),
      |path| {
        // A missing path is still watched: notify tracks it through its parent directory, so
        // creating it (for example a missing tsconfig target) reports a change.
        pattern_filter::filter(
          options.watch.exclude.as_deref(),
          options.watch.include.as_deref(),
          &path.to_string_lossy(),
          &cwd,
        )
        .inner()
      },
    )?;
    Ok(())
  }

  /// Mark this task as needing rebuild if the changed file is in our watch list and the last
  /// build did not start with this change. `stat` is the file now.
  /// Returns `true` if the change is relevant to this task.
  pub(crate) fn mark_needs_rebuild(
    &mut self,
    change: &FileChangeEvent,
    stat: Option<FileStat>,
  ) -> bool {
    // HFS+ and FAT32 store whole seconds, so two saves can look the same there.
    let is_fine_grained = stat.and_then(|stat| stat.modified).is_some_and(|time| {
      time.duration_since(UNIX_EPOCH).is_ok_and(|time| time.subsec_nanos() != 0)
    });
    // Only `Update`: without an inode (Windows), a file put in place of another can look the same.
    let is_built = change.kind == WatcherChangeKind::Update
      && is_fine_grained
      && self.built_changes.get(&change.path).copied() == stat;
    if is_built || !self.is_watched_file(&change.path) {
      return false;
    }
    self.needs_rebuild = true;
    true
  }

  /// Call on_invalidate callback if the path is in watch list
  pub(crate) async fn call_on_invalidate(&self, path: &str) {
    if self.is_watched_file(path) {
      let bundler = self.bundler.lock().await;
      if let Some(on_invalidate) = &bundler.options().watch.on_invalidate {
        on_invalidate.call(path);
      }
    }
  }

  /// Call watch_change plugin hook
  #[tracing::instrument(level = "debug", skip(self))]
  pub(crate) async fn call_watch_change(&self, path: &str, kind: WatcherChangeKind) {
    let bundler = self.bundler.lock().await;
    if let Some(plugin_driver) =
      bundler.last_bundle_handle.as_ref().map(rolldown::BundleHandle::plugin_driver)
    {
      let _ = plugin_driver.watch_change(path, kind).await.map_err(|e| {
        tracing::error!("watch_change plugin hook error: {e:?}");
      });
    }
  }

  /// Call close_watcher plugin hooks
  #[tracing::instrument(level = "debug", skip_all)]
  pub(crate) async fn call_hook_close_watcher(&self) {
    let bundler = self.bundler.lock().await;
    if let Some(last_bundle_handle) = &bundler.last_bundle_handle {
      let _ = last_bundle_handle.plugin_driver().close_watcher().await.map_err(|e| {
        tracing::error!("close_watcher plugin hook error: {e:?}");
      });
    }
  }

  #[tracing::instrument(level = "debug", skip_all)]
  pub(crate) async fn close(&self) -> anyhow::Result<()> {
    let mut bundler = self.bundler.lock().await;
    let result = bundler.close().await;
    if let Some(handle) = &bundler.last_bundle_handle {
      handle.plugin_driver().clear();
    }
    result.map_err(Into::into)
  }

  fn is_watched_file(&self, path: &str) -> bool {
    self.fs_watcher.lock().expect("fs_watcher lock poisoned").is_watched(Path::new(path))
  }
}

/// Outcome of a build attempt
pub enum BuildOutcome {
  /// Build was skipped (no rebuild needed)
  Skipped,
  /// Build succeeded
  Success(BundleEndEventData),
  /// Build had errors (but didn't fail fatally)
  Error(WatchErrorEventData),
  /// `watcher.close()` was called during the build; output was discarded.
  Closed,
}
