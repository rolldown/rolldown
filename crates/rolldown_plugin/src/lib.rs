mod generated;
mod plugin;
mod plugin_context;
mod plugin_driver;
mod pluginable;
mod type_aliases;
mod types;
mod utils;

pub use rolldown_common::{Log, LogWithoutPlugin};
pub use typedmap;

/// Only for usage by the rolldown's crate. Do not use this directly.
#[doc(hidden)]
pub mod __inner {
  pub use super::utils::resolve_id_check_external::resolve_id_check_external;
  pub use super::utils::resolve_id_with_plugins::{
    infer_module_def_format, resolve_id_with_plugins,
  };
  pub use crate::pluginable::{Pluginable, SharedPluginable};
}

pub use crate::{
  generated::hook_usage::HookUsage,
  plugin::{
    HookAugmentChunkHashReturn, HookHotUpdateReturn, HookInjectionOutputReturn, HookLoadReturn,
    HookNoopReturn, HookRenderBundleReturn, HookRenderChunkReturn, HookResolveFileUrlReturn,
    HookResolveIdReturn, HookTransformAstReturn, HookTransformReturn, Plugin,
  },
  plugin_context::{
    LoadPluginContext, PluginContext, SharedLoadPluginContext, SharedNativePluginContext,
    SharedTransformPluginContext, TransformPluginContext,
  },
  plugin_driver::{
    ContextLoadProgress, PluginDriver, PluginDriverFactory, RenderChunkResult, SharedPluginDriver,
  },
  pluginable::Pluginable,
  types::build_timings::BuildTimings,
  types::custom_field::CustomField,
  types::hook_addon_args::HookAddonArgs,
  types::hook_build_end_args::HookBuildEndArgs,
  types::hook_build_start_args::HookBuildStartArgs,
  types::hook_close_bundle_args::HookCloseBundleArgs,
  types::hook_filter_args::HookFilterArgs,
  types::hook_generate_bundle_args::HookGenerateBundleArgs,
  types::hook_hot_update_args::HookHotUpdateArgs,
  types::hook_load_args::HookLoadArgs,
  types::hook_load_output::HookLoadOutput,
  types::hook_render_bundle_args::{HookRenderBundleArgs, RenderBundleChunk},
  types::hook_render_chunk_args::HookRenderChunkArgs,
  types::hook_render_chunk_output::HookRenderChunkOutput,
  types::hook_render_error::HookRenderErrorArgs,
  types::hook_render_start_args::HookRenderStartArgs,
  types::hook_resolve_file_url_args::HookResolveFileUrlArgs,
  types::hook_resolve_file_url_output::HookResolveFileUrlOutput,
  types::hook_resolve_id_args::HookResolveIdArgs,
  types::hook_resolve_id_output::HookResolveIdOutput,
  types::hook_transform_args::HookTransformArgs,
  types::hook_transform_ast_args::HookTransformAstArgs,
  types::hook_transform_output::{HookTransformOutput, HookTransformOutputMap},
  types::hook_write_bundle_args::HookWriteBundleArgs,
  types::module_cache_recorder::{
    ModuleCacheRecorder, RecordedAction, RecordedEffects, SharedModuleCacheRecorder,
    TransformDependencyObserver,
  },
  types::module_meta_store::{ModuleMetaStore, SharedModuleMetaStore},
  types::plugin_context_resolve_options::PluginContextResolveOptions,
  types::plugin_hook_meta::{PluginHookMeta, PluginOrder},
  types::watch_files::{FileStamp, WatchFiles},
};

pub use rolldown_common::PluginIdx;
