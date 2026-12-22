use std::sync::Arc;

use oxc_index::IndexVec;
use rolldown_common::{
  Asset, ChunkIdx, InsChunkIdx, InstantiatedChunk, ModuleIdx, ModuleRenderOutput, StmtInfos,
};
use rolldown_ecmascript::EcmaAst;

pub type IndexChunkToInstance = IndexVec<ChunkIdx, Option<InsChunkIdx>>;
pub type AssetVec = Vec<Asset>;
pub type IndexInstantiatedChunks = IndexVec<InsChunkIdx, InstantiatedChunk>;
/// Scanned module ASTs. Incremental cache and a build share the same `Arc`; a writer clones
/// only when it is about to mutate or print that module.
pub type IndexEcmaAst = IndexVec<ModuleIdx, Option<Arc<EcmaAst>>>;

/// Returns a uniquely owned AST for an in-place edit. Shared cache entries are cloned first.
pub fn writable_ecma_ast(ast: Arc<EcmaAst>) -> EcmaAst {
  Arc::try_unwrap(ast).unwrap_or_else(|ast| ast.clone_with_another_arena())
}

/// Ensures `slot` is uniquely owned, cloning a shared cache entry first. The clone has room for
/// an edit that allocates `extra_bytes`.
pub fn make_ecma_ast_unique(slot: &mut Arc<EcmaAst>, extra_bytes: impl FnOnce(&EcmaAst) -> usize) {
  if Arc::get_mut(slot).is_none() {
    *slot = Arc::new(slot.clone_with_extra_capacity(extra_bytes(slot)));
  }
}

pub type IndexStmtInfos = IndexVec<ModuleIdx, StmtInfos>;
pub type IndexModuleRenderOutput = IndexVec<ModuleIdx, Option<ModuleRenderOutput>>;
