#[cfg(feature = "experimental")]
use super::Bundler;
#[cfg(feature = "experimental")]
use crate::{Bundle, types::bundle_output::BundleOutput};
#[cfg(feature = "experimental")]
use arcstr::ArcStr;
#[cfg(feature = "experimental")]
use rolldown_common::{BundleMode, Module, ModuleId, ModuleIdx, ScanMode};
#[cfg(feature = "experimental")]
use rolldown_error::BuildResult;
#[cfg(feature = "experimental")]
use rustc_hash::FxHashSet;
#[cfg(feature = "experimental")]
use std::{mem, sync::atomic::Ordering};
#[cfg(feature = "experimental")]
use sugar_path::SugarPath;

#[cfg(feature = "experimental")]
impl Bundler {
  pub(crate) async fn with_cached_bundle<T>(
    &mut self,
    bundle_mode: BundleMode,
    with_fn: impl AsyncFnOnce(&mut Bundle) -> BuildResult<T>,
  ) -> BuildResult<T> {
    // A failed scan never reaches `bundle_write`/`bundle_generate`, which otherwise clear this
    // cache. Load promises must not outlive the build whose native module infos they refer to.
    if let Some(invalidate_js_side_cache) = &self.options().invalidate_js_side_cache {
      invalidate_js_side_cache.call().await?;
    }
    let cache = mem::take(&mut self.cache);
    let mut bundle = self.bundle_factory.create_bundle(bundle_mode, Some(cache))?;
    // Do NOT `?` the build result here. The cache must be moved back into the
    // `Bundler` on every outcome; bailing on `Err` would drop `bundle` and leave
    // `Bundler::cache` at the `default()` (snapshot = None) that `mem::take`
    // installed above, making the next HMR cycle panic in `get_snapshot()`.
    // See internal-docs/bundler-data-lifecycle/implementation.md ("Cache integrity on a failed build").
    let ret = with_fn(&mut bundle).await;
    self.cache = mem::take(&mut bundle.cache);
    // After `with_fn`, because the watcher registers the files of a failed scan in it.
    if ret.is_err() {
      bundle.emit_warnings_of_failed_build().await;
    }
    ret
  }

  pub async fn with_cached_bundle_experimental<T>(
    &mut self,
    bundle_mode: BundleMode,
    with_fn: impl AsyncFnOnce(&mut Bundle) -> BuildResult<T>,
  ) -> BuildResult<T> {
    let result = self.with_cached_bundle(bundle_mode, with_fn).await;
    // Closing the result of a failed watch build keeps its driver.
    if let Some(handle) = &self.last_bundle_handle
      && handle.close_hooks_completed()
    {
      handle.closed.store(true, Ordering::SeqCst);
    }
    result
  }

  pub async fn incremental_write(
    &mut self,
    scan_mode: ScanMode<ArcStr>,
  ) -> BuildResult<BundleOutput> {
    self.incremental_bundle(true, scan_mode, crate::ScanWarningsMode::Keep).await
  }

  pub async fn incremental_generate(
    &mut self,
    scan_mode: ScanMode<ArcStr>,
  ) -> BuildResult<BundleOutput> {
    self.incremental_bundle(false, scan_mode, crate::ScanWarningsMode::Keep).await
  }

  pub async fn incremental_bundle_with_scan_warnings_mode(
    &mut self,
    is_write: bool,
    scan_mode: ScanMode<ArcStr>,
    scan_warnings_mode: crate::ScanWarningsMode,
  ) -> BuildResult<BundleOutput> {
    self.incremental_bundle(is_write, scan_mode, scan_warnings_mode).await
  }

  async fn incremental_bundle(
    &mut self,
    is_write: bool,
    scan_mode: ScanMode<ArcStr>,
    scan_warnings_mode: crate::ScanWarningsMode,
  ) -> BuildResult<BundleOutput> {
    // No snapshot, no graph to build on: scan fully. Deciding before the
    // `BundleMode` choice applies the `IncrementalFullBuild` reset rules to
    // the plugin driver state.
    let scan_mode = if self.cache.has_snapshot() { scan_mode } else { ScanMode::Full };
    let is_full_scan = scan_mode.is_full();
    self.forget_rendered_factories(&scan_mode);
    let marked_modules = if is_full_scan { Vec::new() } else { self.record_marked_modules() };
    let bundle_mode = match scan_mode {
      ScanMode::Full => BundleMode::IncrementalFullBuild,
      ScanMode::Partial(_) => BundleMode::IncrementalBuild,
    };
    let output = self
      .with_cached_bundle(bundle_mode, async |bundle| {
        let middle_output =
          bundle.scan_modules_with_warnings_mode(scan_mode, scan_warnings_mode).await?;
        if is_write {
          bundle.bundle_write(middle_output).await
        } else {
          bundle.bundle_generate(middle_output).await
        }
      })
      .await;
    if is_full_scan && output.is_ok() {
      // The new output has the lost edit. The task that runs this build told every client to
      // reload when the flag was set at its start; when a lazy compile set it later,
      // `BundlingTask::rebuild` marks it again. See
      // internal-docs/bundler-data-lifecycle/implementation.md.
      self.lost_hmr_update = false;
    }
    self.after_marked_modules_refetch(marked_modules);
    output
  }

  /// A full scan can change any module without a stamp, so every rendered HMR factory goes. A
  /// partial scan reads again its paths, modules owning matching transform dependencies, and both
  /// queues of earlier failures, so their factories go before it. It also fetches again the marked
  /// modules that it reaches; only the scan tells which, so `after_marked_modules_refetch` drops
  /// those after it.
  fn forget_rendered_factories(&mut self, scan_mode: &ScanMode<ArcStr>) {
    let ScanMode::Partial(paths) = scan_mode else {
      self.hmr_render_cache.clear();
      return;
    };
    let cache = &self.cache;
    let Some(snapshot) = cache.snapshot() else {
      self.hmr_render_cache.clear();
      return;
    };
    let changed = paths.iter().filter_map(|path| {
      cache
        .module_id_to_idx
        .get(&ModuleId::new(path.as_str()))
        .map(|state| state.idx())
        .or_else(|| cache.module_idx_by_abs_path.get(&*path.as_str().to_slash()).copied())
    });
    let transform_dep_owners = crate::stages::scan_stage::transform_dependency_owners(
      paths,
      self.bundle_factory.transform_dependencies(),
      snapshot,
    );
    let mut deleted_modules = FxHashSet::default();
    let mut importers_of_deleted = Vec::new();
    let changed_and_owners: Vec<ModuleIdx> = changed.chain(transform_dep_owners).collect();
    for &idx in &changed_and_owners {
      if let Some(Module::Normal(module)) = snapshot.module_table.modules.get(idx)
        && cache.is_deleted_module(&module.id)
      {
        cache.add_live_importers_of_deleted(idx, &mut deleted_modules, &mut importers_of_deleted);
      }
    }
    let failed_builds = cache.pending_build_rescans.iter().filter_map(|resolved_id| {
      cache.module_id_to_idx.get(&resolved_id.id).map(|state| state.idx())
    });
    self.hmr_render_cache.forget_rescanned(
      cache,
      changed_and_owners.into_iter().chain(importers_of_deleted).chain(failed_builds),
    );
  }

  /// Records the graph's source of each module of `ScanStageCache::fetch_when_reached`, for
  /// `after_marked_modules_refetch`. The record is by index, because a partial scan keeps the
  /// index of every module.
  fn record_marked_modules(&self) -> Vec<(ModuleIdx, ArcStr)> {
    let Some(snapshot) = self.cache.snapshot() else { return Vec::new() };
    self
      .cache
      .fetch_when_reached
      .iter()
      .filter_map(|&idx| {
        let module = snapshot.module_table.modules.get(idx)?.as_normal()?;
        Some((idx, module.ecma_view.source.clone()))
      })
      .collect()
  }

  /// A partial scan fetches again each marked module that an import reaches. The fetch moves no
  /// stamp, so:
  /// - The factory of such a module goes. A new source string counts as a fetch, even with the
  ///   same text, because the plugins can still bring a new sourcemap chain.
  /// - When the text changed, this counts a lost HMR update: a client that ran the graph's old
  ///   copy keeps it, so the dev engine reloads every client through a full build. Only a dev
  ///   rebuild scans partially.
  ///
  /// `recorded` is from `record_marked_modules` before the scan.
  /// See internal-docs/bundler-data-lifecycle/implementation.md ("Files that no entry reaches").
  fn after_marked_modules_refetch(&mut self, recorded: Vec<(ModuleIdx, ArcStr)>) {
    let Some(snapshot) = self.cache.snapshot() else { return };
    let modules = &snapshot.module_table.modules;
    let mut text_changed = false;
    let refetched = recorded
      .into_iter()
      .filter_map(|(idx, source)| {
        let module = modules.get(idx)?.as_normal()?;
        if ArcStr::ptr_eq(&module.ecma_view.source, &source) {
          return None;
        }
        text_changed |= module.ecma_view.source != source;
        Some(idx)
      })
      .collect::<Vec<_>>();
    if text_changed {
      self.lost_hmr_update = true;
    }
    self.hmr_render_cache.forget(&self.cache, refetched);
  }
}
