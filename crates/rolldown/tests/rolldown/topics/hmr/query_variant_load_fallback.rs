use std::borrow::Cow;

use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookUsage, Plugin, SharedLoadPluginContext,
};

/// Loads a `file?query` id from `file` and registers `file` with `addWatchFile`, like Vite's
/// load fallback (`rolldown_plugin_vite_load_fallback`). TanStack Router's `?tsr-split` route
/// modules are loaded this way.
#[derive(Debug)]
pub struct QueryVariantLoadFallback;

impl Plugin for QueryVariantLoadFallback {
  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("test:query-variant-load-fallback")
  }

  async fn load(&self, ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    let Some(index) = args.id.find(['?', '#']) else { return Ok(None) };
    let path = &args.id[..index];
    let Ok(code) = std::fs::read_to_string(path) else { return Ok(None) };
    ctx.add_watch_file(path);
    Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }))
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Load
  }
}
