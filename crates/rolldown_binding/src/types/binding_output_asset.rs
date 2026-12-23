use std::sync::Arc;

use napi::bindgen_prelude::ObjectFinalize;
use napi::{
  Env,
  bindgen_prelude::{JsObjectValue, Object},
};
use napi_derive::napi;

use super::output_external_memory::ExternalMemory;
use crate::options::plugin::types::binding_asset_source::BindingAssetSource;

#[napi(custom_finalize)]
pub struct BindingOutputAsset {
  inner: Arc<rolldown_common::OutputAsset>,
  pub(crate) external_memory: ExternalMemory,
}

#[napi]
impl BindingOutputAsset {
  pub fn new(inner: Arc<rolldown_common::OutputAsset>) -> Self {
    let bytes = inner.source.as_bytes().len();
    Self { inner, external_memory: ExternalMemory::new(bytes) }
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
        // emnapi creates a `Buffer` only on hosts that have one, which workerd without
        // `nodejs_compat` and web pages do not.
        #[cfg(target_os = "emscripten")]
        let bytes = napi::bindgen_prelude::Uint8ArraySlice::copy_from(env, value)?;
        #[cfg(not(target_os = "emscripten"))]
        let bytes = napi::bindgen_prelude::BufferSlice::copy_from(env, value)?;
        source.set_named_property("inner", bytes)?;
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
    self.external_memory.untrack(&env)?;
    let Self { inner, .. } = self;
    if let Ok(asset) = Arc::try_unwrap(inner) {
      rolldown::spawn_deferred_drop(asset);
    } else {
      crate::memory_reclaim::notify();
    }
    Ok(())
  }
}
