use std::{borrow::Cow, sync::Arc};

use napi::{
  Either, Env, JsString, JsValue,
  bindgen_prelude::{
    ClassInstance, JsObjectValue, Null, Object, ObjectFinalize, ToNapiValue, Unknown,
  },
};
use napi_derive::napi;
use oxc_sourcemap::{Token, TokenChunk};
use rolldown_common::{BuildScope, Modules, OutputChunk};
use rolldown_sourcemap::SourceMap;

use super::{
  binding_output_asset::BindingOutputAsset,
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
#[expect(clippy::struct_excessive_bools)]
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
  pub code: String,
  pub map: Option<BindingSourceMapData>,
  /// The map is the JSON of the asset named `sourcemapFileName`, and `map` is `null`.
  pub map_in_asset: bool,
  pub sourcemap_file_name: Option<String>,
  pub preliminary_file_name: String,
  pub immutable: bool,
  pub content_byte_length: i64,
}

/// `modules` of `BindingOutputChunkData`, converted when it reaches JS.
pub struct PlainChunkModules(Arc<Modules>);

impl ToNapiValue for PlainChunkModules {
  unsafe fn to_napi_value(
    env: napi::sys::napi_env,
    val: Self,
  ) -> napi::Result<napi::sys::napi_value> {
    unsafe { BindingModulesData::to_napi_value(env, (&*val.0).into()) }
  }
}

/// A chunk's map as `JSON.parse` reads its JSON: the same fields in the same order.
#[napi(object, object_to_js = false, object_from_js = false)]
pub struct BindingSourceMapData {
  pub version: u8,
  pub file: Option<String>,
  pub source_root: Option<String>,
  pub names: Vec<String>,
  #[napi(ts_type = "Array<string | null>")]
  pub sources: Vec<Option<String>>,
  #[napi(ts_type = "Array<string | null>")]
  pub sources_content: Option<Vec<Option<String>>>,
  pub ignore_list: Option<Vec<u32>>,
  #[napi(ts_type = "Array<string | null>")]
  pub scopes: Option<Vec<Option<String>>>,
  pub ranges: Option<Vec<String>>,
  #[napi(ts_type = "string")]
  pub mappings: PlainMappings,
  pub debug_id: Option<String>,
}

impl From<SourceMap> for BindingSourceMapData {
  fn from(map: SourceMap) -> Self {
    let parts = map.into_parts();
    let owned = |list: Vec<Option<Cow<'static, str>>>| {
      list.into_iter().map(|item| item.map(Cow::into_owned)).collect::<Vec<_>>()
    };
    Self {
      version: 3,
      file: parts.file.map(Cow::into_owned),
      source_root: parts.source_root.map(Cow::into_owned),
      names: parts.names.into_iter().map(Cow::into_owned).collect(),
      sources: owned(parts.sources),
      sources_content: parts
        .source_contents
        .iter()
        .any(Option::is_some)
        .then(|| owned(parts.source_contents)),
      ignore_list: parts.ignore_list,
      scopes: parts.scopes.map(owned),
      ranges: parts.ranges.map(|ranges| ranges.into_iter().map(Cow::into_owned).collect()),
      mappings: PlainMappings { tokens: parts.tokens, token_chunks: parts.token_chunks },
      debug_id: parts.debug_id.map(Cow::into_owned),
    }
  }
}

// Not derived: a derived object sets its optional fields last. Each field is freed in Rust once it
// has reached JS, and `mappings` is encoded after `sourcesContent` was freed.
impl ToNapiValue for BindingSourceMapData {
  unsafe fn to_napi_value(
    env: napi::sys::napi_env,
    val: Self,
  ) -> napi::Result<napi::sys::napi_value> {
    let env = Env::from_raw(env);
    let mut map = Object::new(&env)?;
    map.set_named_property("version", val.version)?;
    if let Some(file) = val.file {
      map.set_named_property("file", file)?;
    }
    if let Some(source_root) = val.source_root {
      map.set_named_property("sourceRoot", source_root)?;
    }
    map.set_named_property("names", val.names)?;
    map.set_named_property("sources", val.sources)?;
    if let Some(sources_content) = val.sources_content {
      map.set_named_property("sourcesContent", sources_content)?;
    }
    if let Some(ignore_list) = val.ignore_list {
      map.set_named_property("ignoreList", ignore_list)?;
    }
    if let Some(scopes) = val.scopes {
      map.set_named_property("scopes", scopes)?;
    }
    if let Some(ranges) = val.ranges {
      map.set_named_property("ranges", ranges)?;
    }
    map.set_named_property("mappings", val.mappings)?;
    if let Some(debug_id) = val.debug_id {
      map.set_named_property("debugId", debug_id)?;
    }
    Ok(map.raw())
  }
}

/// `mappings` of `BindingSourceMapData`, encoded when it reaches JS.
pub struct PlainMappings {
  tokens: Box<[Token]>,
  token_chunks: Option<Vec<TokenChunk>>,
}

impl ToNapiValue for PlainMappings {
  unsafe fn to_napi_value(
    env: napi::sys::napi_env,
    val: Self,
  ) -> napi::Result<napi::sys::napi_value> {
    let mappings = SourceMap::new(None, vec![], None, vec![], vec![], val.tokens, val.token_chunks)
      .to_json()
      .mappings;
    unsafe { String::to_napi_value(env, mappings) }
  }
}

#[napi]
impl BindingOutputChunk {
  /// @internal Every field as plain data, for a caller that reads all of them now. This object
  /// gives up the chunk, so its memory is freed when the data has reached JS, not when the GC
  /// collects this object; a later read of this object fails.
  ///
  /// `mapAsset` is the asset named `sourcemapFileName`. When it holds the JSON of this map, the map
  /// stays out of JS, so that JS keeps it once.
  #[napi]
  pub fn take_data(
    &mut self,
    env: &Env,
    map_asset: Option<ClassInstance<BindingOutputAsset>>,
  ) -> napi::Result<BindingOutputChunkData> {
    let inner = self.inner.release().ok_or_else(build_finished)?;
    self.external_memory.untrack(env)?;
    // After the build this object is the only owner, so `code` and `map` move to JS without a
    // copy and each is freed once converted.
    let chunk = Arc::unwrap_or_clone(inner);
    let map_in_asset =
      chunk.map_asset.as_ref().is_some_and(|link| map_asset.is_some_and(|asset| asset.owns(link)));
    Ok(BindingOutputChunkData {
      name: chunk.name.to_string(),
      is_entry: chunk.is_entry,
      is_dynamic_entry: chunk.is_dynamic_entry,
      facade_module_id: chunk.facade_module_id.as_deref().map(ToString::to_string),
      module_ids: chunk.module_ids.iter().map(ToString::to_string).collect(),
      exports: chunk.exports.iter().map(ToString::to_string).collect(),
      file_name: chunk.filename.to_string(),
      imports: chunk.imports.iter().map(ToString::to_string).collect(),
      dynamic_imports: chunk.dynamic_imports.iter().map(ToString::to_string).collect(),
      content_byte_length: i64::try_from(chunk.code.len()).expect("allocation fits in isize"),
      sourcemap_file_name: chunk.sourcemap_filename,
      preliminary_file_name: chunk.preliminary_filename,
      immutable: chunk.immutable,
      modules: PlainChunkModules(chunk.modules),
      code: chunk.code,
      map: chunk.map.filter(|_| !map_in_asset).map(BindingSourceMapData::from),
      map_in_asset,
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
      chunk.map_asset = None;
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
      map_asset: if map.is_some() { None } else { old_chunk.map_asset.clone() },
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
