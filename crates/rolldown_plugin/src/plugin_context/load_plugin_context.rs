use std::{ops::Deref, sync::Arc};

use crate::PluginContext;
use rolldown_common::{ModuleIdx, WatchPath};

#[derive(Debug)]
pub struct LoadPluginContext {
  pub inner: PluginContext,
  module_idx: ModuleIdx,
}

impl LoadPluginContext {
  pub fn new(inner: PluginContext, module_idx: ModuleIdx) -> Self {
    Self { inner, module_idx }
  }

  pub fn module_idx(&self) -> ModuleIdx {
    self.module_idx
  }

  /// Add a file or a directory as a watch dependency.
  pub fn add_watch_file(&self, file: &str) {
    // Call the parent method to add to global watch files
    self.inner.add_watch_file(file);

    // Also add to this module's transform dependencies for HMR invalidation
    if let crate::PluginContext::Native(ctx) = &self.inner {
      let dependency = WatchPath::new(file, &ctx.options.cwd);
      if let Some(recorder) = &ctx.cache_recorder {
        recorder.record(crate::RecordedAction::TransformDependency(dependency.to_string().into()));
      }
      if let Some(plugin_driver) = ctx.plugin_driver.upgrade() {
        plugin_driver.add_transform_dependency(self.module_idx, dependency);
      }
    }
  }
}

impl Deref for LoadPluginContext {
  type Target = PluginContext;

  fn deref(&self) -> &Self::Target {
    &self.inner
  }
}

pub type SharedLoadPluginContext = Arc<LoadPluginContext>;
