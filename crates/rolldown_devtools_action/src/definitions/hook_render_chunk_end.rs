#[derive(ts_rs::TS, serde::Serialize)]
#[ts(export)]
pub struct HookRenderChunkEnd {
  #[ts(type = "'HookRenderChunkEnd'")]
  pub action: &'static str,
  /// The `chunk_id` of the chunk in `ChunkGraphReady`.
  pub chunk_id: u32,
  pub plugin_name: String,
  /// The index of the plugin in the plugin list. It's unique to each plugin.
  pub plugin_id: u32,
  pub call_id: &'static str,
  pub content: Option<String>,
}
