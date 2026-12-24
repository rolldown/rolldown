use std::{ops::Deref, sync::Arc};

use arcstr::ArcStr;
use oxc::span::SourceType;
use oxc_str::CompactStr;

use crate::{ChunkIdx, ModuleId};

use super::output_chunk::Modules;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkSourceType {
  Script,
  Module,
  CommonJs,
}

impl ChunkSourceType {
  pub const fn as_str(self) -> &'static str {
    match self {
      Self::Script => "script",
      Self::Module => "module",
      Self::CommonJs => "commonjs",
    }
  }
}

impl From<ChunkSourceType> for SourceType {
  fn from(source_type: ChunkSourceType) -> Self {
    match source_type {
      ChunkSourceType::Script => Self::script(),
      ChunkSourceType::Module => Self::mjs(),
      ChunkSourceType::CommonJs => Self::cjs(),
    }
  }
}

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
  pub modules: Modules,
  pub imports: Vec<ArcStr>,
  pub dynamic_imports: Vec<ArcStr>,
}

/// The chunk metadata and the source type of its current code.
#[derive(Debug, Clone)]
pub struct RenderedChunk {
  pub metadata: Arc<RollupRenderedChunk>,
  pub source_type: ChunkSourceType,
}

impl Deref for RenderedChunk {
  type Target = RollupRenderedChunk;

  fn deref(&self) -> &Self::Target {
    &self.metadata
  }
}
