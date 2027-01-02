use super::Bundler;
use crate::SharedOptions;
use arcstr::ArcStr;
use rolldown_common::Module;
use rolldown_plugin::WatchFiles;
use std::sync::{Arc, LazyLock};
use sugar_path::SugarPath;

impl Bundler {
  pub fn options(&self) -> &SharedOptions {
    &self.bundle_factory.options
  }

  /// Clear the resolver cache so that previously-failed lookups (e.g. missing
  /// files that have since been created) are re-evaluated on the next build.
  pub fn clear_resolver_cache(&self) {
    self.bundle_factory.resolver.clear_cache();
  }

  /// Clear the transform options merged from tsconfig files so the next
  /// build picks up tsconfig edits.
  pub fn clear_transform_tsconfig_cache(&self) {
    self.bundle_factory.options.transform_options.clear_transform_tsconfig_cache();
  }

  /// Makes the watch files of later builds keep stamps, so a change made between a read and the
  /// watch can be found. See `WatchFiles::change_since_added`.
  pub fn stamp_watch_files(&mut self) {
    self.bundle_factory.plugin_driver_factory.stamp_watch_files = true;
  }

  /// See `Bundler::lost_hmr_update`.
  pub fn has_lost_hmr_update(&self) -> bool {
    self.lost_hmr_update
  }

  /// Mark that an HMR update merged changes into the graph without delivering a patch to clients,
  /// so the next task upgrades to a full build and reloads clients.
  pub fn mark_lost_hmr_update(&mut self) {
    self.lost_hmr_update = true;
  }

  /// Whether the incremental cache holds a snapshot from a completed build.
  pub fn has_snapshot(&self) -> bool {
    self.cache.has_snapshot()
  }

  /// Queue changed file paths for rescan on the next build when a follow-up rebuild is skipped
  /// after the HMR stage already rejected the scan (e.g. when a `hotUpdate` hook suppressed a
  /// changed file so the HMR stage did not scan or re-queue it).
  pub fn queue_pending_build_rescans(&mut self, changed_file_paths: &[ArcStr]) {
    let resolved_ids: Vec<_> = {
      let Some(snapshot) = self.cache.snapshot() else {
        return;
      };
      let direct = changed_file_paths.iter().filter_map(|path| {
        let normalized = path.to_slash();
        self.cache.module_idx_by_abs_path.get(&*normalized).copied()
      });
      let owners = crate::stages::scan_stage::transform_dependency_owners(
        changed_file_paths,
        self.bundle_factory.transform_dependencies(),
        snapshot,
      );
      direct
        .chain(owners)
        .filter_map(|module_idx| {
          let normal_module =
            snapshot.module_table.modules.get(module_idx).and_then(Module::as_normal)?;
          Some(normal_module.originative_resolved_id.clone())
        })
        .collect()
    };
    for resolved_id in resolved_ids {
      if self.cache.pending_rescans.iter().all(|queued| queued.id != resolved_id.id)
        && self.cache.pending_build_rescans.iter().all(|queued| queued.id != resolved_id.id)
      {
        self.cache.pending_build_rescans.push(resolved_id);
      }
    }
  }

  /// Clears the incremental cache and restores `lost_hmr_update` after a full build fails
  /// during post-build warning emission (`on_log`), so the next build retries as a full build.
  pub fn reset_cache_after_failed_full_build(&mut self, lost_hmr_update: bool) {
    std::mem::take(&mut self.cache);
    self.lost_hmr_update = lost_hmr_update;
  }

  /// See [`crate::bundle::bundle_factory::BundleFactory::module_infos`].
  pub fn module_infos(&self) -> rolldown_common::SharedModuleInfoDashMap {
    self.bundle_factory.module_infos()
  }

  /// See [`crate::bundle::bundle_factory::BundleFactory::module_side_effects_overrides`].
  pub fn module_side_effects_overrides(&self) -> rolldown_common::SharedModuleSideEffectsOverrides {
    self.bundle_factory.module_side_effects_overrides()
  }

  pub fn watch_files(&self) -> &Arc<WatchFiles> {
    static EMPTY_SET: LazyLock<Arc<WatchFiles>> = LazyLock::new(Arc::default);
    if let Some(last_bundle_handle) = &self.last_bundle_handle {
      &last_bundle_handle.plugin_driver.watch_files
    } else {
      &EMPTY_SET
    }
  }
}
