use crate::{bundle::bundle_handle::BundleHandle, persistent_cache::SharedPersistentScanCache};

use super::super::{
  SharedOptions, SharedResolver,
  hmr::module_graph_delta::DevRowsView,
  module_loader::module_side_effects_overrides::apply_module_side_effects_overrides,
  stages::{
    generate_stage::GenerateStage,
    link_stage::LinkStage,
    scan_stage::{NormalizedScanStageOutput, ScanStage, ScanStageOutput},
  },
  types::{bundle_output::BundleOutput, scan_stage_cache::ScanStageCache},
  utils::{fs_utils::clean_dir, import_defer_fallback::apply_import_defer_support},
};
use anyhow::Context;
use arcstr::ArcStr;
use rolldown_common::{
  GetLocalDbMut, Module, Output, ResolvedId, ScanMode, SharedFileEmitter, SharedHmrSession,
  SymbolRefDb,
};
use rolldown_devtools::{action, trace_action, trace_action_enabled};
use rolldown_error::{
  BatchedBuildDiagnostic, BuildDiagnostic, BuildResult, EventKindSwitcher, Severity,
};
use rolldown_fs::{FileSystem, OsFileSystem};
use rolldown_plugin::{
  HookBuildEndArgs, HookCloseBundleArgs, HookRenderErrorArgs, SharedPluginDriver,
};
use rolldown_utils::rustc_hash::FxHashSetExt as _;
use rustc_hash::FxHashSet;
use std::{
  path::{Path, PathBuf},
  sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
  },
};
use sugar_path::SugarPath;

#[expect(
  clippy::struct_field_names,
  reason = "`bundle_span` emphasizes this's a span for this bundle, not a session level span"
)]
pub struct Bundle<Fs: FileSystem + Clone + 'static = OsFileSystem> {
  pub(crate) fs: Fs,
  pub(crate) options: SharedOptions,
  pub(crate) resolver: SharedResolver<Fs>,
  pub(crate) file_emitter: SharedFileEmitter,
  pub(crate) plugin_driver: SharedPluginDriver,
  pub(crate) warnings: Vec<BuildDiagnostic>,
  /// The warnings about options and about cleaning the output directory. They come after `warnings`.
  pub(crate) setup_warnings: Vec<BuildDiagnostic>,
  pub(crate) cache: ScanStageCache,
  pub(crate) bundle_span: tracing::Span,
  pub(crate) _activity: crate::utils::build_activity::BuildActivity,
  pub(crate) close_hooks_completed: Arc<AtomicBool>,
  pub(crate) persistent_cache: Option<SharedPersistentScanCache>,
  pub(crate) hmr_session: SharedHmrSession,
}

impl<Fs: FileSystem + Clone + 'static> Bundle<Fs> {
  #[tracing::instrument(level = "debug", skip_all, parent = &self.bundle_span)]
  /// This method intentionally get the ownership of `self` to show that the method cannot be called multiple times.
  pub async fn write(mut self) -> BuildResult<BundleOutput> {
    let start = self.plugin_driver.build_timings.start();
    let result = async {
      self.trace_action_session_meta();
      trace_action!(action::BuildStart { action: "BuildStart" });
      let scan_stage_output = self.scan_modules(ScanMode::Full).await?;

      let ret = self.bundle_write(scan_stage_output).await;
      self.wait_for_persistent_cache_flush().await;
      trace_action!(action::BuildEnd { action: "BuildEnd" });
      ret
    }
    .await;
    self.plugin_driver.build_timings.record_total(start);
    if result.is_err() {
      self.emit_warnings_of_failed_build().await;
    }
    result
  }

  #[tracing::instrument(level = "debug", skip_all, parent = &self.bundle_span)]
  /// This method intentionally get the ownership of `self` to show that the method cannot be called multiple times.
  pub async fn generate(mut self) -> BuildResult<BundleOutput> {
    let start = self.plugin_driver.build_timings.start();
    let result = async {
      self.trace_action_session_meta();
      trace_action!(action::BuildStart { action: "BuildStart" });
      let scan_stage_output = self.scan_modules(ScanMode::Full).await?;

      let ret = self.bundle_generate(scan_stage_output).await;
      self.wait_for_persistent_cache_flush().await;
      trace_action!(action::BuildEnd { action: "BuildEnd" });
      ret
    }
    .await;
    self.plugin_driver.build_timings.record_total(start);
    if result.is_err() {
      self.emit_warnings_of_failed_build().await;
    }
    result
  }

  #[tracing::instrument(level = "debug", skip_all, parent = &self.bundle_span)]
  /// This method intentionally get the ownership of `self` to show that the method cannot be called multiple times.
  pub async fn scan(mut self) -> BuildResult<()> {
    let result = self.scan_modules(ScanMode::Full).await;
    self.wait_for_persistent_cache_flush().await;
    result?;
    Ok(())
  }

  /// Await the `onLog` callback tasks spawned so far and fold any error they produced into the
  /// result, so a throwing `onLog` fails the build. The watcher and incremental builds call
  /// `scan_modules`, `bundle_write` and `bundle_generate` directly, so the drain lives in those
  /// rather than in `write()` and `generate()`.
  async fn merge_log_hook_errors<T>(&self, result: BuildResult<T>) -> BuildResult<T> {
    let errors = self.plugin_driver.await_log_hook_tasks().await;
    if errors.is_empty() {
      return result;
    }
    let diagnostics = errors.into_iter().map(BuildDiagnostic::from);
    match result {
      Ok(_) => Err(BatchedBuildDiagnostic::new(diagnostics.collect())),
      Err(mut batched) => {
        batched.extend(diagnostics);
        Err(batched)
      }
    }
  }

  /// The caller sends the warnings in the output of a successful build. A failed build has no
  /// output, so its warnings are sent here.
  pub(crate) async fn emit_warnings_of_failed_build(&mut self) {
    self.warnings.append(&mut self.setup_warnings);
    // The build error is the one to report, also when a handler throws.
    let _ = crate::emit_warnings(&std::mem::take(&mut self.warnings), &self.options).await;
  }

  /// The cache data of a build is written in the background while the build links and
  /// generates. A one-time build waits for it, so that the process does not exit first.
  pub async fn wait_for_persistent_cache_flush(&self) {
    if let Some(persistent_cache) = &self.persistent_cache {
      persistent_cache.wait_for_flush(&self.options).await;
    }
  }

  /// New code that calls `scan_modules` and `bundle_write` directly must call
  /// `emit_warnings_of_failed_build` after an error, or go through `with_cached_bundle`.
  #[tracing::instrument(level = "debug", skip_all, parent = &self.bundle_span)]
  pub async fn scan_modules(
    &mut self,
    scan_mode: ScanMode<ArcStr>,
  ) -> BuildResult<NormalizedScanStageOutput> {
    self.scan_modules_with_warnings_mode(scan_mode, crate::ScanWarningsMode::Keep).await
  }

  #[tracing::instrument(level = "debug", skip_all, parent = &self.bundle_span)]
  pub async fn scan_modules_with_warnings_mode(
    &mut self,
    scan_mode: ScanMode<ArcStr>,
    scan_warnings_mode: crate::ScanWarningsMode,
  ) -> BuildResult<NormalizedScanStageOutput> {
    // The whole scan (buildStart through buildEnd) is the build phase. Resetting on every exit
    // means a failed scan cannot leave the emitter stuck in the build phase, where a later emit
    // (e.g. an HMR patch after a failed rebuild) could still change an already-emitted filename.
    self.plugin_driver.file_emitter.enter_build_phase();
    let result = self.scan_modules_impl(scan_mode, scan_warnings_mode).await;
    self.plugin_driver.file_emitter.enter_output_phase();
    result
  }

  async fn scan_modules_impl(
    &mut self,
    scan_mode: ScanMode<ArcStr>,
    scan_warnings_mode: crate::ScanWarningsMode,
  ) -> BuildResult<NormalizedScanStageOutput> {
    trace_action!(action::BuildStart { action: "BuildStart" });
    let is_full_scan_mode = scan_mode.is_full();

    // Clear the module options of earlier builds before `buildStart` can set new ones.
    if is_full_scan_mode {
      self.plugin_driver.module_side_effects_overrides.clear();
      if let Some(reset_js_module_options) = &self.options.reset_js_module_options {
        reset_js_module_options.call(None).await?;
      }
    }

    if !is_full_scan_mode {
      // See `ScanStageCache::pending_build_rescans`.
      for resolved_id in &self.cache.pending_build_rescans {
        if self.cache.pending_rescans.iter().all(|queued| queued.id != resolved_id.id) {
          self.cache.pending_rescans.push(resolved_id.clone());
        }
      }
    }

    let mut scan_stage_output = match ScanStage::new(
      Arc::clone(&self.options),
      Arc::clone(&self.plugin_driver),
      self.fs.clone(),
      Arc::clone(&self.resolver),
      self.persistent_cache.clone(),
    )
    .scan(scan_mode, &mut self.cache, scan_warnings_mode, &mut self.warnings)
    .await
    {
      Ok(v) => v,
      Err(errors) => return Err(self.handle_build_error(errors).await),
    };
    self.cache.pending_build_rescans.clear();
    self.warnings.append(&mut scan_stage_output.warnings);

    // The files this scan fetched; `repair_cache_after_failed_build` queues them again if the
    // build fails.
    let fetched_resolved_ids = if is_full_scan_mode {
      vec![]
    } else {
      scan_stage_output
        .module_table
        .iter()
        .filter_map(Module::as_normal)
        .map(|module| module.originative_resolved_id.clone())
        .collect()
    };

    let mut scan_stage_output = match self
      .normalize_scan_stage_output_and_update_cache(scan_stage_output, is_full_scan_mode)
      .await
    {
      Ok(output) => output,
      Err(errors) => {
        self.repair_cache_after_failed_build(is_full_scan_mode, fetched_resolved_ids, None);
        return Err(errors);
      }
    };

    // See internal-docs/import-defer/implementation.md ("Whole-build fallback").
    if let Err(errors) = apply_import_defer_support(&mut scan_stage_output, &self.options) {
      self.warnings.append(&mut scan_stage_output.warnings);
      // The same hooks as for an error of the scan, where an eager import reports these errors.
      let errors = BatchedBuildDiagnostic::new(errors);
      self.repair_cache_after_failed_build(
        is_full_scan_mode,
        fetched_resolved_ids,
        Some(scan_stage_output.symbol_ref_db),
      );
      return Err(self.handle_build_error(errors).await);
    }

    self.warnings.append(&mut scan_stage_output.warnings);

    let promoted = self.take_promoted_errors(&mut Vec::new());
    if !promoted.is_empty() {
      self.repair_cache_after_failed_build(
        is_full_scan_mode,
        fetched_resolved_ids,
        Some(scan_stage_output.symbol_ref_db),
      );
      return Err(self.handle_build_error(promoted.into()).await);
    }

    if let Err(errors) = self.end_build_phase(&mut scan_stage_output).await {
      self.repair_cache_after_failed_build(
        is_full_scan_mode,
        fetched_resolved_ids,
        Some(scan_stage_output.symbol_ref_db),
      );
      return Err(errors);
    }

    // Output hooks still share the resolver. Only the scan cache can be retired here.
    // See internal-docs/bundler-data-lifecycle/implementation.md.
    if !self.options.experimental.is_incremental_build_enabled() {
      crate::utils::defer_drop::spawn_drop(std::mem::take(&mut self.cache));
    }
    scan_stage_output.warnings = std::mem::take(&mut self.warnings);
    Ok(scan_stage_output)
  }

  async fn end_build_phase(
    &mut self,
    scan_stage_output: &mut NormalizedScanStageOutput,
  ) -> BuildResult<()> {
    Self::trace_action_module_graph_ready(scan_stage_output);
    // Drain before `buildEnd` so the hook receives an error thrown by `onLog` during the scan.
    if let Err(errors) = self.merge_log_hook_errors(Ok(())).await {
      return Err(self.handle_build_error(errors).await);
    }

    self.plugin_driver.build_end(None).await?;
    self.plugin_driver.module_side_effects_overrides.mark_build_end_done();
    trace_action!(action::BuildEnd { action: "BuildEnd" });

    // `getModuleInfo(id).moduleSideEffects` writes in `buildEnd` reach tree shaking, and the
    // snapshot that the next partial scan starts from.
    let overrides = &self.plugin_driver.module_side_effects_overrides;
    apply_module_side_effects_overrides(&self.options, overrides, scan_stage_output).await?;
    self.cache.apply_module_side_effects_overrides(&self.options, overrides).await?;
    Ok(())
  }

  async fn handle_build_error(
    &mut self,
    mut errors: BatchedBuildDiagnostic,
  ) -> BatchedBuildDiagnostic {
    self.emit_warnings_of_failed_build().await;
    debug_assert!(errors.iter().all(|e| e.severity() == Severity::Error));
    if let Err(error) = self
      .plugin_driver
      .build_end(Some(&HookBuildEndArgs { errors: &errors, cwd: &self.options.cwd }))
      .await
    {
      errors.extend(BatchedBuildDiagnostic::from(error).into_vec());
      return errors;
    }
    // Report only the build errors when a closeBundle hook fails too. The plugins after it were not
    // called, so the flag stays unset and closing the bundle runs the hooks again.
    if self
      .plugin_driver
      .close_bundle(Some(&HookCloseBundleArgs { errors: &errors, cwd: &self.options.cwd }))
      .await
      .is_ok()
    {
      self.close_hooks_completed.store(true, Ordering::SeqCst);
    }
    errors
  }

  /// Leaves the cache whole after a build failed between updating it and `bundle_up`, and queues
  /// this build's files in [`ScanStageCache::pending_build_rescans`].
  /// See internal-docs/bundler-data-lifecycle/implementation.md ("Cache integrity on a failed build").
  ///
  /// `symbol_ref_db` is the symbol table of the scan output, if
  /// `normalize_scan_stage_output_and_update_cache` returned one.
  fn repair_cache_after_failed_build(
    &mut self,
    is_full_scan_mode: bool,
    fetched_resolved_ids: Vec<ResolvedId>,
    symbol_ref_db: Option<SymbolRefDb>,
  ) {
    if is_full_scan_mode {
      // No graph to build on: empty the cache, so the next build is a full one.
      crate::utils::defer_drop::spawn_drop(std::mem::take(&mut self.cache));
      return;
    }
    if let Some(symbol_ref_db) = symbol_ref_db {
      // `create_output` moved the table, scoping included, out of the cache.
      self.cache.get_snapshot_mut().symbol_ref_db = symbol_ref_db;
    }
    let (pending_build_rescans, unreached) =
      self.cache.still_needed(&self.cache.importers, fetched_resolved_ids);
    self.cache.pending_build_rescans = pending_build_rescans;
    self.cache.mark_fetch_when_reached(unreached);
  }

  #[inline]
  pub fn options(&self) -> &SharedOptions {
    &self.options
  }

  pub fn get_watch_files(&self) -> &Arc<rolldown_plugin::WatchFiles> {
    &self.plugin_driver.watch_files
  }

  pub fn context(&self) -> BundleHandle {
    BundleHandle {
      options: Arc::clone(&self.options),
      plugin_driver: Arc::clone(&self.plugin_driver),
      closed: Arc::default(),
      close_hooks_completed: Arc::clone(&self.close_hooks_completed),
      superseded: Arc::default(),
    }
  }

  #[tracing::instrument(level = "debug", skip_all, parent = &self.bundle_span)]
  pub async fn bundle_write(
    &mut self,
    scan_stage_output: NormalizedScanStageOutput,
  ) -> BuildResult<BundleOutput> {
    let result = self.bundle_write_impl(scan_stage_output).await;
    self.finish_output_stage(result).await
  }

  async fn bundle_write_impl(
    &mut self,
    scan_stage_output: NormalizedScanStageOutput,
  ) -> BuildResult<BundleOutput> {
    let dist_dir = self.options.cwd.join(&self.options.out_dir);

    if self.options.clean_dir && self.options.file.is_none() {
      if let Err(err) = clean_dir(&self.fs, &dist_dir) {
        let diag = BuildDiagnostic::could_not_clean_directory(
          dist_dir.display().to_string(),
          err.to_string(),
        );
        if self.options.error_checks.contains(EventKindSwitcher::CouldNotCleanDirectory) {
          return Err(self.handle_render_error(vec![diag].into()).await);
        }
        self.setup_warnings.push(diag.with_severity_warning());
      }
    }

    let mut output = self.bundle_up(scan_stage_output, /* is_write */ true).await?;

    self.fs.create_dir_all(&dist_dir).with_context(|| {
      format!("Could not create directory for output chunks: {}", dist_dir.display())
    })?;

    // Validate every filename before writing anything, so an invalid name does not leave a
    // partially written output directory behind.
    for chunk in &output.assets {
      if chunk.filename().contains('\0') {
        let pattern_name = match chunk {
          rolldown_common::Output::Chunk(c) => {
            if c.is_entry {
              "output.entryFileNames"
            } else {
              "output.chunkFileNames"
            }
          }
          rolldown_common::Output::Asset(_) => "output.assetFileNames",
        };
        return Err(
          BuildDiagnostic::invalid_option(rolldown_error::InvalidOptionType::NulByteInFilename {
            pattern_name: pattern_name.to_string(),
          })
          .into(),
        );
      }
    }

    let destinations = output
      .assets
      .iter()
      .map(|chunk| (chunk, dist_dir.join(chunk.filename())))
      .collect::<Vec<_>>();

    // Create each distinct parent directory once, instead of probing it for every file.
    let mut parents = destinations
      .iter()
      .filter_map(|(_, dest)| dest.parent())
      .filter(|parent| *parent != dist_dir.as_path())
      .collect::<Vec<_>>();
    parents.sort_unstable();
    parents.dedup();
    for parent in parents {
      self.fs.create_dir_all(parent).with_context(|| {
        format!("Could not create directory for output chunks: {}", parent.display())
      })?;
    }

    let write = |(chunk, dest): &(&Output, PathBuf)| {
      self
        .fs
        .write(dest, chunk.content_as_bytes())
        .with_context(|| format!("Failed to write file in {}", dest.display()))
    };
    let mut seen = FxHashSet::with_capacity(destinations.len());
    // `foo.js` and `Foo.js` are one file on case-insensitive file systems, and `a/../foo.js` is
    // `foo.js` on any file system.
    if cfg!(not(target_family = "wasm"))
      && destinations
        .iter()
        .all(|(_, dest)| seen.insert(dest.normalize().to_string_lossy().to_lowercase()))
    {
      // Large builds emit tens of thousands of files; writing them one at a time leaves the
      // output stage bound by per-file syscall latency. Distinct paths are independent, so write
      // them in parallel and report the first failure in output order to keep errors stable.
      std::thread::scope(|scope| {
        let odd =
          scope.spawn(|| destinations.iter().skip(1).step_by(2).map(write).collect::<Vec<_>>());
        let even = destinations.iter().step_by(2).map(write).collect::<Vec<_>>();
        itertools::interleave(even, odd.join().expect("output writer thread panicked"))
          .collect::<anyhow::Result<()>>()
      })?;
    } else {
      // Write in order, so the last output that names a file wins.
      // WebAssembly always takes this path.
      destinations.iter().try_for_each(write)?;
    }

    self.plugin_driver.write_bundle(&mut output.assets, &self.options, &mut self.warnings).await?;

    Ok(output)
  }

  #[tracing::instrument(level = "debug", skip_all, parent = &self.bundle_span)]
  pub async fn bundle_generate(
    &mut self,
    scan_stage_output: NormalizedScanStageOutput,
  ) -> BuildResult<BundleOutput> {
    let result = self.bundle_up(scan_stage_output, false).await;
    self.finish_output_stage(result).await
  }

  async fn finish_output_stage(
    &mut self,
    result: BuildResult<BundleOutput>,
  ) -> BuildResult<BundleOutput> {
    let result = self.merge_log_hook_errors(result).await;
    let mut result = self.invalidate_js_side_cache(result).await;
    if let Ok(output) = &mut result {
      output.warnings.append(&mut self.warnings);
      output.warnings.append(&mut self.setup_warnings);
      if !self.options.error_checks.is_empty() {
        let (remaining, promoted) = rolldown_error::promote_warnings_to_errors(
          std::mem::take(&mut output.warnings),
          &self.options.error_checks,
        );
        if !promoted.is_empty() {
          self.warnings = remaining;
          return Err(self.handle_render_error(promoted.into()).await);
        }
        output.warnings = remaining;
      }
    }
    result
  }

  /// Partition `extra_warnings`, `self.warnings`, and `self.setup_warnings` by
  /// `options.error_checks`, leaving non-promoted warnings in place and returning
  /// any diagnostics promoted to `Severity::Error`.
  fn take_promoted_errors(
    &mut self,
    extra_warnings: &mut Vec<BuildDiagnostic>,
  ) -> Vec<BuildDiagnostic> {
    if self.options.error_checks.is_empty() {
      return Vec::new();
    }
    let (remaining_extra, mut promoted) = rolldown_error::promote_warnings_to_errors(
      std::mem::take(extra_warnings),
      &self.options.error_checks,
    );
    *extra_warnings = remaining_extra;
    let (remaining_warnings, promoted_warnings) = rolldown_error::promote_warnings_to_errors(
      std::mem::take(&mut self.warnings),
      &self.options.error_checks,
    );
    self.warnings = remaining_warnings;
    promoted.extend(promoted_warnings);
    let (remaining_setup, promoted_setup) = rolldown_error::promote_warnings_to_errors(
      std::mem::take(&mut self.setup_warnings),
      &self.options.error_checks,
    );
    self.setup_warnings = remaining_setup;
    promoted.extend(promoted_setup);
    promoted
  }

  /// A plugin may read `chunk.code` in `generateBundle` or `writeBundle` before a later hook fails, so the
  /// JS side must drop its per-build caches on every exit of the output stage, not only on success.
  async fn invalidate_js_side_cache(
    &self,
    result: BuildResult<BundleOutput>,
  ) -> BuildResult<BundleOutput> {
    let Some(invalidate_js_side_cache) = &self.options.invalidate_js_side_cache else {
      return result;
    };
    match (result, invalidate_js_side_cache.call().await) {
      (Ok(output), Ok(())) => Ok(output),
      // The build error is the one to report.
      (Err(errors), _) => Err(errors),
      (Ok(_), Err(err)) => Err(err.into()),
    }
  }

  #[tracing::instrument(level = "debug", skip(self, output))]
  async fn normalize_scan_stage_output_and_update_cache(
    &mut self,
    output: ScanStageOutput,
    is_full_scan_mode: bool,
  ) -> BuildResult<NormalizedScanStageOutput> {
    let is_incremental = self.options.experimental.is_incremental_build_enabled();

    if is_full_scan_mode {
      let mut output: NormalizedScanStageOutput =
        output.try_into().expect("Should be able to convert to NormalizedScanStageOutput");
      // A full scan started from an empty cache, and the build fails on this error, so commit
      // nothing: the next build is a full one, as after a failed full scan.
      // See internal-docs/bundler-data-lifecycle/implementation.md ("Cache integrity on a failed build").
      apply_module_side_effects_overrides(
        &self.options,
        &self.plugin_driver.module_side_effects_overrides,
        &mut output,
      )
      .await?;
      if is_incremental {
        self.cache.set_snapshot(output.make_copy());
      }
      return Ok(output);
    }

    self.cache.merge(output, &self.plugin_driver)?;
    self
      .cache
      .apply_module_side_effects_overrides(
        &self.options,
        &self.plugin_driver.module_side_effects_overrides,
      )
      .await?;
    Ok(self.cache.create_output())
  }

  async fn bundle_up(
    &mut self,
    scan_stage_output: NormalizedScanStageOutput,
    is_write: bool,
  ) -> BuildResult<BundleOutput> {
    // The one stretch of a build with no plugin in it, which is what makes it a usable
    // baseline for "was this build plugin-bound?" — see `BuildTimings`.
    let link_start = self.plugin_driver.build_timings.start();
    let (mut link_stage_output, ast_table, used_symbol_refs_builder) =
      LinkStage::new(scan_stage_output, &self.options).link();
    self.plugin_driver.build_timings.record_link_stage(link_start);

    // Numbers are given out here, before chunks render in parallel and only read them.
    let dev_rows = self
      .options
      .is_dev_mode_enabled()
      .then(|| DevRowsView::new(&mut self.hmr_session.lock(), &link_stage_output.module_table));
    let bundle_output = GenerateStage::new(
      &mut link_stage_output,
      ast_table,
      &self.options,
      &self.plugin_driver,
      dev_rows.as_ref(),
    )
    .generate(used_symbol_refs_builder)
    .await; // Notice we don't use `?` to break the control flow here.

    // `create_output`/`make_copy` strip symbol-table scoping from the cache for
    // performance; reinstate it here, before the fallible steps below, so the
    // cache stays whole on their `Err` paths.
    // See internal-docs/bundler-data-lifecycle/implementation.md ("Cache integrity on a failed build").
    self.merge_immutable_fields_for_cache(std::mem::take(&mut link_stage_output.symbol_db));

    // When the generate stage stops early, errors of the link stage can be left here. Only the
    // error that stopped the stage is reported.
    self.warnings.extend(std::mem::take(&mut link_stage_output.diagnostics).partition().0);

    // `link_stage_output` is dead from here on (its `symbol_db` was just taken
    // for the cache merge); free the remaining heavy fields (module_table, metas,
    // stmt_infos, ...) off the critical path.
    crate::utils::defer_drop::spawn_drop(link_stage_output);

    let mut output = match bundle_output {
      Ok(output) => output,
      Err(errors) => return Err(self.handle_render_error(errors).await),
    };
    output.hmr_generation = dev_rows.as_ref().map(DevRowsView::generation);

    // Add additional files from build plugins.
    self.file_emitter.add_additional_files(&mut output.assets, &mut self.warnings);

    self
      .plugin_driver
      .generate_bundle(&mut output.assets, is_write, &self.options, &mut self.warnings)
      .await?;

    if let Err(errors) =
      GenerateStage::validate_mangle_properties_output(&self.options, &output.assets)
    {
      return Err(self.handle_render_error(errors).await);
    }

    for asset in &output.assets {
      if is_filename_outside_output_dir(asset.filename()) {
        return Err(
          vec![BuildDiagnostic::filename_outside_output_directory(asset.filename().to_string())]
            .into(),
        );
      }
    }

    let promoted = self.take_promoted_errors(&mut output.warnings);
    if !promoted.is_empty() {
      self.warnings.append(&mut output.warnings);
      return Err(self.handle_render_error(promoted.into()).await);
    }

    Self::trace_action_output_chunk_graph_ready(&output.assets);
    Ok(output)
  }

  async fn handle_render_error(
    &mut self,
    mut errors: BatchedBuildDiagnostic,
  ) -> BatchedBuildDiagnostic {
    self.emit_warnings_of_failed_build().await;
    debug_assert!(errors.iter().all(|e| e.severity() == Severity::Error));
    if let Err(error) = self
      .plugin_driver
      .render_error(&HookRenderErrorArgs { errors: &errors, cwd: &self.options.cwd })
      .await
    {
      // Report the handler failure alongside the original rendering diagnostics.
      errors.extend(BatchedBuildDiagnostic::from(error).into_vec());
    }
    errors
  }

  fn trace_action_output_chunk_graph_ready(output: &[Output]) {
    if trace_action_enabled!() {
      // See internal-docs/devtools/implementation.md. Plugins can rename, delete,
      // or change imports in generateBundle, so the output is the graph source.
      let chunks = output
        .iter()
        .filter_map(|asset| match asset {
          Output::Chunk(chunk) => Some(action::OutputChunk {
            file_name: chunk.filename.to_string(),
            name: chunk.name.to_string(),
            bytes: chunk.code.len() as u64,
            is_entry: chunk.is_entry || chunk.is_dynamic_entry,
            facade_module_id: chunk.facade_module_id.as_ref().map(ToString::to_string),
            imports: chunk.imports.iter().map(ToString::to_string).collect(),
            dynamic_imports: chunk.dynamic_imports.iter().map(ToString::to_string).collect(),
          }),
          Output::Asset(_) => None,
        })
        .collect();
      trace_action!(action::OutputChunkGraphReady { action: "OutputChunkGraphReady", chunks });
    }
  }

  fn merge_immutable_fields_for_cache(&mut self, symbol_db: SymbolRefDb) {
    if !self.options.experimental.is_incremental_build_enabled() {
      return;
    }
    let snapshot = self.cache.get_snapshot_mut();
    for (idx, symbol_ref_db) in symbol_db.into_inner().into_iter_enumerated() {
      let Some(db_for_module) = symbol_ref_db else {
        continue;
      };
      let cache_db = snapshot.symbol_ref_db.local_db_mut(idx);
      cache_db.merge_from_build(db_for_module);
    }
  }

  fn trace_action_module_graph_ready(scan_stage_output: &NormalizedScanStageOutput) {
    if trace_action_enabled!() {
      let modules = scan_stage_output
        .module_table
        .modules
        .iter()
        .map(|m| match m {
          Module::Normal(module) => action::Module {
            id: module.id.to_string(),
            is_external: false,
            imports: Some(
              module
                .import_records
                .iter()
                .filter_map(|r| {
                  r.resolved_module.map(|module_idx| action::ModuleImport {
                    module_id: scan_stage_output.module_table[module_idx].id().to_string(),
                    kind: r.kind.to_string(),
                    module_request: r.module_request.to_string(),
                  })
                })
                .collect(),
            ),
            importers: Some(module.importers.iter().map(ToString::to_string).collect()),
          },
          Module::External(module) => action::Module {
            id: module.id.to_string(),
            is_external: true,
            imports: None,
            importers: None,
          },
        })
        .collect();
      trace_action!(action::ModuleGraphReady { action: "ModuleGraphReady", modules });
    }
  }

  fn trace_action_session_meta(&self) {
    if trace_action_enabled!() {
      trace_action!(action::SessionMeta {
        action: "SessionMeta",
        inputs: self
          .options
          .input
          .iter()
          .map(|v| action::InputItem { name: v.name.clone(), filename: v.import.clone() })
          .collect(),
        plugins: self
          .plugin_driver
          .plugins()
          .iter()
          .enumerate()
          .map(|(idx, p)| action::PluginItem {
            name: p.call_name().into_owned(),
            plugin_id: idx.try_into().unwrap(),
            is_js: p.is_js(),
          })
          .collect(),
        cwd: self.options.cwd.to_string_lossy().to_string(),
        platform: self.options.platform.to_string(),
        format: self.options.format.to_string(),
        dir: self.options.dir.clone(),
        file: self.options.file.clone(),
      });
    }
  }
}

/// Check if a filename would escape the output directory.
///
/// Rejects paths rooted in POSIX or Windows syntax and relative paths that
/// normalize outside the output directory or to the directory itself.
fn is_filename_outside_output_dir(filename: &str) -> bool {
  let bytes = filename.as_bytes();
  let starts_with_path_root = bytes.first().is_some_and(|byte| matches!(*byte, b'/' | b'\\'));
  let has_windows_drive_prefix =
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
  // Drive-relative paths can escape only on Windows; absolute drive paths are
  // rejected on every host for cross-platform consistency.
  let has_disallowed_windows_drive_prefix = has_windows_drive_prefix
    && (cfg!(windows) || bytes.get(2).is_some_and(|byte| matches!(*byte, b'/' | b'\\')));
  if starts_with_path_root || has_disallowed_windows_drive_prefix {
    return true;
  }

  let normalized = filename.normalize();

  normalized == Path::new(".")
    || normalized.starts_with(Path::new(".."))
    // Preserve the existing cross-platform guard for a leading Windows parent.
    || normalized.to_string_lossy().starts_with("..\\")
}

#[cfg(test)]
mod tests {
  use super::is_filename_outside_output_dir;

  #[test]
  fn output_filename_cannot_resolve_to_or_escape_output_directory() {
    for filename in [
      "",
      ".",
      "./",
      "foo/..",
      "foo/../",
      "foo/bar/../..",
      "..",
      "../file",
      "..\\file",
      "a/../../file",
      "/file",
      "\\file",
      "C:/file",
      "C:\\file",
      "c:\\file",
      "\\\\server\\share\\file",
      "\\\\?\\C:\\file",
    ] {
      assert!(is_filename_outside_output_dir(filename), "expected {filename:?} to be rejected");
    }

    for filename in [
      "file.js",
      "dir/file.js",
      "dir\\file.js",
      "./asset.txt",
      ".\\asset.txt",
      "foo/",
      "foo\\",
      "..file.js",
      ".hidden",
      "foo/bar/../baz.js",
    ] {
      assert!(!is_filename_outside_output_dir(filename), "expected {filename:?} to be accepted");
    }
  }

  #[cfg(windows)]
  #[test]
  fn windows_output_filename_cannot_use_drive_relative_or_backslash_traversal() {
    for filename in [".\\", "C:", "C:file", "c:file", "foo\\..", "a\\..\\..\\file"] {
      assert!(is_filename_outside_output_dir(filename), "expected {filename:?} to be rejected");
    }
  }

  #[cfg(not(windows))]
  #[test]
  fn unix_output_filename_keeps_host_native_backslash_and_colon_semantics() {
    for filename in [".\\", "C:", "C:file", "c:file", "foo\\..", "a\\..\\..\\file"] {
      assert!(!is_filename_outside_output_dir(filename), "expected {filename:?} to be accepted");
    }
  }
}
