use super::Bundler;
use crate::SharedOptions;
use arcstr::ArcStr;
use rolldown_utils::dashmap::FxDashSet;
use std::sync::{Arc, LazyLock};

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

  /// Whether the incremental cache has files queued for rescan by an earlier failed build.
  pub fn has_pending_build_rescans(&self) -> bool {
    !self.cache.pending_build_rescans.is_empty()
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

  pub fn watch_files(&self) -> &Arc<FxDashSet<ArcStr>> {
    static EMPTY_SET: LazyLock<Arc<FxDashSet<ArcStr>>> =
      LazyLock::new(|| Arc::new(FxDashSet::default()));
    if let Some(last_bundle_handle) = &self.last_bundle_handle {
      &last_bundle_handle.plugin_driver.watch_files
    } else {
      &EMPTY_SET
    }
  }
}
