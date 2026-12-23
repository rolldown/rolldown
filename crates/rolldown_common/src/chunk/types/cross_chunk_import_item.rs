use crate::SymbolRef;

#[derive(Debug, Clone)]
pub struct CrossChunkImportItem {
  pub import_ref: SymbolRef,
  /// Import the whole chunk through an ESM namespace import, or in CJS through the `require()`
  /// binding, which is wrapped in a namespace object when the chunk's export mode is `default`.
  pub import_chunk_namespace: bool,
}
