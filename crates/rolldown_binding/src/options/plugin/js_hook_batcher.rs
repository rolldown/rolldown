//! Calls a run of consecutive JS plugins of one hook with one crossing into JS.
//!
//! Prototype for the `perf/batch-js-hooks-study` investigation. The JS side
//! (`packages/rolldown/src/plugin/batch-hooks.ts`) looks each member up by its `batchId`, calls
//! the same per-plugin function a single call would, in order, and stops at the first non-null
//! result or the first error.

use std::sync::Arc;

use napi::{
  Unknown, ValueType,
  bindgen_prelude::{FnArgs, FromNapiValue, Object},
  sys,
};
use rolldown_plugin::{
  BatchFuture, BatchMember, BatchResult, HookBatcher, HookLoadArgs, HookLoadOutput,
  HookResolveIdArgs, HookResolveIdOutput, PluginContext, SharedLoadPluginContext,
};

use super::{
  JsPlugin, JsPluginContextResolveCustomArgId,
  binding_load_context::BindingLoadPluginContext,
  binding_plugin_context::BindingPluginContext,
  types::{
    binding_hook_load_extra_args::BindingHookLoadExtraArgs,
    binding_hook_load_output::BindingHookLoadOutput,
    binding_hook_resolve_dynamic_import_extra_args::BindingHookResolveDynamicImportExtraArgs,
    binding_hook_resolve_id_extra_args::BindingHookResolveIdExtraArgs,
    binding_hook_resolve_id_output::BindingHookResolveIdOutput,
    binding_import_attributes::to_binding_import_attributes,
  },
};
use crate::types::js_callback::{MaybeAsyncJsCallback, MaybeAsyncJsCallbackExt};

/// What the JS batch function returns: `undefined` when every member returned nothing,
/// otherwise the position of the member that returned a value or threw.
pub struct BindingBatchHookResult<T> {
  pub index: u32,
  pub output: Option<T>,
  pub error: Option<napi::Error>,
}

impl<T: FromNapiValue> FromNapiValue for BindingBatchHookResult<T> {
  unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> napi::Result<Self> {
    let obj = unsafe { Object::from_napi_value(env, napi_val) }?;
    let index: u32 = obj.get("index")?.unwrap_or_default();
    let error = match obj.get::<Unknown>("error")? {
      Some(v) if !matches!(v.get_type()?, ValueType::Undefined) => {
        Some(napi::Error::from_unknown_without_coercion(v))
      }
      _ => None,
    };
    let output = if error.is_some() { None } else { obj.get::<Option<T>>("output")?.flatten() };
    Ok(Self { index, output, error })
  }
}

pub type BatchResolveIdFn = MaybeAsyncJsCallback<
  FnArgs<(Vec<u32>, Vec<BindingPluginContext>, String, Option<String>, BindingHookResolveIdExtraArgs)>,
  Option<BindingBatchHookResult<BindingHookResolveIdOutput>>,
>;

pub type BatchLoadFn = MaybeAsyncJsCallback<
  FnArgs<(Vec<u32>, Vec<BindingLoadPluginContext>, String, Option<BindingHookLoadExtraArgs>)>,
  Option<BindingBatchHookResult<BindingHookLoadOutput>>,
>;

#[derive(derive_more::Debug)]
pub struct JsHookBatcher {
  #[debug(skip)]
  pub resolve_id: Option<BatchResolveIdFn>,
  #[debug(skip)]
  pub load: Option<BatchLoadFn>,
}

fn batch_id(member_plugin: &rolldown_plugin::Pluginable) -> u32 {
  member_plugin
    .downcast_ref::<JsPlugin>()
    .and_then(|p| p.batch_id)
    .expect("only JS plugins with a batch id join a batch")
}

impl JsHookBatcher {
  async fn resolve_id_impl(
    &self,
    members: Vec<BatchMember<'_, PluginContext>>,
    args: &HookResolveIdArgs<'_>,
  ) -> BatchResult<HookResolveIdOutput> {
    let cb = self.resolve_id.as_ref().expect("resolveId batching needs the JS batch function");
    let ids = members.iter().map(|m| batch_id(m.plugin)).collect::<Vec<_>>();
    let ctxs = members.into_iter().map(|m| m.ctx.into()).collect::<Vec<BindingPluginContext>>();
    let BindingHookResolveDynamicImportExtraArgs {
      attributes,
      importer_raw_id,
      importer_attributes,
    } = args.into();
    let extra_args = BindingHookResolveIdExtraArgs {
      is_entry: args.is_entry,
      kind: args.kind.to_string(),
      custom: args
        .custom
        .get::<JsPluginContextResolveCustomArgId>(&JsPluginContextResolveCustomArgId)
        .copied(),
      attributes,
      importer_raw_id,
      importer_attributes,
    };
    let ret = cb
      .await_call(
        (ids, ctxs, args.specifier.to_string(), args.importer.map(str::to_string), extra_args)
          .into(),
      )
      .await
      // A failure of the batch function itself (not of a member) is attributed to the first one.
      .map_err(|e| (0, e.into()))?;
    let Some(ret) = ret else { return Ok(None) };
    let index = ret.index as usize;
    if let Some(err) = ret.error {
      return Err((
        index,
        anyhow::Error::from(err).context(format!(
          "resolveId hook threw an error for specifier={} importer={}",
          args.specifier,
          args.importer.unwrap_or("undefined")
        )),
      ));
    }
    match ret.output.map(TryInto::try_into).transpose() {
      Ok(Some(out)) => Ok(Some((index, out))),
      Ok(None) => Ok(None),
      Err(e) => Err((index, anyhow::Error::from(e))),
    }
  }

  async fn load_impl(
    &self,
    members: Vec<BatchMember<'_, SharedLoadPluginContext>>,
    args: &HookLoadArgs<'_>,
  ) -> BatchResult<HookLoadOutput> {
    let cb = self.load.as_ref().expect("load batching needs the JS batch function");
    let ids = members.iter().map(|m| batch_id(m.plugin)).collect::<Vec<_>>();
    let ctxs =
      members.into_iter().map(|m| BindingLoadPluginContext::new(m.ctx)).collect::<Vec<_>>();
    let extra_args = to_binding_import_attributes(args.attributes)
      .map(|attributes| BindingHookLoadExtraArgs { raw_id: args.raw_id.to_string(), attributes });
    let ret = cb
      .await_call((ids, ctxs, args.id.to_string(), extra_args).into())
      .await
      .map_err(|e| (0, e.into()))?;
    let Some(ret) = ret else { return Ok(None) };
    let index = ret.index as usize;
    if let Some(err) = ret.error {
      return Err((
        index,
        anyhow::Error::from(err).context(format!("load hook threw an error for id={}", args.id)),
      ));
    }
    match ret.output.map(TryInto::try_into).transpose() {
      Ok(Some(out)) => Ok(Some((index, out))),
      Ok(None) => Ok(None),
      Err(e) => Err((index, anyhow::Error::from(e))),
    }
  }
}

impl HookBatcher for JsHookBatcher {
  fn resolve_id<'a>(
    &'a self,
    members: Vec<BatchMember<'a, PluginContext>>,
    args: &'a HookResolveIdArgs<'a>,
  ) -> BatchFuture<'a, BatchResult<HookResolveIdOutput>> {
    Box::pin(self.resolve_id_impl(members, args))
  }

  fn load<'a>(
    &'a self,
    members: Vec<BatchMember<'a, SharedLoadPluginContext>>,
    args: &'a HookLoadArgs<'a>,
  ) -> BatchFuture<'a, BatchResult<HookLoadOutput>> {
    Box::pin(self.load_impl(members, args))
  }
}

pub type SharedJsHookBatcher = Arc<JsHookBatcher>;
