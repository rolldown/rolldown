/// Time the calls of one JavaScript plugin hook ran on the JS thread in this build: each
/// handler's synchronous part plus the promise continuations it scheduled, until its result
/// settled, summed over `calls` calls. For `transform`, one action per module.
///
/// Unlike the duration between a `*CallStart` and its `*CallEnd`, which also counts the time
/// a call waited for the JS thread while other calls ran on it, this is the calls' own work.
/// Emitted before the build's last `BuildEnd`, only for plugins written in JavaScript, and only
/// when devtools is enabled. See `internal-docs/devtools/design.md`, "JS Thread Self Time".
#[derive(ts_rs::TS, serde::Serialize)]
#[ts(export)]
pub struct HookJsSelfTime {
  #[ts(type = "'HookJsSelfTime'")]
  pub action: &'static str,
  #[ts(type = "'resolveId' | 'load' | 'transform' | 'renderChunk'")]
  pub hook: &'static str,
  pub plugin_name: String,
  /// The index of the plugin in the plugin list. It's unique to each plugin.
  pub plugin_id: u32,
  /// The module of these `transform` calls. `None` for the other hooks.
  pub module_id: Option<String>,
  pub calls: u32,
  /// Microseconds on the JS thread, summed over the calls.
  #[ts(type = "number")]
  pub self_micros: u64,
}
