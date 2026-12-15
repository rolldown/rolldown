use std::sync::Arc;

use oxc_index::IndexVec;
use rolldown_common::{
  ChunkTable, InsChunkIdx, ModuleTable, RollupRenderedChunk, SharedNormalizedBundlerOptions,
};
use rolldown_sourcemap::SourceMap;

pub struct HookRenderBundleArgs<'a> {
  pub options: &'a SharedNormalizedBundlerOptions,
  pub chunk_table: &'a ChunkTable,
  pub module_table: &'a ModuleTable,
  pub(crate) chunks: &'a mut IndexVec<InsChunkIdx, RenderBundleChunk>,
}

impl HookRenderBundleArgs<'_> {
  /// Every rendered chunk, including chunks that share a preliminary filename.
  pub fn chunks(&self) -> &IndexVec<InsChunkIdx, RenderBundleChunk> {
    self.chunks
  }

  /// Allows in-place code edits that preserve the positions in existing sourcemaps.
  pub fn chunk_codes_mut(&mut self) -> impl Iterator<Item = &mut Arc<String>> {
    self.chunks.iter_mut().map(|chunk| &mut chunk.code)
  }
}

pub struct RenderBundleChunk {
  pub chunk: Arc<RollupRenderedChunk>,
  #[expect(clippy::rc_buffer, reason = "Arc<String> lets the renderer recover owned code")]
  pub code: Arc<String>,
  pub sourcemaps: Vec<SourceMap>,
}
