use napi_derive::napi;

use rolldown_plugin::SharedTransformPluginContext;

use super::binding_plugin_context::BindingPluginContext;
use crate::types::binding_magic_string::BindingMagicString;

#[napi]
pub struct BindingTransformPluginContext {
  inner: SharedTransformPluginContext,
}

#[napi]
impl BindingTransformPluginContext {
  /// @internal Adds the time one call of this plugin's `transform` hook ran on the JS thread to
  /// the build's devtools data. `hook` indexes `JS_SELF_TIME_HOOKS`. The plugin wrappers call it
  /// only when devtools is enabled.
  /// See internal-docs/devtools/implementation.md, "JS thread self time".
  #[napi]
  pub fn record_js_self_time(&self, hook: u32, micros: u32) {
    self.inner.inner.record_js_self_time(hook, Some(self.inner.id().clone()), micros);
  }

  pub fn new(inner: SharedTransformPluginContext) -> Self {
    Self { inner }
  }

  #[napi]
  // TODO: should use `&str` instead. (claude code) Attempt failed due to performs JSON serialization to generate new String
  pub fn get_combined_sourcemap(&self) -> napi::Result<String> {
    Ok(self.inner.get_combined_sourcemap()?.to_json_string())
  }

  #[napi]
  pub fn inner(&self) -> BindingPluginContext {
    self.inner.inner.clone().into()
  }

  #[napi]
  pub fn add_watch_file(&self, file: String) {
    self.inner.add_watch_file(&file);
  }

  #[napi]
  pub fn send_magic_string(
    &self,
    magic_string: &mut BindingMagicString<'static>,
  ) -> napi::Result<Option<String>> {
    // This moves the contents out, leaving `magic_string` unusable from JS onwards —
    // including for a repeated send, which errors here instead of registering the
    // empty leftover as the hook's sourcemap.
    let internal_magic_string = magic_string.take_inner()?;

    Ok(self.inner.send_magic_string(internal_magic_string)?)
  }
}
