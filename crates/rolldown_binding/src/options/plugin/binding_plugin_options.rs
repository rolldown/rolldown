use napi::bindgen_prelude::{Either, FnArgs};
use rolldown_utils::filter_expression::{self, FilterExprKind};
use std::fmt::Debug;

use crate::types::{
  binding_module_info::BindingModuleInfo,
  binding_normalized_options::BindingNormalizedOptions,
  binding_outputs::{BindingOutputs, JsChangedOutputs},
  binding_rendered_chunk::BindingRenderedChunk,
  error::{BindingError, BindingResult},
  js_callback::MaybeAsyncJsCallback,
};

use super::{
  binding_builtin_plugin::BindingBuiltinPlugin,
  binding_load_context::BindingLoadPluginContext,
  binding_plugin_context::BindingPluginContext,
  binding_plugin_hook_meta::BindingPluginHookMeta,
  binding_transform_context::BindingTransformPluginContext,
  types::{
    binding_filter_expression::normalized_tokens,
    binding_hook_filter::BindingHookFilter,
    binding_hook_load_extra_args::BindingHookLoadExtraArgs,
    binding_hook_load_output::BindingHookLoadOutput,
    binding_hook_render_chunk_output::BindingHookRenderChunkOutput,
    binding_hook_resolve_dynamic_import_extra_args::BindingHookResolveDynamicImportExtraArgs,
    binding_hook_resolve_file_url_args::BindingHookResolveFileUrlArgs,
    binding_hook_resolve_id_extra_args::BindingHookResolveIdExtraArgs,
    binding_hook_resolve_id_output::BindingHookResolveIdOutput,
    binding_hook_transform_output::BindingHookTransformOutput,
    binding_hot_update_args::BindingHotUpdateArgs,
    binding_plugin_transform_extra_args::BindingTransformHookExtraArgs,
    binding_render_bundle::{BindingRenderBundleChunk, BindingRenderBundleEdit},
    binding_render_chunk_meta_chunks::BindingRenderedChunkMeta,
    binding_shared_string::BindingSharedString,
  },
};

pub type BindingPluginOrBuiltinPlugin<'env> =
  Either<BindingPluginOptions, BindingBuiltinPlugin<'env>>;

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Default)]
pub struct BindingPluginOptions {
  pub name: String,
  pub hook_usage: u32,
  #[napi(
    ts_type = "(ctx: BindingPluginContext, opts: BindingNormalizedOptions) => MaybePromise<VoidNullable>"
  )]
  pub build_start:
    Option<MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, BindingNormalizedOptions)>>>,
  pub build_start_meta: Option<BindingPluginHookMeta>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, specifier: string, importer: Nullable<string>, options: BindingHookResolveIdExtraArgs) => MaybePromise<VoidNullable<BindingHookResolveIdOutput>>"
  )]
  pub resolve_id: Option<
    MaybeAsyncJsCallback<
      FnArgs<(BindingPluginContext, String, Option<String>, BindingHookResolveIdExtraArgs)>,
      Option<BindingHookResolveIdOutput>,
    >,
  >,
  pub resolve_id_meta: Option<BindingPluginHookMeta>,
  pub resolve_id_filter: Option<BindingHookFilter>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, specifier: string, importer: Nullable<string>, options: BindingHookResolveDynamicImportExtraArgs) => MaybePromise<VoidNullable<BindingHookResolveIdOutput>>"
  )]
  pub resolve_dynamic_import: Option<
    MaybeAsyncJsCallback<
      FnArgs<(
        BindingPluginContext,
        String,
        Option<String>,
        BindingHookResolveDynamicImportExtraArgs,
      )>,
      Option<BindingHookResolveIdOutput>,
    >,
  >,
  pub resolve_dynamic_import_meta: Option<BindingPluginHookMeta>,

  #[napi(
    ts_type = "(ctx: BindingLoadPluginContext, id: string, options: Nullable<BindingHookLoadExtraArgs>) => MaybePromise<VoidNullable<BindingHookLoadOutput>>"
  )]
  pub load: Option<
    MaybeAsyncJsCallback<
      FnArgs<(BindingLoadPluginContext, String, Option<BindingHookLoadExtraArgs>)>,
      Option<BindingHookLoadOutput>,
    >,
  >,
  pub load_meta: Option<BindingPluginHookMeta>,
  pub load_filter: Option<BindingHookFilter>,

  #[napi(
    ts_type = "(ctx:  BindingTransformPluginContext, id: string, code: string, module_type: BindingTransformHookExtraArgs) => MaybePromise<VoidNullable<BindingHookTransformOutput>>"
  )]
  pub transform: Option<
    MaybeAsyncJsCallback<
      FnArgs<(
        BindingTransformPluginContext,
        BindingSharedString,
        String,
        BindingTransformHookExtraArgs,
      )>,
      Option<BindingHookTransformOutput>,
    >,
  >,
  pub transform_meta: Option<BindingPluginHookMeta>,
  pub transform_filter: Option<BindingHookFilter>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, module: BindingModuleInfo) => MaybePromise<VoidNullable>"
  )]
  pub module_parsed:
    Option<MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, BindingModuleInfo)>>>,
  pub module_parsed_meta: Option<BindingPluginHookMeta>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, error?: BindingError[]) => MaybePromise<VoidNullable>"
  )]
  pub build_end:
    Option<MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, Option<Vec<BindingError>>)>>>,
  pub build_end_meta: Option<BindingPluginHookMeta>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, code: string, chunk: BindingRenderedChunk, opts: BindingNormalizedOptions, meta: BindingRenderedChunkMeta) => MaybePromise<VoidNullable<BindingHookRenderChunkOutput>>"
  )]
  pub render_chunk: Option<
    MaybeAsyncJsCallback<
      FnArgs<(
        BindingPluginContext,
        BindingSharedString,
        BindingRenderedChunk,
        BindingNormalizedOptions,
        BindingRenderedChunkMeta,
      )>,
      Option<BindingHookRenderChunkOutput>,
    >,
  >,
  pub render_chunk_meta: Option<BindingPluginHookMeta>,
  pub render_chunk_filter: Option<BindingHookFilter>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, opts: BindingNormalizedOptions, chunks: BindingRenderBundleChunk[]) => MaybePromise<VoidNullable<BindingRenderBundleEdit[]>>"
  )]
  pub render_bundle: Option<
    MaybeAsyncJsCallback<
      FnArgs<(BindingPluginContext, BindingNormalizedOptions, Vec<BindingRenderBundleChunk>)>,
      Option<Vec<BindingRenderBundleEdit>>,
    >,
  >,
  pub render_bundle_meta: Option<BindingPluginHookMeta>,
  pub render_bundle_filter: Option<BindingHookFilter>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, chunk: BindingRenderedChunk) => MaybePromise<void | string>"
  )]
  pub augment_chunk_hash: Option<
    MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, BindingRenderedChunk)>, Option<String>>,
  >,
  pub augment_chunk_hash_meta: Option<BindingPluginHookMeta>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, args: BindingHookResolveFileUrlArgs) => MaybePromise<void | string | null>"
  )]
  pub resolve_file_url: Option<
    MaybeAsyncJsCallback<
      FnArgs<(BindingPluginContext, BindingHookResolveFileUrlArgs)>,
      Option<String>,
    >,
  >,
  pub resolve_file_url_meta: Option<BindingPluginHookMeta>,

  #[napi(ts_type = "(ctx: BindingPluginContext, opts: BindingNormalizedOptions) => void")]
  pub render_start:
    Option<MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, BindingNormalizedOptions)>>>,
  pub render_start_meta: Option<BindingPluginHookMeta>,

  #[napi(ts_type = "(ctx: BindingPluginContext, error: BindingError[]) => void")]
  pub render_error: Option<MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, Vec<BindingError>)>>>,
  pub render_error_meta: Option<BindingPluginHookMeta>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, bundle: BindingResult<BindingOutputs>, isWrite: boolean, opts: BindingNormalizedOptions) => MaybePromise<VoidNullable<JsChangedOutputs>>"
  )]
  pub generate_bundle: Option<
    MaybeAsyncJsCallback<
      FnArgs<(BindingPluginContext, BindingResult<BindingOutputs>, bool, BindingNormalizedOptions)>,
      JsChangedOutputs,
    >,
  >,
  pub generate_bundle_meta: Option<BindingPluginHookMeta>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, bundle: BindingResult<BindingOutputs>, opts: BindingNormalizedOptions) => MaybePromise<VoidNullable<JsChangedOutputs>>"
  )]
  pub write_bundle: Option<
    MaybeAsyncJsCallback<
      FnArgs<(BindingPluginContext, BindingResult<BindingOutputs>, BindingNormalizedOptions)>,
      JsChangedOutputs,
    >,
  >,
  pub write_bundle_meta: Option<BindingPluginHookMeta>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, error?: BindingError[]) => MaybePromise<VoidNullable>"
  )]
  pub close_bundle:
    Option<MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, Option<Vec<BindingError>>)>>>,
  pub close_bundle_meta: Option<BindingPluginHookMeta>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, path: string, event: string) => MaybePromise<VoidNullable>"
  )]
  pub watch_change: Option<MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, String, String)>>>,
  pub watch_change_meta: Option<BindingPluginHookMeta>,

  #[napi(
    ts_type = "(ctx: BindingPluginContext, args: BindingHotUpdateArgs) => MaybePromise<VoidNullable<Array<string>>>"
  )]
  pub hot_update: Option<
    MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, BindingHotUpdateArgs)>, Option<Vec<String>>>,
  >,
  pub hot_update_meta: Option<BindingPluginHookMeta>,

  #[napi(ts_type = "(ctx: BindingPluginContext) => MaybePromise<VoidNullable>")]
  pub close_watcher: Option<MaybeAsyncJsCallback<FnArgs<(BindingPluginContext,)>>>,
  pub close_watcher_meta: Option<BindingPluginHookMeta>,

  #[napi(ts_type = "(ctx: BindingPluginContext, chunk: BindingRenderedChunk) => void")]
  pub banner: Option<
    MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, BindingRenderedChunk)>, Option<String>>,
  >,
  pub banner_meta: Option<BindingPluginHookMeta>,

  #[napi(ts_type = "(ctx: BindingPluginContext, chunk: BindingRenderedChunk) => void")]
  pub footer: Option<
    MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, BindingRenderedChunk)>, Option<String>>,
  >,
  pub footer_meta: Option<BindingPluginHookMeta>,

  #[napi(ts_type = "(ctx: BindingPluginContext, chunk: BindingRenderedChunk) => void")]
  pub intro: Option<
    MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, BindingRenderedChunk)>, Option<String>>,
  >,
  pub intro_meta: Option<BindingPluginHookMeta>,

  #[napi(ts_type = "(ctx: BindingPluginContext, chunk: BindingRenderedChunk) => void")]
  pub outro: Option<
    MaybeAsyncJsCallback<FnArgs<(BindingPluginContext, BindingRenderedChunk)>, Option<String>>,
  >,
  pub outro_meta: Option<BindingPluginHookMeta>,
}

impl Debug for BindingPluginOptions {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("BindingPluginOptions").field("name", &self.name).finish_non_exhaustive()
  }
}

#[derive(Default, Debug)]
pub struct FilterExprCache {
  pub resolve_id: Option<Vec<FilterExprKind>>,
  pub load: Option<Vec<FilterExprKind>>,
  pub transform: Option<Vec<FilterExprKind>>,
  pub render_chunk: Option<Vec<FilterExprKind>>,
  pub render_bundle: Option<Vec<FilterExprKind>>,
}
impl BindingPluginOptions {
  pub fn pre_compile_filter_expr(&self) -> napi::Result<FilterExprCache> {
    let plugin_name = &self.name;
    let make_err = |err: anyhow::Error| {
      napi::Error::new(
        napi::Status::InvalidArg,
        format!("Invalid filter expression in plugin '{plugin_name}': {err}"),
      )
    };
    let compile = |tokenss: &[Vec<_>]| -> napi::Result<Vec<FilterExprKind>> {
      tokenss
        .iter()
        .cloned()
        .map(|tokens| {
          let normalized = normalized_tokens(tokens).map_err(make_err)?;
          filter_expression::parse(normalized).map_err(make_err)
        })
        .collect()
    };

    let mut cache = FilterExprCache::default();
    if let Some(tokenss) = self.resolve_id_filter.as_ref().and_then(|item| item.value.as_ref()) {
      cache.resolve_id = Some(compile(tokenss)?);
    }

    if let Some(filter) = self.load_filter.as_ref().and_then(|item| item.value.as_ref()) {
      cache.load = Some(compile(filter)?);
    }

    if let Some(filter) = self.transform_filter.as_ref().and_then(|item| item.value.as_ref()) {
      cache.transform = Some(compile(filter)?);
    }

    if let Some(filter) = self.render_chunk_filter.as_ref().and_then(|item| item.value.as_ref()) {
      cache.render_chunk = Some(compile(filter)?);
    }

    if let Some(filter) = self.render_bundle_filter.as_ref().and_then(|item| item.value.as_ref()) {
      cache.render_bundle = Some(compile(filter)?);
    }

    Ok(cache)
  }
}
