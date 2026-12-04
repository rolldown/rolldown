use std::borrow::Cow;

use arcstr::ArcStr;
use rolldown_common::{OutputFormat, side_effects::HookSideEffects};
use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput,
  HookResolveIdReturn, HookUsage, Plugin, PluginContext, PluginHookMeta, SharedLoadPluginContext,
};

const MODULE_PRELOAD_POLYFILL: &str = "vite/modulepreload-polyfill";
const RESOLVED_MODULE_PRELOAD_POLYFILL_ID: &str = "\0vite/modulepreload-polyfill.js";

#[derive(Debug, Default)]
pub struct ViteModulePreloadPolyfillPlugin {
  pub is_server: bool,
}

impl Plugin for ViteModulePreloadPolyfillPlugin {
  const META: rolldown_plugin::PluginMeta<'static> =
    rolldown_plugin::PluginMeta::builtin("Provides a modulepreload polyfill for browsers.");

  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:vite-module-preload-polyfill")
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    Ok((args.specifier == MODULE_PRELOAD_POLYFILL).then_some(HookResolveIdOutput {
      id: arcstr::literal!(RESOLVED_MODULE_PRELOAD_POLYFILL_ID),
      ..Default::default()
    }))
  }

  async fn load(&self, ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    Ok((args.id == RESOLVED_MODULE_PRELOAD_POLYFILL_ID).then(|| {
      let (code, side_effects) = if self.is_server
        || !matches!(ctx.options().format, OutputFormat::Esm)
      {
        (ArcStr::new(), None)
      } else {
        (arcstr::literal!(include_str!("module-preload-polyfill.js")), Some(HookSideEffects::True))
      };
      HookLoadOutput {
        code,
        side_effects,
        description: Some(arcstr::literal!("Polyfills <link rel=\"modulepreload\"> in browsers.")),
        ..Default::default()
      }
    }))
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  fn load_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load
  }
}
