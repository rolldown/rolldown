use std::sync::Mutex;

use derive_more::Debug;
use napi::{
  Either, Env,
  bindgen_prelude::{FnArgs, Uint8Array, Unknown},
};
use rolldown::ChunkingContext;
use rolldown_common::WeakChunkingContext;

use crate::{
  options::plugin::types::binding_hook_side_effects::BindingHookSideEffects,
  types::{
    binding_module_info::{
      BindingModuleInfoField, BindingModuleSideEffectsOptionFn, call_module_side_effects_option,
      module_info_field, to_binding_module_side_effects,
    },
    binding_string_or_regex::BindingStringOrRegex,
    build_scope::ModuleKeys,
    js_callback_release::UntrackedJsCallback,
  },
};

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug)]
pub struct BindingManualCodeSplittingOptions {
  pub include_dependencies_recursively: Option<bool>,
  pub min_size: Option<f64>,
  pub min_share_count: Option<u32>,
  pub groups: Option<Vec<BindingMatchGroup>>,
  pub max_size: Option<f64>,
  pub min_module_size: Option<f64>,
  pub max_module_size: Option<f64>,
  pub experimental_inline_common_chunks: Option<BindingInlineCommonChunksOptions>,
  #[debug("InternalInvalidateModuleInfoCache(...)")]
  #[napi(ts_type = "() => void")]
  pub internal_invalidate_module_info_cache: Option<UntrackedJsCallback>,
}

/// `output.codeSplitting.inlineChunks`. `exclude` entries use the same shape
/// as `BindingMatchGroup.test`, including the batched function shim.
#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug)]
pub struct BindingInlineCommonChunksOptions {
  pub max_size: Option<f64>,
  pub max_duplicated_size: Option<f64>,
  #[napi(ts_type = "Array<string | RegExp | ((ids: Array<string>) => Uint8Array)>")]
  #[debug("InlineCommonChunksExclude(...)")]
  pub exclude: Option<Vec<BindingMatchGroupTest>>,
}

/// The JS side wraps the user's per-id function in one shim per group. The result holds one byte
/// per id, and a nonzero byte captures the module. See
/// `packages/rolldown/src/utils/bindingify-output-options.ts`.
pub type BindingMatchGroupTest = Either<
  BindingStringOrRegex,
  UntrackedJsCallback<FnArgs<(/*module ids*/ Vec<String>,)>, Uint8Array>,
>;

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug)]
pub struct BindingMatchGroup {
  #[napi(
    ts_type = "string | ((ids: Array<string>, ctx: BindingChunkingContext) => Array<VoidNullable<string>>)"
  )]
  #[debug("MatchGroupName(...)")]
  pub name: Either<
    String,
    UntrackedJsCallback<FnArgs<(Vec<String>, BindingChunkingContext)>, Vec<Option<String>>>,
  >,
  #[napi(ts_type = "string | RegExp | ((ids: Array<string>) => Uint8Array)")]
  #[debug("MatchGroupTest(...)")]
  pub test: Option<BindingMatchGroupTest>,
  // pub share_count: Option<u32>,
  pub priority: Option<u32>,
  pub min_size: Option<f64>,
  pub min_share_count: Option<u32>,
  pub min_module_size: Option<f64>,
  pub max_module_size: Option<f64>,
  pub max_size: Option<f64>,
  pub entries_aware: Option<bool>,
  pub entries_aware_merge_threshold: Option<f64>,
  pub tags: Option<Vec<String>>,
  pub include_dependencies_recursively: Option<bool>,
}

/// Weak, so a context that JS has not collected yet does not keep every module of the build. It
/// works until the build finishes, as a plugin context does.
#[napi_derive::napi]
#[derive(Debug)]
pub struct BindingChunkingContext {
  inner: WeakChunkingContext,
  #[debug(skip)]
  module_keys: Mutex<ModuleKeys>,
}

impl BindingChunkingContext {
  pub fn new(inner: &ChunkingContext) -> Self {
    Self { inner: inner.downgrade(), module_keys: Mutex::default() }
  }

  fn ctx(&self) -> napi::Result<ChunkingContext> {
    self.inner.upgrade().ok_or_else(|| {
      napi::Error::new(
        napi::Status::Closing,
        "This chunking context can no longer be used because its build has finished",
      )
    })
  }
}

#[napi_derive::napi]
impl BindingChunkingContext {
  /// The key of `getModuleInfo(moduleId)` for `getModuleInfoField`, or `null` when there is no
  /// such module.
  #[napi]
  pub fn get_module_info_key(&self, module_id: String) -> napi::Result<Option<u32>> {
    Ok(self.ctx()?.get_module_info(&module_id).map(|info| {
      self
        .module_keys
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .key(info.id.as_arc_str())
    }))
  }

  /// One field of a module info, read when JS reads it. `key` is from `getModuleInfoKey`.
  #[napi(ts_return_type = "string | Array<string> | boolean | null | undefined")]
  pub fn get_module_info_field<'env>(
    &self,
    env: &'env Env,
    key: u32,
    field: BindingModuleInfoField,
  ) -> napi::Result<Unknown<'env>> {
    let ctx = self.ctx()?;
    let id =
      self.module_keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner).id(key).cloned();
    module_info_field(env, id.and_then(|id| ctx.get_module_info(&id)).as_deref(), field)
  }

  /// `getModuleInfo(moduleId)?.moduleSideEffects`, without copying the rest of the info. See
  /// `BindingPluginContext.getModuleSideEffects` for `callOption`.
  #[napi(
    ts_args_type = "moduleId: string, callOption?: (id: string, external: boolean) => boolean | undefined | null",
    ts_return_type = "boolean | 'no-treeshake' | null"
  )]
  pub fn get_module_side_effects(
    &self,
    module_id: String,
    call_option: Option<BindingModuleSideEffectsOptionFn<'_>>,
  ) -> napi::Result<Option<Either<bool, &'static str>>> {
    let side_effects =
      self.ctx()?.get_module_side_effects_or_call(&module_id, |raw_id, external| {
        call_module_side_effects_option(call_option.as_ref(), raw_id, external)
      })?;
    Ok(side_effects.map(to_binding_module_side_effects))
  }

  /// A write to `getModuleInfo(moduleId).moduleSideEffects`. `null` and `undefined` mean
  /// "not decided". See `BindingPluginContext.setModuleSideEffects` for `callOption`.
  /// A write after `buildEnd` is ignored. Returns `true` for the first one in a build, so the
  /// caller can warn.
  #[napi(
    ts_args_type = "moduleId: string, sideEffects: boolean | 'no-treeshake' | null | undefined, callOption?: (id: string, external: boolean) => boolean | undefined | null"
  )]
  pub fn set_module_side_effects(
    &self,
    module_id: String,
    side_effects: Option<BindingHookSideEffects>,
    call_option: Option<BindingModuleSideEffectsOptionFn<'_>>,
  ) -> napi::Result<bool> {
    let side_effects = side_effects.map(TryInto::try_into).transpose()?;
    let inner = self.ctx()?;
    let should_warn = inner.set_module_side_effects(&module_id, side_effects);
    if side_effects.is_none() && call_option.is_some() {
      inner.get_module_side_effects_or_call(&module_id, |raw_id, external| {
        call_module_side_effects_option(call_option.as_ref(), raw_id, external)
      })?;
    }
    Ok(should_warn)
  }
}
