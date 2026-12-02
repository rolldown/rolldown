use std::sync::Arc;

use arcstr::ArcStr;
use napi::{
  Result,
  bindgen_prelude::{FromNapiValue, ToNapiValue, TypeName, ValidateNapiValue, ValueType},
  sys,
};

#[derive(Debug, Clone)]
pub struct BindingSharedString {
  inner: SharedStringInner,
}

impl Default for BindingSharedString {
  fn default() -> Self {
    Self::from(ArcStr::default())
  }
}

#[derive(Debug, Clone)]
enum SharedStringInner {
  ArcStr(ArcStr),
  #[expect(clippy::rc_buffer, reason = "Arc<String> lets renderChunk recover owned code")]
  String(Arc<String>),
}

impl BindingSharedString {
  fn as_str(&self) -> &str {
    match &self.inner {
      SharedStringInner::ArcStr(value) => value.as_str(),
      SharedStringInner::String(value) => value.as_str(),
    }
  }
}

impl From<ArcStr> for BindingSharedString {
  fn from(value: ArcStr) -> Self {
    Self { inner: SharedStringInner::ArcStr(value) }
  }
}

impl From<Arc<String>> for BindingSharedString {
  fn from(value: Arc<String>) -> Self {
    Self { inner: SharedStringInner::String(value) }
  }
}

impl From<BindingSharedString> for ArcStr {
  fn from(value: BindingSharedString) -> Self {
    match value.inner {
      SharedStringInner::ArcStr(value) => value,
      SharedStringInner::String(value) => Self::from(value.as_str()),
    }
  }
}

impl TypeName for BindingSharedString {
  fn type_name() -> &'static str {
    "String"
  }

  fn value_type() -> ValueType {
    ValueType::String
  }
}

impl ValidateNapiValue for BindingSharedString {}

impl FromNapiValue for BindingSharedString {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> Result<Self> {
    Ok(Self::from(ArcStr::from(unsafe { String::from_napi_value(env, napi_val)? })))
  }
}

impl ToNapiValue for &BindingSharedString {
  unsafe fn to_napi_value(env: sys::napi_env, value: Self) -> Result<sys::napi_value> {
    #[cfg(not(target_family = "wasm"))]
    if let Some(external) = unsafe { external::create(env, value) } {
      return Ok(external);
    }
    unsafe { ToNapiValue::to_napi_value(env, value.as_str()) }
  }
}

/// Passes large ASCII strings to V8 as external one-byte strings instead of copying them into the
/// JS heap. The string borrows the shared buffer, so a clone of it stays alive until V8 finalizes
/// the string.
#[cfg(not(target_family = "wasm"))]
mod external {
  use std::sync::OnceLock;

  use napi::{Env, JsStringLatin1, bindgen_prelude::ToNapiValue, sys};

  use super::BindingSharedString;

  /// Below this, copying is cheap and an external string only adds a finalizer.
  const MIN_LEN: usize = 1024;

  /// Whether the runtime has `node_api_create_external_string_latin1` (Node-API 10). Without it,
  /// napi-rs calls a stub that prints an error on every call, so this is checked once.
  fn supported(env: sys::napi_env) -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
      let mut version = 0;
      let status = unsafe { sys::napi_get_version(env, &raw mut version) };
      status == sys::Status::napi_ok && version >= 10
    })
  }

  pub(super) unsafe fn create(
    env: sys::napi_env,
    value: &BindingSharedString,
  ) -> Option<sys::napi_value> {
    let code = value.as_str();
    if code.len() < MIN_LEN || !supported(env) || !code.is_ascii() {
      return None;
    }
    let env = Env::from_raw(env);
    // ASCII is valid Latin-1, so V8 can read the UTF-8 bytes as they are. The clone keeps the
    // bytes alive until the finalizer drops it.
    let string = unsafe {
      JsStringLatin1::from_external(&env, code.as_ptr(), code.len(), value.inner.clone(), |_, _| {})
    }
    .ok()?;
    unsafe { ToNapiValue::to_napi_value(env.raw(), string) }.ok()
  }
}

impl ToNapiValue for &mut BindingSharedString {
  unsafe fn to_napi_value(env: sys::napi_env, value: Self) -> Result<sys::napi_value> {
    unsafe { ToNapiValue::to_napi_value(env, &*value) }
  }
}

impl ToNapiValue for BindingSharedString {
  unsafe fn to_napi_value(env: sys::napi_env, value: Self) -> Result<sys::napi_value> {
    unsafe { ToNapiValue::to_napi_value(env, &value) }
  }
}
