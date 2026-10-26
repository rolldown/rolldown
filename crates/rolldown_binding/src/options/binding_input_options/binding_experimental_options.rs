use napi::bindgen_prelude::Either;

use crate::types::binding_string_or_regex::{
  BindingStringOrRegex, bindingify_string_or_regex_array,
};

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug, Default)]
pub struct BindingExperimentalOptions {
  pub vite_mode: Option<bool>,
  pub resolve_new_url_to_asset: Option<bool>,
  pub dev_mode: Option<BindingExperimentalDevModeOptions>,
  pub attach_debug_info: Option<BindingAttachDebugInfo>,
  pub chunk_modules_order: Option<BindingChunkModuleOrderBy>,
  pub chunk_import_map: Option<Either<bool, BindingChunkImportMap>>,
  pub on_demand_wrapping: Option<Either<bool, BindingOnDemandWrappingOptions>>,
  pub incremental_build: Option<bool>,
  pub chunk_optimization: Option<Either<bool, BindingChunkOptimizationOptions>>,
  pub lazy_barrel: Option<bool>,
  pub advanced_treeshaking: Option<bool>,
  pub import_attributes: Option<bool>,
  pub import_defer: Option<bool>,
  pub cache: Option<BindingExperimentalCacheOptions>,
  #[napi(ts_type = "'preserve' | 'default-import' | 'fetch' | 'fs'")]
  pub wasm_source_phase: Option<String>,
}

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug, Default)]
pub struct BindingExperimentalCacheOptions {
  pub dir: String,
  /// Milliseconds.
  pub max_age: Option<f64>,
  pub cache_key: Option<String>,
  pub build_dependencies: Option<Vec<String>>,
  #[napi(ts_type = "Array<string | RegExp>")]
  pub assume_unchanged: Option<Vec<BindingStringOrRegex>>,
  pub assume_cacheable_hooks: Option<BindingAssumeCacheableHooks>,
  /// Not a user option: the JavaScript API sets it to `this.meta.watchMode`.
  pub watch_mode: Option<bool>,
  /// Not a user option: the JavaScript API sets it to the version of the `rolldown` package.
  pub package_version: Option<String>,
}

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug, Default)]
pub struct BindingAssumeCacheableHooks {
  pub resolve_id: Option<bool>,
  pub load: Option<bool>,
  pub transform: Option<bool>,
}

impl From<BindingExperimentalCacheOptions> for rolldown_common::CacheOptions {
  fn from(value: BindingExperimentalCacheOptions) -> Self {
    Self {
      dir: value.dir,
      max_age: value.max_age,
      cache_key: value.cache_key,
      build_dependencies: value.build_dependencies,
      assume_unchanged: value.assume_unchanged.map(bindingify_string_or_regex_array),
      watch_mode: value.watch_mode,
      package_version: value.package_version,
      assume_cacheable_hooks: value.assume_cacheable_hooks.map(|hooks| {
        rolldown_common::AssumeCacheableHooks {
          resolve_id: hooks.resolve_id,
          load: hooks.load,
          transform: hooks.transform,
        }
      }),
    }
  }
}

impl TryFrom<BindingExperimentalOptions> for rolldown_common::ExperimentalOptions {
  type Error = napi::Error;

  fn try_from(value: BindingExperimentalOptions) -> Result<Self, Self::Error> {
    Ok(Self {
      vite_mode: value.vite_mode,
      resolve_new_url_to_asset: value.resolve_new_url_to_asset,
      incremental_build: value.incremental_build,
      dev_mode: value.dev_mode.map(Into::into),
      attach_debug_info: value.attach_debug_info.map(Into::into),
      chunk_modules_order: value.chunk_modules_order.map(Into::into),
      chunk_import_map: value.chunk_import_map.and_then(|v| match v {
        Either::A(v) => v.then_some(rolldown_common::ChunkImportMap::default()),
        Either::B(v) => Some(v.into()),
      }),
      on_demand_wrapping: value.on_demand_wrapping.map(|v| match v {
        Either::A(v) => rolldown_common::OnDemandWrappingOption::Bool(v),
        Either::B(v) => rolldown_common::OnDemandWrappingOption::Options(v.into()),
      }),
      chunk_optimization: value.chunk_optimization.map(|v| match v {
        Either::A(v) => rolldown_common::ChunkOptimizationOption::Bool(v),
        Either::B(v) => rolldown_common::ChunkOptimizationOption::Options(v.into()),
      }),
      lazy_barrel: value.lazy_barrel,
      advanced_treeshaking: value.advanced_treeshaking,
      import_attributes: value.import_attributes,
      import_defer: value.import_defer,
      cache: value.cache.map(Into::into),
      wasm_source_phase: value
        .wasm_source_phase
        .as_deref()
        .map(rolldown_common::WasmSourcePhase::try_from)
        .transpose()
        .map_err(napi::Error::from_reason)?,
    })
  }
}

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug, Default)]
pub struct BindingOnDemandWrappingOptions {
  pub commonjs: Option<bool>,
}

impl From<BindingOnDemandWrappingOptions> for rolldown_common::OnDemandWrappingOptions {
  fn from(value: BindingOnDemandWrappingOptions) -> Self {
    Self { commonjs: value.commonjs.unwrap_or(false) }
  }
}

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug, Default)]
pub struct BindingChunkOptimizationOptions {
  pub merge_common_chunks: Option<bool>,
  pub avoid_redundant_chunk_loads: Option<bool>,
}

impl From<BindingChunkOptimizationOptions> for rolldown_common::ChunkOptimizationOptions {
  fn from(value: BindingChunkOptimizationOptions) -> Self {
    Self {
      merge_common_chunks: value.merge_common_chunks.unwrap_or(true),
      avoid_redundant_chunk_loads: value.avoid_redundant_chunk_loads.unwrap_or(true),
    }
  }
}

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug, Default)]
pub struct BindingExperimentalDevModeOptions {
  pub implement: String,
  pub lazy: Option<bool>,
  pub hot_update: Option<bool>,
}

impl From<BindingExperimentalDevModeOptions> for rolldown_common::DevModeOptions {
  fn from(value: BindingExperimentalDevModeOptions) -> Self {
    Self { implement: Some(value.implement), lazy: value.lazy, hot_update: value.hot_update }
  }
}

#[napi_derive::napi]
#[derive(Debug)]
pub enum BindingAttachDebugInfo {
  None,
  Simple,
  Full,
}

impl From<BindingAttachDebugInfo> for rolldown_common::AttachDebugInfo {
  fn from(value: BindingAttachDebugInfo) -> Self {
    match value {
      BindingAttachDebugInfo::None => rolldown_common::AttachDebugInfo::None,
      BindingAttachDebugInfo::Simple => rolldown_common::AttachDebugInfo::Simple,
      BindingAttachDebugInfo::Full => rolldown_common::AttachDebugInfo::Full,
    }
  }
}

#[derive(Debug)]
#[napi_derive::napi]
pub enum BindingChunkModuleOrderBy {
  ModuleId,
  ExecOrder,
}

impl From<BindingChunkModuleOrderBy> for rolldown_common::ChunkModulesOrderBy {
  fn from(value: BindingChunkModuleOrderBy) -> Self {
    match value {
      BindingChunkModuleOrderBy::ModuleId => rolldown_common::ChunkModulesOrderBy::ModuleId,
      BindingChunkModuleOrderBy::ExecOrder => rolldown_common::ChunkModulesOrderBy::ExecOrder,
    }
  }
}

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug, Default)]
pub struct BindingChunkImportMap {
  pub base_url: Option<String>,
  pub file_name: Option<String>,
  pub include: Option<Vec<BindingStringOrRegex>>,
}

impl From<BindingChunkImportMap> for rolldown_common::ChunkImportMap {
  fn from(value: BindingChunkImportMap) -> Self {
    Self {
      base_url: value.base_url,
      file_name: value.file_name,
      include: value.include.map(bindingify_string_or_regex_array),
    }
  }
}
