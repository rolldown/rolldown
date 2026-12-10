use std::sync::Arc;

use arcstr::ArcStr;
use oxc_str::CompactStr;

use crate::{ChunkIdx, ModuleId};

use super::output_chunk::Modules;

// The prefix `Rollup` shows that this is struct is designed for compatibility with Rollup. Adding the `Rollup` prefix to show how much types are only used for compatibility with Rollup.
#[derive(Debug)]
pub struct RollupRenderedChunk {
  pub originate_from: ChunkIdx,
  // PreRenderedChunk
  pub name: ArcStr,
  pub is_entry: bool,
  pub is_dynamic_entry: bool,
  pub facade_module_id: Option<ModuleId>,
  pub module_ids: Vec<ModuleId>,
  pub exports: Vec<CompactStr>,
  // RenderedChunk
  pub filename: ArcStr,
  /// Shared with the output chunk, which can outlive the build.
  pub modules: Arc<Modules>,
  pub imports: Vec<ArcStr>,
  pub dynamic_imports: Vec<ArcStr>,
}
