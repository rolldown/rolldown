use std::sync::{Arc, Weak};

use napi::bindgen_prelude::ObjectFinalize;
use napi::{
  Env, JsValue,
  bindgen_prelude::{BufferSlice, JsObjectValue, Object, ToNapiValue, Unknown},
};
use napi_derive::napi;
use rolldown_common::{BuildScope, OutputAsset};

use super::{
  build_scope::{DataRef, build_finished, retained, to_unknown},
  output_external_memory::ExternalMemory,
};
use crate::options::plugin::types::binding_asset_source::BindingAssetSource;

#[napi(custom_finalize)]
pub struct BindingOutputAsset {
  inner: DataRef<OutputAsset>,
  pub(crate) external_memory: ExternalMemory,
}

impl BindingOutputAsset {
  /// An asset that the build returned. The object owns it.
  pub fn new(inner: Arc<OutputAsset>) -> Self {
    let bytes = inner.source.as_bytes().len();
    Self { inner: DataRef::Owned(inner), external_memory: ExternalMemory::new(bytes) }
  }

  /// An asset that a hook gets. It reads the asset until the build finishes, and also after that
  /// while the output that the build returned keeps the same asset.
  pub fn for_hook(scope: &BuildScope, inner: &Arc<OutputAsset>) -> Self {
    Self { inner: DataRef::Weak(retained(scope, inner)), external_memory: ExternalMemory::new(0) }
  }

  /// Whether this object owns `asset`.
  pub fn owns(&self, asset: &Weak<OutputAsset>) -> bool {
    matches!(&self.inner, DataRef::Owned(inner) if std::ptr::eq(Arc::as_ptr(inner), asset.as_ptr()))
  }
}

#[napi]
impl BindingOutputAsset {
  #[napi]
  pub fn get_content_byte_length(&self) -> napi::Result<i64> {
    self
      .inner
      .with(|asset| i64::try_from(asset.source.as_bytes().len()).expect("allocation fits in isize"))
  }

  #[napi]
  pub fn get_file_name(&self) -> napi::Result<String> {
    self.inner.with(|asset| asset.filename.to_string())
  }

  #[napi]
  pub fn get_immutable(&self) -> napi::Result<bool> {
    self.inner.with(|asset| asset.immutable)
  }

  #[napi]
  pub fn get_original_file_name(&self) -> napi::Result<Option<String>> {
    self.inner.with(|asset| asset.original_file_names.first().cloned())
  }

  #[napi(ts_return_type = "Array<string>")]
  pub fn get_original_file_names<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    self.inner.with(|asset| {
      to_unknown(env, asset.original_file_names.iter().map(String::as_str).collect::<Vec<_>>())
    })?
  }

  #[napi(ts_return_type = "BindingAssetSource")]
  pub fn get_source<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
    self.inner.with(|asset| asset_source_for_js(env, &asset.source))?
  }

  #[napi]
  pub fn get_name(&self) -> napi::Result<Option<String>> {
    self.inner.with(|asset| asset.names.first().cloned())
  }

  #[napi(ts_return_type = "Array<string>")]
  pub fn get_names<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    self
      .inner
      .with(|asset| to_unknown(env, asset.names.iter().map(String::as_str).collect::<Vec<_>>()))?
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
      object.set_named_property("inner", BufferSlice::copy_from(env, value)?)?;
    }
  }
  Ok(object)
}

/// All of an output asset as plain data. See `BindingOutputChunk.takeData`.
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
pub struct PlainAssetSource(Arc<OutputAsset>);

impl ToNapiValue for PlainAssetSource {
  unsafe fn to_napi_value(
    env: napi::sys::napi_env,
    val: Self,
  ) -> napi::Result<napi::sys::napi_value> {
    Ok(asset_source_for_js(&Env::from_raw(env), &val.0.source)?.raw())
  }
}

#[napi]
impl BindingOutputAsset {
  /// @internal Every field as plain data. See `BindingOutputChunk.takeData`.
  #[napi]
  pub fn take_data(&mut self, env: &Env) -> napi::Result<BindingOutputAssetData> {
    let inner = self.inner.release().ok_or_else(build_finished)?;
    self.external_memory.untrack(env)?;
    Ok(BindingOutputAssetData {
      file_name: inner.filename.to_string(),
      original_file_names: inner.original_file_names.clone(),
      names: inner.names.clone(),
      immutable: inner.immutable,
      content_byte_length: i64::try_from(inner.source.as_bytes().len())
        .expect("allocation fits in isize"),
      source: PlainAssetSource(inner),
    })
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
    let Self { inner: DataRef::Owned(inner), .. } = self else { return Ok(()) };
    if let Ok(asset) = Arc::try_unwrap(inner) {
      rolldown::spawn_deferred_drop(asset);
    } else {
      crate::memory_reclaim::notify();
    }
    Ok(())
  }
}
