use std::sync::Arc;

use napi::bindgen_prelude::ObjectFinalize;
use napi::{
  Env,
  bindgen_prelude::{BufferSlice, JsObjectValue, Object},
};
use napi_derive::napi;

use crate::options::plugin::types::binding_asset_source::BindingAssetSource;

#[napi(custom_finalize)]
pub struct BindingOutputAsset {
  inner: Arc<rolldown_common::OutputAsset>,
  /// What V8 was told this object keeps alive.
  external_bytes: i64,
}

#[napi]
impl BindingOutputAsset {
  pub fn new(inner: Arc<rolldown_common::OutputAsset>) -> Self {
    Self { inner, external_bytes: 0 }
  }

  /// V8 cannot see this memory, so without this it feels no pressure to collect this object.
  #[napi(enumerable = false)]
  pub fn track_external_memory(&mut self, env: &Env) -> napi::Result<()> {
    if self.external_bytes == 0 {
      let bytes = i64::try_from(self.inner.source.as_bytes().len()).unwrap_or(i64::MAX);
      env.adjust_external_memory(bytes)?;
      self.external_bytes = bytes;
    }
    Ok(())
  }

  fn untrack_external_memory(&mut self, env: &Env) -> napi::Result<()> {
    if self.external_bytes != 0 {
      env.adjust_external_memory(-self.external_bytes)?;
      self.external_bytes = 0;
    }
    Ok(())
  }

  #[napi]
  pub fn get_content_byte_length(&self) -> i64 {
    i64::try_from(self.inner.source.as_bytes().len()).expect("allocation fits in isize")
  }

  #[napi]
  pub fn get_file_name(&self) -> &str {
    &self.inner.filename
  }

  #[napi]
  pub fn get_immutable(&self) -> bool {
    self.inner.immutable
  }

  #[napi]
  pub fn get_original_file_name(&self) -> Option<&str> {
    self.inner.original_file_names.first().map(AsRef::as_ref)
  }

  #[napi]
  pub fn get_original_file_names(&self) -> Vec<&str> {
    self.inner.original_file_names.iter().map(AsRef::as_ref).collect()
  }

  #[napi(ts_return_type = "BindingAssetSource")]
  pub fn get_source<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
    let mut source = Object::new(env)?;
    match &self.inner.source {
      rolldown_common::StrOrBytes::Str(value) => {
        source.set_named_property("inner", env.create_string(value)?)?;
      }
      rolldown_common::StrOrBytes::Bytes(value) => {
        source.set_named_property("inner", BufferSlice::copy_from(env, value)?)?;
      }
    }
    Ok(source)
  }

  #[napi]
  pub fn get_name(&self) -> Option<&str> {
    self.inner.names.first().map(AsRef::as_ref)
  }

  #[napi]
  pub fn get_names(&self) -> Vec<&str> {
    self.inner.names.iter().map(AsRef::as_ref).collect()
  }
}

#[napi_derive::napi(object, object_to_js = false)]
pub struct JsOutputAsset {
  pub names: Vec<String>,
  pub original_file_names: Vec<String>,
  pub filename: String,
  pub immutable: Option<bool>,
  pub source: BindingAssetSource,
}

impl ObjectFinalize for BindingOutputAsset {
  fn finalize(mut self, env: Env) -> napi::Result<()> {
    self.untrack_external_memory(&env)?;
    let Self { inner, .. } = self;
    if let Ok(asset) = Arc::try_unwrap(inner) {
      rolldown::spawn_deferred_drop(asset);
    } else {
      crate::memory_reclaim::notify();
    }
    Ok(())
  }
}
