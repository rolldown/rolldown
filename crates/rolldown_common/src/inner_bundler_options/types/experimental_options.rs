#[cfg(feature = "deserialize_bundler_options")]
use schemars::JsonSchema;
#[cfg(feature = "deserialize_bundler_options")]
use serde::Deserialize;

use super::attach_debug_info::AttachDebugInfo;
use super::cache_options::CacheOptions;
use super::chunk_import_map::ChunkImportMap;
use super::chunk_modules_order::ChunkModulesOrderBy;
use super::dev_mode_options::DevModeOptions;
use super::platform::Platform;
use super::wasm_source_phase::WasmSourcePhase;

#[derive(Debug, Clone, Copy)]
#[cfg_attr(
  feature = "deserialize_bundler_options",
  derive(Deserialize, JsonSchema),
  serde(rename_all = "camelCase", deny_unknown_fields, default)
)]
pub struct ChunkOptimizationOptions {
  pub merge_common_chunks: bool,
  pub avoid_redundant_chunk_loads: bool,
}

impl Default for ChunkOptimizationOptions {
  fn default() -> Self {
    Self { merge_common_chunks: true, avoid_redundant_chunk_loads: true }
  }
}

impl ChunkOptimizationOptions {
  pub fn is_merge_common_chunks_enabled(&self) -> bool {
    self.merge_common_chunks
  }

  pub fn is_avoid_redundant_chunk_loads_enabled(&self) -> bool {
    self.avoid_redundant_chunk_loads
  }
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(
  feature = "deserialize_bundler_options",
  derive(Deserialize, JsonSchema),
  serde(untagged)
)]
pub enum ChunkOptimizationOption {
  Bool(bool),
  Options(ChunkOptimizationOptions),
}

impl ChunkOptimizationOption {
  pub fn is_merge_common_chunks_enabled(&self) -> bool {
    match self {
      Self::Bool(enabled) => *enabled,
      Self::Options(options) => options.is_merge_common_chunks_enabled(),
    }
  }

  pub fn is_avoid_redundant_chunk_loads_enabled(&self) -> bool {
    match self {
      Self::Bool(enabled) => *enabled,
      Self::Options(options) => options.is_avoid_redundant_chunk_loads_enabled(),
    }
  }
}

#[derive(Debug, Default, Clone, Copy)]
#[cfg_attr(
  feature = "deserialize_bundler_options",
  derive(Deserialize, JsonSchema),
  serde(rename_all = "camelCase", deny_unknown_fields, default)
)]
pub struct OnDemandWrappingOptions {
  /// Lower each CommonJS module that passes the hoisting predicate into plain top-level bindings,
  /// with no wrapper and no exports object. Unlike the rest of on-demand wrapping, this works
  /// without `strictExecutionOrder`. See internal-docs/commonjs-hoisting/design.md.
  pub commonjs: bool,
}

/// `true` keeps the original meaning: on-demand wrapping for ESM under `strictExecutionOrder`.
/// The object form means the same, and its fields turn on more on-demand lowerings.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(
  feature = "deserialize_bundler_options",
  derive(Deserialize, JsonSchema),
  serde(untagged)
)]
pub enum OnDemandWrappingOption {
  Bool(bool),
  Options(OnDemandWrappingOptions),
}

impl From<bool> for OnDemandWrappingOption {
  fn from(value: bool) -> Self {
    Self::Bool(value)
  }
}

impl OnDemandWrappingOption {
  pub fn is_enabled(&self) -> bool {
    match self {
      Self::Bool(enabled) => *enabled,
      Self::Options(_) => true,
    }
  }

  pub fn is_commonjs_enabled(&self) -> bool {
    match self {
      Self::Bool(_) => false,
      Self::Options(options) => options.commonjs,
    }
  }
}

#[derive(Debug, Default, Clone)]
#[cfg_attr(
  feature = "deserialize_bundler_options",
  derive(Deserialize, JsonSchema),
  serde(rename_all = "camelCase", deny_unknown_fields)
)]
pub struct ExperimentalOptions {
  pub vite_mode: Option<bool>,
  pub resolve_new_url_to_asset: Option<bool>,
  pub incremental_build: Option<bool>,
  pub dev_mode: Option<DevModeOptions>,
  pub attach_debug_info: Option<AttachDebugInfo>,
  pub chunk_import_map: Option<ChunkImportMap>,
  pub chunk_modules_order: Option<ChunkModulesOrderBy>,
  pub on_demand_wrapping: Option<OnDemandWrappingOption>,
  pub chunk_optimization: Option<ChunkOptimizationOption>,
  pub lazy_barrel: Option<bool>,
  /// Remove unused object properties, dead branches, unused call arguments, and statements
  /// without effects, with an analysis of the whole module graph before chunking.
  pub advanced_treeshaking: Option<bool>,
  pub import_attributes: Option<bool>,
  pub import_defer: Option<bool>,
  pub cache: Option<CacheOptions>,
  pub wasm_source_phase: Option<WasmSourcePhase>,
}

impl ExperimentalOptions {
  pub fn is_on_demand_wrapping_enabled(&self) -> bool {
    self.on_demand_wrapping.is_some_and(|option| option.is_enabled())
  }

  /// `onDemandWrapping: { commonjs: true }`. It does not depend on `strictExecutionOrder`.
  /// See internal-docs/commonjs-hoisting/design.md.
  pub fn is_commonjs_hoisting_enabled(&self) -> bool {
    self.on_demand_wrapping.is_some_and(|option| option.is_commonjs_enabled())
  }

  pub fn is_resolve_new_url_to_asset_enabled(&self) -> bool {
    self.resolve_new_url_to_asset.unwrap_or(false)
  }

  #[inline]
  pub fn is_incremental_build_enabled(&self) -> bool {
    self.incremental_build.unwrap_or(false)
  }

  /// The chunk import map keeps importers unchanged when a chunk they import changes, so the
  /// export names they hold must not depend on the other exports of that chunk.
  pub fn uses_stable_export_names(&self) -> bool {
    self.chunk_import_map.is_some()
  }

  pub fn is_attach_debug_info_full(&self) -> bool {
    self.attach_debug_info.is_some_and(|info| info.is_full())
  }

  pub fn is_merge_common_chunks_enabled(&self) -> bool {
    self
      .chunk_optimization
      .as_ref()
      .is_none_or(ChunkOptimizationOption::is_merge_common_chunks_enabled)
  }

  pub fn is_avoid_redundant_chunk_loads_enabled(&self) -> bool {
    self
      .chunk_optimization
      .as_ref()
      .is_none_or(ChunkOptimizationOption::is_avoid_redundant_chunk_loads_enabled)
  }

  pub fn is_lazy_barrel_enabled(&self) -> bool {
    self.lazy_barrel.unwrap_or(false)
  }

  pub fn is_advanced_treeshaking_enabled(&self) -> bool {
    self.advanced_treeshaking.unwrap_or(false)
  }

  pub fn is_import_attributes_enabled(&self) -> bool {
    self.import_attributes.unwrap_or(false)
  }

  pub fn is_import_defer_enabled(&self) -> bool {
    self.import_defer.unwrap_or(false)
  }

  pub fn wasm_source_phase(&self, platform: Platform) -> WasmSourcePhase {
    self.wasm_source_phase.unwrap_or_else(|| WasmSourcePhase::default_for_platform(platform))
  }
}
