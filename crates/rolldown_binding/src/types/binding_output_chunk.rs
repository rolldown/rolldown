use std::sync::Arc;

use napi::{
  Either, Env, JsString,
  bindgen_prelude::{Null, ObjectFinalize, ToNapiValue, Unknown},
};
use napi_derive::napi;
use rolldown_common::BuildScope;
use rolldown_common::OutputChunk;
use rolldown_sourcemap::SourceMap;

use super::{
  binding_rendered_module::{
    BindingModulesData, module_code, module_keys, module_rendered_exports, module_rendered_length,
  },
  binding_sourcemap::BindingSourcemap,
  build_scope::{DataRef, build_finished, retained, to_unknown},
  output_external_memory::ExternalMemory,
};

#[napi(custom_finalize)]
pub struct BindingOutputChunk {
  inner: DataRef<OutputChunk>,
  pub(crate) external_memory: ExternalMemory,
}

impl BindingOutputChunk {
  /// A chunk that the build returned. The object owns it.
  pub fn new(inner: Arc<OutputChunk>) -> Self {
    let bytes = inner.code.len() + inner.map.as_ref().map_or(0, sourcemap_bytes);
    Self { inner: DataRef::Owned(inner), external_memory: ExternalMemory::new(bytes) }
  }

  /// A chunk that a hook gets. It reads the chunk until the build finishes, and also after that
  /// while the output that the build returned keeps the same chunk.
  pub fn for_hook(scope: &BuildScope, inner: &Arc<OutputChunk>) -> Self {
    Self { inner: DataRef::Weak(retained(scope, inner)), external_memory: ExternalMemory::new(0) }
  }
}

#[napi]
impl BindingOutputChunk {
  #[napi]
  pub fn get_is_entry(&self) -> napi::Result<bool> {
    self.inner.with(|chunk| chunk.is_entry)
  }

  #[napi]
  pub fn get_is_dynamic_entry(&self) -> napi::Result<bool> {
    self.inner.with(|chunk| chunk.is_dynamic_entry)
  }

  #[napi]
  pub fn get_facade_module_id(&self) -> napi::Result<Option<String>> {
    self.inner.with(|chunk| chunk.facade_module_id.as_deref().map(ToString::to_string))
  }

  #[napi(ts_return_type = "Array<string>")]
  pub fn get_module_ids<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    self.inner.with(|chunk| {
      to_unknown(env, chunk.module_ids.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
    })?
  }

  #[napi(ts_return_type = "Array<string>")]
  pub fn get_exports<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    self.inner.with(|chunk| {
      to_unknown(env, chunk.exports.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
    })?
  }

  // RenderedChunk
  #[napi]
  pub fn get_content_byte_length(&self) -> napi::Result<i64> {
    self.inner.with(|chunk| i64::try_from(chunk.code.len()).expect("allocation fits in isize"))
  }

  #[napi]
  pub fn get_file_name(&self) -> napi::Result<String> {
    self.inner.with(|chunk| chunk.filename.to_string())
  }

  /// The keys of `modules`. JS reads each module by its index in them.
  #[napi(ts_return_type = "Array<string>")]
  pub fn get_module_keys<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    self.inner.with(|chunk| module_keys(env, &chunk.modules))?
  }

  #[napi]
  pub fn get_module_code(&self, index: u32) -> napi::Result<Option<String>> {
    self.inner.with(|chunk| module_code(&chunk.modules, index))?
  }

  #[napi]
  pub fn get_module_rendered_length(&self, index: u32) -> napi::Result<u32> {
    self.inner.with(|chunk| module_rendered_length(&chunk.modules, index))?
  }

  #[napi(ts_return_type = "Array<string>")]
  pub fn get_module_rendered_exports<'env>(
    &self,
    env: &'env Env,
    index: u32,
  ) -> napi::Result<Unknown<'env>> {
    self.inner.with(|chunk| module_rendered_exports(env, &chunk.modules, index))?
  }

  #[napi(ts_return_type = "Array<string>")]
  pub fn get_imports<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    self.inner.with(|chunk| {
      to_unknown(env, chunk.imports.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
    })?
  }

  #[napi(ts_return_type = "Array<string>")]
  pub fn get_dynamic_imports<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
    self.inner.with(|chunk| {
      to_unknown(env, chunk.dynamic_imports.iter().map(AsRef::as_ref).collect::<Vec<&str>>())
    })?
  }

  // OutputChunk
  #[napi]
  pub fn get_immutable(&self) -> napi::Result<bool> {
    self.inner.with(|chunk| chunk.immutable)
  }

  #[napi]
  pub fn get_code<'env>(&self, env: &'env Env) -> napi::Result<JsString<'env>> {
    self.inner.with(|chunk| env.create_string(&chunk.code))?
  }

  /// Identity of the shared chunk data behind this object. Two `BindingOutputChunk` objects with the same
  /// identity share the same data, so a JavaScript string made from `getCode()` of one is valid for the other.
  /// The identity is the address of that data. It stays unique while the data is alive: an object
  /// that a hook gets has its build keep the data until the build finishes.
  #[napi]
  pub fn get_code_identity(&self) -> i64 {
    i64::try_from(self.inner.identity()).unwrap_or(i64::MAX)
  }

  #[napi]
  // TODO: claude code - Cannot change to Option<&str>: performs JSON serialization via to_json_string()
  pub fn get_map(&self) -> napi::Result<Option<String>> {
    self.inner.with(|chunk| chunk.map.as_ref().map(SourceMap::to_json_string))
  }

  #[napi]
  pub fn get_sourcemap_file_name(&self) -> napi::Result<Option<String>> {
    self.inner.with(|chunk| chunk.sourcemap_filename.clone())
  }

  #[napi]
  pub fn get_preliminary_file_name(&self) -> napi::Result<String> {
    self.inner.with(|chunk| chunk.preliminary_filename.clone())
  }

  #[napi]
  pub fn get_name(&self) -> napi::Result<String> {
    self.inner.with(|chunk| chunk.name.to_string())
  }
}

/// All of an output chunk as plain data, for a caller that reads every field at once. See
/// `BindingOutputChunk.takeData`.
#[napi(object, object_from_js = false, use_nullable = true)]
pub struct BindingOutputChunkData {
  pub name: String,
  pub is_entry: bool,
  pub is_dynamic_entry: bool,
  pub facade_module_id: Option<String>,
  pub module_ids: Vec<String>,
  pub exports: Vec<String>,
  pub file_name: String,
  #[napi(ts_type = "BindingModulesData")]
  pub modules: PlainChunkModules,
  pub imports: Vec<String>,
  pub dynamic_imports: Vec<String>,
  #[napi(ts_type = "string")]
  pub code: PlainChunkCode,
  pub map: Option<String>,
  pub sourcemap_file_name: Option<String>,
  pub preliminary_file_name: String,
  pub immutable: bool,
  pub content_byte_length: i64,
}

/// `code` of `BindingOutputChunkData`, copied from the chunk when it reaches JS.
pub struct PlainChunkCode(Arc<OutputChunk>);

impl ToNapiValue for PlainChunkCode {
  unsafe fn to_napi_value(
    env: napi::sys::napi_env,
    val: Self,
  ) -> napi::Result<napi::sys::napi_value> {
    unsafe { <&str>::to_napi_value(env, val.0.code.as_str()) }
  }
}

/// `modules` of `BindingOutputChunkData`, copied from the chunk when it reaches JS.
pub struct PlainChunkModules(Arc<OutputChunk>);

impl ToNapiValue for PlainChunkModules {
  unsafe fn to_napi_value(
    env: napi::sys::napi_env,
    val: Self,
  ) -> napi::Result<napi::sys::napi_value> {
    unsafe { BindingModulesData::to_napi_value(env, (&*val.0.modules).into()) }
  }
}

#[napi]
impl BindingOutputChunk {
  /// @internal Every field as plain data, for a caller that reads all of them now. This object
  /// gives up the chunk, so its memory is freed when the data has reached JS, not when the GC
  /// collects this object; a later read of this object fails.
  #[napi]
  pub fn take_data(&mut self, env: &Env) -> napi::Result<BindingOutputChunkData> {
    let inner = self.inner.release().ok_or_else(build_finished)?;
    self.external_memory.untrack(env)?;
    Ok(BindingOutputChunkData {
      name: inner.name.to_string(),
      is_entry: inner.is_entry,
      is_dynamic_entry: inner.is_dynamic_entry,
      facade_module_id: inner.facade_module_id.as_deref().map(ToString::to_string),
      module_ids: inner.module_ids.iter().map(ToString::to_string).collect(),
      exports: inner.exports.iter().map(ToString::to_string).collect(),
      file_name: inner.filename.to_string(),
      imports: inner.imports.iter().map(ToString::to_string).collect(),
      dynamic_imports: inner.dynamic_imports.iter().map(ToString::to_string).collect(),
      content_byte_length: i64::try_from(inner.code.len()).expect("allocation fits in isize"),
      map: inner.map.as_ref().map(SourceMap::to_json_string),
      sourcemap_file_name: inner.sourcemap_filename.clone(),
      preliminary_file_name: inner.preliminary_filename.clone(),
      immutable: inner.immutable,
      modules: PlainChunkModules(Arc::clone(&inner)),
      code: PlainChunkCode(inner),
    })
  }
}

/// What a `generateBundle` or `writeBundle` hook changed in an output chunk. Rust fills omitted
/// fields from the existing chunk and clears `immutable` on a rename without an explicit value.
/// See `collectChunkChange` in
/// `packages/rolldown/src/utils/transform-to-rollup-output.ts`.
#[napi_derive::napi(object, object_to_js = false)]
pub struct JsOutputChunk {
  pub filename: String,
  /// Always sent. Besides its value, it tells a chunk apart from a `JsOutputAsset`, which has no
  /// `isEntry`, when napi picks a side of `Either<JsOutputChunk, JsOutputAsset>`.
  pub is_entry: bool,
  pub immutable: Option<bool>,
  pub code: Option<String>,
  /// `null` removes the map.
  pub map: Option<Either<BindingSourcemap, Null>>,
  pub imports: Option<Vec<String>>,
  pub dynamic_imports: Option<Vec<String>>,
}

pub fn update_output_chunk(
  chunk: &mut Arc<rolldown_common::OutputChunk>,
  js_chunk: JsOutputChunk,
) -> anyhow::Result<()> {
  let map = match js_chunk.map {
    Some(Either::A(map)) => Some(Some(map.try_into()?)),
    Some(Either::B(_)) => Some(None),
    None => None,
  };
  let imports = js_chunk.imports.map(|imports| imports.into_iter().map(Into::into).collect());
  let dynamic_imports =
    js_chunk.dynamic_imports.map(|imports| imports.into_iter().map(Into::into).collect());
  let filename = js_chunk.filename.into();
  let immutable =
    js_chunk.immutable.unwrap_or_else(|| chunk.immutable && chunk.filename == filename);

  if let Some(chunk) = Arc::get_mut(chunk) {
    if let Some(code) = js_chunk.code {
      chunk.code = code;
    }
    if let Some(map) = map {
      chunk.map = map;
    }
    if let Some(imports) = imports {
      chunk.imports = imports;
    }
    if let Some(dynamic_imports) = dynamic_imports {
      chunk.dynamic_imports = dynamic_imports;
    }
    chunk.is_entry = js_chunk.is_entry; // used by nuxt
    chunk.filename = filename;
    chunk.immutable = immutable;
  } else {
    let old_chunk = Arc::as_ref(chunk);
    *chunk = Arc::new(rolldown_common::OutputChunk {
      name: old_chunk.name.clone(),
      is_entry: js_chunk.is_entry, // used by nuxt
      is_dynamic_entry: old_chunk.is_dynamic_entry,
      facade_module_id: old_chunk.facade_module_id.clone(),
      module_ids: old_chunk.module_ids.clone(),
      exports: old_chunk.exports.clone(),
      filename,
      immutable,
      modules: Arc::clone(&old_chunk.modules),
      imports: imports.unwrap_or_else(|| old_chunk.imports.clone()),
      dynamic_imports: dynamic_imports.unwrap_or_else(|| old_chunk.dynamic_imports.clone()),
      code: js_chunk.code.unwrap_or_else(|| old_chunk.code.clone()),
      map: map.unwrap_or_else(|| old_chunk.map.clone()),
      sourcemap_filename: old_chunk.sourcemap_filename.clone(),
      preliminary_filename: old_chunk.preliminary_filename.clone(),
    });
  }
  Ok(())
}

impl ObjectFinalize for BindingOutputChunk {
  fn finalize(mut self, env: Env) -> napi::Result<()> {
    self.external_memory.untrack(&env)?;
    let Self { inner: DataRef::Owned(inner), .. } = self else { return Ok(()) };
    if let Ok(chunk) = Arc::try_unwrap(inner) {
      rolldown::spawn_deferred_drop(chunk);
    } else {
      crate::memory_reclaim::notify();
    }
    Ok(())
  }
}

fn sourcemap_bytes(map: &SourceMap) -> usize {
  let contents: usize = map.get_source_contents().flatten().map(str::len).sum();
  contents + map.get_tokens().len() * size_of::<oxc_sourcemap::Token>()
}
