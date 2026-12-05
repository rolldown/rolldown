use std::sync::Arc;

#[cfg(not(target_family = "wasm"))]
use napi::bindgen_prelude::BufferSlice;
use napi::bindgen_prelude::ObjectFinalize;
use napi::{
  Either, Env, JsValue,
  bindgen_prelude::{JsObjectValue, Object, ToNapiValue},
};
use napi_derive::napi;

use super::{output_external_memory::ExternalMemory, plain_data::PLAIN_DATA};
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
    asset_source_for_js(env, &self.inner.source)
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

fn asset_source_for_js<'env>(
  env: &'env Env,
  source: &rolldown_common::StrOrBytes,
) -> napi::Result<Object<'env>> {
  let mut object = Object::new(env)?;
  match source {
    rolldown_common::StrOrBytes::Str(value) => {
      object.set_named_property("inner", env.create_string(value)?)?;
    }
    rolldown_common::StrOrBytes::Bytes(value) => {
      #[cfg(not(target_family = "wasm"))]
      object.set_named_property("inner", BufferSlice::copy_from(env, value)?)?;
      #[cfg(target_family = "wasm")]
      object.set_named_property("inner", js_owned_buffer(env, value)?)?;
    }
  }
  Ok(object)
}

/// A `Buffer` that holds a copy of `data` in the JS heap only.
///
/// `BufferSlice::copy_from` also asks for the data pointer of the copy. emnapi answers with a
/// second copy in Wasm memory, which only a GC finalizer frees. Without that pointer,
/// `napi_create_buffer_copy` keeps no Wasm memory.
/// See internal-docs/bundler-data-lifecycle/implementation.md.
#[cfg(target_family = "wasm")]
fn js_owned_buffer<'env>(
  env: &'env Env,
  data: &[u8],
) -> napi::Result<napi::bindgen_prelude::Unknown<'env>> {
  let mut value = std::ptr::null_mut();
  napi::check_status!(
    unsafe {
      napi::sys::napi_create_buffer_copy(
        env.raw(),
        data.len(),
        data.as_ptr().cast(),
        std::ptr::null_mut(),
        &raw mut value,
      )
    },
    "Failed to copy the asset source to JS"
  )?;
  Ok(unsafe { napi::bindgen_prelude::Unknown::from_raw_unchecked(env.raw(), value) })
}

/// The getters of `BindingOutputAsset` as plain data.
#[napi(object, object_from_js = false)]
pub struct BindingOutputAssetData {
  pub file_name: String,
  pub original_file_names: Vec<String>,
  #[napi(ts_type = "BindingAssetSource")]
  pub source: PlainAssetSource,
  pub names: Vec<String>,
  pub immutable: bool,
  pub content_byte_length: i64,
}

/// The source of `BindingOutputAssetData`, made as `getSource()` makes it.
pub struct PlainAssetSource(Arc<rolldown_common::OutputAsset>);

impl ToNapiValue for PlainAssetSource {
  unsafe fn to_napi_value(
    env: napi::sys::napi_env,
    val: Self,
  ) -> napi::Result<napi::sys::napi_value> {
    Ok(asset_source_for_js(&Env::from_raw(env), &val.0.source)?.raw())
  }
}

pub fn output_asset_for_js(
  inner: Arc<rolldown_common::OutputAsset>,
) -> Either<BindingOutputAsset, BindingOutputAssetData> {
  if !PLAIN_DATA {
    return Either::A(BindingOutputAsset::new(inner));
  }
  Either::B(BindingOutputAssetData {
    file_name: inner.filename.to_string(),
    original_file_names: inner.original_file_names.clone(),
    names: inner.names.clone(),
    immutable: inner.immutable,
    content_byte_length: i64::try_from(inner.source.as_bytes().len())
      .expect("allocation fits in isize"),
    source: PlainAssetSource(inner),
  })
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
