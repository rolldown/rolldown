use crate::SymbolRef;

#[derive(Debug, Clone)]
pub struct CrossChunkImportItem {
  pub import_ref: SymbolRef,
  /// Import the importee chunk's native ESM module namespace (`import * as ns from './m.js'`)
  /// instead of a named export from that chunk.
  pub import_chunk_namespace: bool,
}
