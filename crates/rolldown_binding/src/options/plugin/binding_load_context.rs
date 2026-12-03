use napi_derive::napi;

use rolldown_plugin::SharedLoadPluginContext;

use super::binding_plugin_context::BindingPluginContext;

#[napi]
pub struct BindingLoadPluginContext {
  inner: SharedLoadPluginContext,
}

#[napi]
impl BindingLoadPluginContext {
  /// @internal Adds the time one call of this plugin's `load` hook ran on the JS thread to
  /// the build's devtools data. `hook` indexes `JS_SELF_TIME_HOOKS`. The plugin wrappers call it
  /// only when devtools is enabled.
  /// See internal-docs/devtools/implementation.md, "JS thread self time".
  #[napi]
  pub fn record_js_self_time(&self, hook: u32, micros: u32) {
    self.inner.inner.record_js_self_time(hook, None, micros);
  }

  pub fn new(inner: SharedLoadPluginContext) -> Self {
    Self { inner }
  }

  #[napi]
  pub fn inner(&self) -> BindingPluginContext {
    self.inner.inner.clone().into()
  }

  #[napi]
  pub fn add_watch_file(&self, file: String) {
    self.inner.add_watch_file(&file);
  }
}
