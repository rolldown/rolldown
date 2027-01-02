use napi_derive::napi;

use rolldown_plugin::SharedTransformPluginContext;

use super::binding_plugin_context::BindingPluginContext;
use crate::types::binding_magic_string::{BindingMagicString, ConsumedBy};

#[napi]
pub struct BindingTransformPluginContext {
  inner: SharedTransformPluginContext,
}

#[napi]
impl BindingTransformPluginContext {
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
    let internal_magic_string = magic_string.take_inner(ConsumedBy::SendMagicString)?;

    Ok(self.inner.send_magic_string(internal_magic_string)?)
  }
}
