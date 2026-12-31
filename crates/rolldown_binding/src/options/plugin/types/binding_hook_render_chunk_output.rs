use std::ptr;

use napi::{
  Either, Status, ValueType,
  bindgen_prelude::{ClassInstance, FromNapiValue, Null, TypeName, ValidateNapiValue},
  check_status, sys,
};
use string_wizard::MagicString;

use crate::types::{binding_magic_string::BindingMagicString, binding_sourcemap::BindingSourcemap};

fn invalid_code_error() -> napi::Error {
  napi::Error::new(
    Status::InvalidArg,
    "Expected `string | BindingMagicString` for `renderChunk` / `renderBundle` output `code`",
  )
}

unsafe fn validate_magic_string_instance(
  env: sys::napi_env,
  napi_val: sys::napi_value,
) -> napi::Result<()> {
  match unsafe { ClassInstance::<'_, BindingMagicString<'static>>::validate(env, napi_val) } {
    Ok(ptr) if ptr.is_null() => Ok(()),
    Ok(_) => Err(invalid_code_error()),
    Err(err) if err.status == Status::InvalidArg => Err(invalid_code_error()),
    Err(err) => Err(err),
  }
}

/// Rendered chunk code returned from JS `renderChunk` or `renderBundle`: either a plain string
/// or a native `BindingMagicString` whose contents are moved out on the JS thread during N-API
/// conversion so code and sourcemap generation run on the Tokio worker thread without allocating
/// a V8 string or retaining the native buffer until GC.
#[derive(Debug)]
pub enum BindingRenderChunkCode {
  String(String),
  MagicString(Box<MagicString<'static>>),
}

impl Default for BindingRenderChunkCode {
  fn default() -> Self {
    Self::String(String::new())
  }
}

impl TypeName for BindingRenderChunkCode {
  fn type_name() -> &'static str {
    "string | BindingMagicString"
  }

  fn value_type() -> ValueType {
    ValueType::Unknown
  }
}

impl ValidateNapiValue for BindingRenderChunkCode {
  unsafe fn validate(
    env: sys::napi_env,
    napi_val: sys::napi_value,
  ) -> napi::Result<sys::napi_value> {
    let mut value_type = 0;
    check_status!(unsafe { sys::napi_typeof(env, napi_val, &raw mut value_type) })?;
    if value_type == sys::ValueType::napi_string {
      return Ok(ptr::null_mut());
    }
    if value_type == sys::ValueType::napi_object {
      unsafe { validate_magic_string_instance(env, napi_val)? };
      return Ok(ptr::null_mut());
    }
    Err(invalid_code_error())
  }
}

impl FromNapiValue for BindingRenderChunkCode {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> napi::Result<Self> {
    let mut value_type = 0;
    check_status!(unsafe { sys::napi_typeof(env, napi_val, &raw mut value_type) })?;
    if value_type == sys::ValueType::napi_string {
      return Ok(Self::String(unsafe { String::from_napi_value(env, napi_val)? }));
    }
    if value_type != sys::ValueType::napi_object {
      return Err(invalid_code_error());
    }
    // `#[napi(object)]` field deserialization calls `from_napi_value` directly without running
    // `ValidateNapiValue::validate`, and `ClassInstance::from_napi_value` only checks the crate's
    // static type tag (`rolldown_binding@0.1.0`, no-op on WASI). Verify `napi_instanceof` against
    // this addon's constructor before unwrapping so foreign `RolldownMagicString` instances or
    // arbitrary JS objects are rejected cleanly instead of crossing addon allocators.
    unsafe { validate_magic_string_instance(env, napi_val)? };
    let mut magic_string =
      unsafe { ClassInstance::<'_, BindingMagicString<'static>>::from_napi_value(env, napi_val)? };
    Ok(Self::MagicString(Box::new(magic_string.take_inner_for_render_chunk()?)))
  }
}

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Default, Debug)]
pub struct BindingHookRenderChunkOutput {
  #[napi(ts_type = "string | BindingMagicString")]
  pub code: BindingRenderChunkCode,
  /// A sourcemap, or `null` to explicitly signal "no sourcemap" (distinct from
  /// omitting the field, which mirrors Rollup's "possibly broken" semantics).
  pub map: Option<Either<BindingSourcemap, Null>>,
}

impl BindingHookRenderChunkOutput {
  pub fn into_hook_output(
    self,
    sourcemap_enabled: bool,
  ) -> anyhow::Result<rolldown_plugin::HookRenderChunkOutput> {
    let map = match self.map {
      Some(Either::A(map)) => rolldown_plugin::HookTransformOutputMap::Sourcemap(
        TryInto::<rolldown_sourcemap::SourceMap>::try_into(map)?.into(),
      ),
      Some(Either::B(_)) => rolldown_plugin::HookTransformOutputMap::Null,
      None => rolldown_plugin::HookTransformOutputMap::Omitted,
    };
    match self.code {
      BindingRenderChunkCode::String(code) => {
        Ok(rolldown_plugin::HookRenderChunkOutput { code, map })
      }
      BindingRenderChunkCode::MagicString(magic_string) => {
        Ok(rolldown_plugin::HookRenderChunkOutput::from_magic_string(
          *magic_string,
          map,
          sourcemap_enabled,
        ))
      }
    }
  }
}
