use napi::{
  Either, Status, ValueType,
  bindgen_prelude::{FromNapiValue, Null, Reference, ValidateNapiValue},
  sys,
};
use string_wizard::MagicString;

use crate::types::{
  binding_magic_string::{BindingMagicString, ConsumedBy},
  binding_sourcemap::BindingSourcemap,
};

fn invalid_code_error() -> napi::Error {
  napi::Error::new(
    Status::InvalidArg,
    "Expected a string or a `RolldownMagicString` created by this Rolldown instance for \
     `renderChunk` / `renderBundle` output `code`",
  )
}

fn normalize_invalid_code_error(err: napi::Error) -> napi::Error {
  if err.status == Status::InvalidArg { invalid_code_error() } else { err }
}

/// Rendered chunk code returned from JS `renderChunk` or `renderBundle`: either a plain string
/// or a native `BindingMagicString` whose contents are moved out on the JS thread during N-API
/// conversion so code and sourcemap generation run off the JS thread without allocating a V8
/// string or retaining the UTF-16 mapper until GC.
#[derive(Debug)]
pub enum BindingRenderChunkCode {
  String(String),
  MagicString(Box<MagicString<'static>>),
}

impl FromNapiValue for BindingRenderChunkCode {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> napi::Result<Self> {
    match napi::type_of!(env, napi_val)? {
      ValueType::String => unsafe { String::from_napi_value(env, napi_val) }.map(Self::String),
      ValueType::Object => {
        // Verify both this env's constructor (`napi_instanceof`) and this addon image's
        // `REFERENCE_MAP` entry (`Reference::from_napi_value`) before touching native memory,
        // rejecting arbitrary objects, prototype-spoofed objects, and foreign `.node` instances.
        let mut magic_string = unsafe {
          <&BindingMagicString<'static>>::validate(env, napi_val)
            .and_then(|_| Reference::<BindingMagicString<'static>>::from_napi_value(env, napi_val))
        }
        .map_err(normalize_invalid_code_error)?;
        // `Reference::deref_mut` bypasses `napi`'s `NATIVE_BORROWS` table, so acquire an
        // exclusive borrow guard first to prevent re-entrant `&mut` aliasing.
        let mut raw = std::ptr::null_mut();
        napi::check_status!(unsafe { sys::napi_unwrap(env, napi_val, &raw mut raw) })?;
        let _borrow = napi::bindgen_prelude::acquire_native_borrow_with_env(
          env,
          raw.cast::<BindingMagicString<'static>>(),
          true,
        )?;
        Ok(Self::MagicString(Box::new(magic_string.take_inner(ConsumedBy::RenderChunk)?)))
      }
      _ => Err(invalid_code_error()),
    }
  }
}

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug)]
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
    Ok(match self.code {
      BindingRenderChunkCode::String(code) => rolldown_plugin::HookRenderChunkOutput { code, map },
      BindingRenderChunkCode::MagicString(magic_string) => {
        rolldown_plugin::HookRenderChunkOutput::from_magic_string(
          *magic_string,
          map,
          sourcemap_enabled,
        )
      }
    })
  }
}
