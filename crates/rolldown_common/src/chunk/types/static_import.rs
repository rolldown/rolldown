use crate::{ChunkIdx, ModuleIdx};

/// A static import of a chunk: another chunk, or an external module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StaticImport {
  Chunk(ChunkIdx),
  External(ModuleIdx),
  /// A second, separately ordered request when an ESM chunk imports the same
  /// external module in both the deferred and evaluation phases.
  DeferredExternal(ModuleIdx),
}
