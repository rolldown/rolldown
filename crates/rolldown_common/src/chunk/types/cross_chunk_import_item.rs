use crate::SymbolRef;

#[derive(Debug, Clone)]
pub struct CrossChunkImportItem {
  pub import_ref: SymbolRef,
  /// Import the whole chunk through an ESM namespace import or a named CJS require binding.
  pub import_chunk_namespace: bool,
}
