use std::sync::{Arc, Weak};

use itertools::Itertools;
use napi::{
  Env, Status,
  bindgen_prelude::{PromiseRaw, ToNapiValue, Unknown},
};
use napi_derive::napi;
use parking_lot::Mutex;
use sugar_path::SugarPath;

use rolldown_common::ModuleIdx;
use rolldown_plugin::__inner::infer_module_def_format;
use rolldown_plugin::{
  NativePluginContextImpl, PluginContext, SharedNativePluginContext, WeakPluginContext,
};

use super::types::{
  binding_emitted_asset::BindingEmittedAsset,
  binding_emitted_chunk::BindingEmittedChunk,
  binding_emitted_prebuilt_chunk::BindingEmittedPrebuiltChunk,
  binding_hook_side_effects::BindingHookSideEffects,
  binding_import_attributes::{
    BindingImportAttributes, from_binding_import_attributes, to_binding_import_attributes,
  },
  binding_module_meta_entry::BindingModuleMetaEntry,
  binding_plugin_context_load_options::BindingPluginContextLoadOptions,
  binding_plugin_context_resolve_options::BindingPluginContextResolveOptions,
  binding_resolved_external::BindingResolvedExternal,
};

use crate::types::build_scope::BuildScope;
use crate::{
  types::{
    binding_log_level::BindingLogLevel,
    binding_module_info::{
      BindingModuleInfoField, BindingModuleSideEffectsOptionFn, call_module_side_effects_option,
      module_info_field, to_binding_module_side_effects,
    },
  },
  utils::{napi_error, spawn_boxed_future},
};

const BUILD_FINISHED_ERROR: &str =
  "This plugin context can no longer be used because its build has finished";

#[napi]
pub struct BindingPluginContext {
  // Weak, so a context that JS has not collected yet does not keep a finished build alive.
  inner: WeakPluginContext,
  /// The slot of the plugin, when this is the context that the plugin driver keeps for it.
  slot: Option<Arc<SharedContextSlot>>,
}

impl BindingPluginContext {
  pub(crate) fn ctx(&self) -> napi::Result<SharedNativePluginContext> {
    self.inner.upgrade().ok_or_else(|| napi::Error::new(Status::Closing, BUILD_FINISHED_ERROR))
  }
}

/// The context of a plugin's build that JS has, so each hook call of the build passes `null`
/// instead of a new context object. One per JS plugin.
#[derive(Debug, Default)]
pub struct SharedContextSlot(Mutex<Weak<NativePluginContextImpl>>);

/// The context argument of a JS hook: the context object, or `null` when JS has it already.
pub struct JsHookContext {
  ctx: PluginContext,
  slot: Arc<SharedContextSlot>,
}

impl JsHookContext {
  pub fn new(ctx: &PluginContext, slot: &Arc<SharedContextSlot>) -> Self {
    Self { ctx: ctx.clone(), slot: Arc::clone(slot) }
  }
}

impl ToNapiValue for JsHookContext {
  unsafe fn to_napi_value(
    env: napi::sys::napi_env,
    val: Self,
  ) -> napi::Result<napi::sys::napi_value> {
    let PluginContext::Native(ctx) = val.ctx else {
      unreachable!("Js plugins don't have PluginContext::Napi")
    };
    let shared = !ctx.is_fork();
    // The slot's `Weak` keeps the allocation, so no other context can have this address.
    if shared && std::ptr::eq(val.slot.0.lock().as_ptr(), Arc::as_ptr(&ctx)) {
      return unsafe {
        napi::bindgen_prelude::Null::to_napi_value(env, napi::bindgen_prelude::Null)
      };
    }
    let context = BindingPluginContext { inner: ctx.downgrade(), slot: shared.then_some(val.slot) };
    unsafe { BindingPluginContext::to_napi_value(env, context) }
  }
}

#[napi]
impl BindingPluginContext {
  /// @internal JS keeps this context for the later hook calls of its plugin in this build, which
  /// then pass `null`. Returns `false` for a context of one hook call, which JS must not keep.
  #[napi]
  pub fn ack(&self) -> bool {
    let Some(slot) = &self.slot else { return false };
    let Some(ctx) = self.inner.upgrade() else { return false };
    *slot.0.lock() = Arc::downgrade(&ctx);
    true
  }

  /// The module task of this hook call gets no saved result in the persistent cache. The
  /// JavaScript side calls it for what Rust cannot see, such as a hook that returns `meta`.
  #[napi]
  pub fn mark_not_cacheable(&self, reason: String) {
    if let Some(inner) = self.inner.upgrade() {
      inner.mark_not_cacheable(|| reason);
    }
  }

  /// Records a log that a JavaScript plugin sent to `onLog` during this hook call, so the
  /// persistent cache can send it again when it reuses the result. `log` is its JSON.
  #[napi]
  pub fn record_log(&self, level: BindingLogLevel, log: String) {
    if let Some(inner) = self.inner.upgrade() {
      inner.record_js_log(level.into(), log);
    }
  }

  /// @internal Whether the persistent cache records this hook call, and its module task can
  /// still get a saved result.
  #[napi]
  pub fn is_cache_recording(&self) -> bool {
    self.inner.upgrade().is_some_and(|inner| inner.is_cache_recording())
  }

  /// @internal The module of the task that this hook call belongs to, when the persistent cache
  /// records the call.
  #[napi]
  pub fn cache_module_id(&self) -> Option<String> {
    self.inner.upgrade()?.cache_module_id().map(ToString::to_string)
  }

  /// @internal Records the `meta` that a `load` or `transform` hook returned, so the persistent
  /// cache can give it back when it reuses the result.
  #[napi]
  pub fn record_module_meta(&self, entries: Vec<BindingModuleMetaEntry>) {
    if let Some(inner) = self.inner.upgrade() {
      inner.record_js_module_meta(entries.into_iter().map(Into::into).collect());
    }
  }

  #[napi(
    ts_args_type = "rawId: string, attributes: Record<string, string>, sideEffects: boolean | 'no-treeshake' | undefined, resolveDependencies: boolean, options?: BindingPluginContextLoadOptions",
    ts_return_type = "Promise<void>"
  )]
  pub fn load<'env>(
    &self,
    env: &'env Env,
    raw_id: String,
    attributes: BindingImportAttributes,
    side_effects: Option<BindingHookSideEffects>,
    resolve_dependencies: bool,
    options: Option<BindingPluginContextLoadOptions>,
  ) -> napi::Result<PromiseRaw<'env, ()>> {
    let BindingPluginContextLoadOptions { package_json_path, module_options_receipt } =
      options.unwrap_or_default();
    let inner = self.ctx()?;
    spawn_boxed_future(env, async move {
      let package_json = package_json_path
        .as_ref()
        .map(|p| inner.try_get_package_json_or_create(p.as_path()))
        .transpose()?;
      let module_def_format = infer_module_def_format(&raw_id, package_json.as_ref());
      inner
        .load(
          &raw_id,
          from_binding_import_attributes(attributes),
          side_effects.map(TryInto::try_into).transpose()?,
          module_def_format,
          resolve_dependencies,
          module_options_receipt,
        )
        .await
        .map_err(|program_err| napi_error::load_error(&raw_id, program_err))
    })
  }

  #[napi(ts_return_type = "Promise<BindingPluginContextResolvedId | null>")]
  pub fn resolve<'env>(
    &self,
    env: &'env Env,
    specifier: String,
    importer: Option<String>,
    extra_options: Option<BindingPluginContextResolveOptions>,
  ) -> napi::Result<PromiseRaw<'env, Option<BindingPluginContextResolvedId>>> {
    let inner = self.ctx()?;
    spawn_boxed_future(env, async move {
      let ret = inner
        .resolve(
          &specifier,
          importer.as_deref(),
          extra_options.map(TryInto::try_into).transpose().map_err(napi::Error::from_reason)?,
        )
        .await
        .map_err(|program_err| napi_error::resolve_error(&specifier, program_err))?
        .ok();

      let Some(info) = ret else {
        return Ok(None);
      };
      // The hook value of this resolution, as in Rollup. Without one, the value that the module
      // would get from `treeshake.moduleSideEffects`, `package.json` or the default.
      // `ResolvedId::side_effects` stays the raw hook value, so loading the module still runs the
      // normal side-effect decision.
      let module_side_effects = match info.side_effects {
        Some(value) => value,
        None => inner
          .reported_module_side_effects(&info)
          .await
          .map_err(|err| napi::Error::from_reason(err.to_string()))?,
      };
      Ok(Some(BindingPluginContextResolvedId {
        // TODO: should use `&str` instead. (claude code) Attempt failed due to NAPI object field must be String type
        id: info.id.raw_id().to_string(),
        attributes: to_binding_import_attributes(&info.attributes).unwrap_or_default(),
        external: info.external.into(),
        module_side_effects: Some(module_side_effects.into()),
        // TODO: should use `&str` instead. (claude code) Attempt failed due to PathBuf conversion requires to_string_lossy()
        package_json_path: info
          .package_json
          .map(|item| item.realpath().to_string_lossy().to_string()),
        module_options_receipt: info.module_options_receipt,
      }))
    })
  }

  #[napi]
  pub fn emit_file<'env>(
    &self,
    env: &'env Env,
    file: BindingEmittedAsset,
    asset_filename: Option<String>,
    fn_sanitized_file_name: Option<String>,
  ) -> napi::Result<napi::JsString<'env>> {
    let reference_id = self
      .ctx()?
      .emit_file(file.into(), asset_filename, fn_sanitized_file_name)
      .map_err(|e| napi::Error::from_reason(e.to_string()))?;
    env.create_string(&reference_id)
  }

  #[napi]
  // Must stay sync — making this `async` would require `block_on` again
  // and reopen the emit-chunk deadlock. See `FileEmitter::emit_chunk`.
  pub fn emit_chunk<'env>(
    &self,
    env: &'env Env,
    file: BindingEmittedChunk,
  ) -> napi::Result<napi::JsString<'env>> {
    let arc_str = self.ctx()?.emit_chunk(file.try_into()?)?;
    env.create_string(arc_str)
  }

  #[napi]
  pub fn emit_prebuilt_chunk<'env>(
    &self,
    env: &'env Env,
    file: BindingEmittedPrebuiltChunk,
  ) -> napi::Result<napi::JsString<'env>> {
    let arc_str = self.ctx()?.emit_prebuilt_chunk(file.try_into()?);
    env.create_string(arc_str)
  }

  #[napi]
  pub fn get_file_name<'env>(
    &self,
    env: &'env Env,
    reference_id: String,
  ) -> napi::Result<napi::JsString<'env>> {
    let arc_str = self.ctx()?.get_file_name(reference_id.as_str())?;
    env.create_string(arc_str)
  }

  /// The key of `getModuleInfo(moduleId)` for `getModuleInfoField`, or `null` when there is no
  /// such module.
  #[napi]
  pub fn get_module_info_key(&self, module_id: String) -> napi::Result<Option<u32>> {
    let ctx = self.ctx()?;
    Ok(
      ctx
        .get_module_info(&module_id)
        .map(|info| BuildScope::of_meta(ctx.meta()).module_key(info.id.as_arc_str())),
    )
  }

  /// One field of a module info, read when JS reads it. `key` is from `getModuleInfoKey` or the
  /// `moduleParsed` hook.
  #[napi(ts_return_type = "string | Array<string> | boolean | null | undefined")]
  pub fn get_module_info_field<'env>(
    &self,
    env: &'env Env,
    key: u32,
    field: BindingModuleInfoField,
  ) -> napi::Result<Unknown<'env>> {
    let ctx = self.ctx()?;
    let info =
      BuildScope::of_meta(ctx.meta()).module_id(key).and_then(|id| ctx.get_module_info(&id));
    module_info_field(env, info.as_deref(), field)
  }

  /// `getModuleInfo(moduleId)?.moduleSideEffects`, without copying the rest of the info.
  /// `callOption` is the `treeshake.moduleSideEffects` function, if the option is one. It runs
  /// only when the value needs it and no earlier call for the module left a result.
  #[napi(
    ts_args_type = "moduleId: string, callOption?: (id: string, external: boolean) => boolean | undefined | null",
    ts_return_type = "boolean | 'no-treeshake' | null"
  )]
  pub fn get_module_side_effects(
    &self,
    module_id: String,
    call_option: Option<BindingModuleSideEffectsOptionFn<'_>>,
  ) -> napi::Result<Option<napi::Either<bool, &'static str>>> {
    let side_effects =
      self.ctx()?.get_module_side_effects_or_call(&module_id, |raw_id, external| {
        call_module_side_effects_option(call_option.as_ref(), raw_id, external)
      })?;
    Ok(side_effects.map(to_binding_module_side_effects))
  }

  /// A write to `getModuleInfo(moduleId).moduleSideEffects`. `null` and `undefined` mean
  /// "not decided". After such a write, the module shows the value without hooks, so
  /// `callOption` runs here if that value needs it. Tree shaking then reuses the result.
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
    let should_warn = inner.set_module_side_effects_without_warning(&module_id, side_effects);
    if side_effects.is_none() && call_option.is_some() {
      inner.get_module_side_effects_or_call(&module_id, |raw_id, external| {
        call_module_side_effects_option(call_option.as_ref(), raw_id, external)
      })?;
    }
    Ok(should_warn)
  }

  #[napi]
  pub fn get_module_ids<'env>(&self, env: &'env Env) -> napi::Result<Vec<napi::JsString<'env>>> {
    self.ctx()?.get_module_ids().iter().map(|id| env.create_string(id)).try_collect()
  }

  #[napi]
  pub fn add_watch_file(&self, file: String) -> napi::Result<()> {
    self.ctx()?.add_watch_file(&file);
    Ok(())
  }

  /// `addWatchFile` of a `load` hook call, which also makes `file` a dependency of the module.
  #[napi]
  pub fn add_module_watch_file(&self, module_idx: u32, file: String) -> napi::Result<()> {
    self.ctx()?.add_module_watch_file(ModuleIdx::from_usize(module_idx as usize), &file);
    Ok(())
  }
}

/// Debug builds only. Lets a test make a worker hold the locks that a sync context method takes,
/// so a call of that method on the JS thread must wait for the worker.
#[cfg(debug_assertions)]
#[napi]
impl BindingPluginContext {
  /// @internal A worker takes `lock` and keeps it until `releaseAfter` of the result. The promise
  /// resolves once the worker holds it.
  #[napi(js_name = "__testHoldLock", ts_return_type = "Promise<BindingTestLockHold>")]
  pub fn test_hold_lock<'env>(
    &self,
    env: &'env Env,
    lock: String,
  ) -> napi::Result<PromiseRaw<'env, BindingTestLockHold>> {
    let inner = self.ctx()?;
    let release =
      Arc::new(TestLockRelease { release_after_ms: std::sync::atomic::AtomicU64::new(u64::MAX) });
    let worker_release = Arc::clone(&release);
    let (held_tx, held_rx) = futures::channel::oneshot::channel();
    let hold = rolldown_utils::futures::spawn_blocking(move || {
      inner.hold_locks_for_test(&lock, || {
        let _ = held_tx.send(());
        worker_release.wait();
      })
    });
    spawn_boxed_future(env, async move {
      if held_rx.await.is_err() {
        let result = hold.await.map_err(|err| napi::Error::from_reason(err.to_string()))?;
        result.map_err(|err| napi::Error::from_reason(err.to_string()))?;
      }
      Ok(BindingTestLockHold { release })
    })
  }
}

#[cfg(debug_assertions)]
struct TestLockRelease {
  /// How long the worker keeps the lock after `releaseAfter`, or `u64::MAX` before it.
  release_after_ms: std::sync::atomic::AtomicU64,
}

#[cfg(debug_assertions)]
impl TestLockRelease {
  /// Spins, so the worker never waits for the JS thread while it holds the lock. Gives up after
  /// 10 seconds in case the test never releases it. Only the worker reads the clock: the threads
  /// of a browser page do not share one.
  fn wait(&self) {
    let held = std::time::Instant::now();
    let release_after = loop {
      let ms = self.release_after_ms.load(std::sync::atomic::Ordering::Acquire);
      if ms != u64::MAX {
        break std::time::Duration::from_millis(ms);
      }
      if held.elapsed().as_secs() >= 10 {
        return;
      }
      std::hint::spin_loop();
    };
    let release = std::time::Instant::now() + release_after;
    while std::time::Instant::now() < release {
      std::hint::spin_loop();
    }
  }
}

/// @internal Debug builds only. See `BindingPluginContext.__testHoldLock`.
#[cfg(debug_assertions)]
#[napi]
pub struct BindingTestLockHold {
  release: Arc<TestLockRelease>,
}

#[cfg(debug_assertions)]
#[napi]
impl BindingTestLockHold {
  /// @internal The worker releases the lock `ms` milliseconds from now.
  #[napi]
  pub fn release_after(&self, ms: u32) {
    self.release.release_after_ms.store(ms.into(), std::sync::atomic::Ordering::Release);
  }
}

impl From<PluginContext> for BindingPluginContext {
  fn from(ctx: PluginContext) -> Self {
    match ctx {
      PluginContext::Napi(_) => unreachable!("Js plugins don't have PluginContext::Napi"),
      PluginContext::Native(inner) => Self { inner: inner.downgrade(), slot: None },
    }
  }
}
#[napi_derive::napi(object, object_from_js = false)]
pub struct BindingPluginContextResolvedId {
  /// The resolved id without its import attributes.
  pub id: String,
  #[napi(ts_type = "Record<string, string>")]
  pub attributes: BindingImportAttributes,
  pub package_json_path: Option<String>,
  #[napi(ts_type = "boolean | 'absolute' | 'relative'")]
  pub external: BindingResolvedExternal,
  #[napi(ts_type = "boolean | 'no-treeshake'")]
  pub module_side_effects: Option<BindingHookSideEffects>,
  /// @internal See `ResolvedId::module_options_receipt`.
  pub module_options_receipt: Option<u32>,
}
