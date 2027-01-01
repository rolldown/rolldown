use napi_derive::napi;
use rolldown_common::{ChunkSourceType, RenderedChunk};

use super::binding_rendered_chunk::{BindingModules, BindingRenderedChunk};

#[napi]
#[derive(Debug)]
pub struct BindingOutputHookChunk {
  metadata: BindingRenderedChunk,
  source_type: ChunkSourceType,
}

#[napi]
impl BindingOutputHookChunk {
  pub fn new(chunk: RenderedChunk) -> Self {
    Self { metadata: BindingRenderedChunk::new(chunk.metadata), source_type: chunk.source_type }
  }

  #[napi(getter)]
  pub fn get_name(&self) -> &str {
    self.metadata.get_name()
  }

  #[napi(getter)]
  pub fn get_is_entry(&self) -> bool {
    self.metadata.get_is_entry()
  }

  #[napi(getter)]
  pub fn get_is_dynamic_entry(&self) -> bool {
    self.metadata.get_is_dynamic_entry()
  }

  #[napi(getter)]
  pub fn get_facade_module_id(&self) -> Option<&str> {
    self.metadata.get_facade_module_id()
  }

  #[napi(getter)]
  pub fn get_module_ids(&self) -> Vec<&str> {
    self.metadata.get_module_ids()
  }

  #[napi(getter)]
  pub fn get_exports(&self) -> Vec<&str> {
    self.metadata.get_exports()
  }

  #[napi(getter)]
  pub fn get_file_name(&self) -> &str {
    self.metadata.get_file_name()
  }

  #[napi(getter)]
  pub fn get_modules(&self) -> BindingModules {
    self.metadata.get_modules()
  }

  #[napi(getter)]
  pub fn get_imports(&self) -> Vec<&str> {
    self.metadata.get_imports()
  }

  #[napi(getter)]
  pub fn get_dynamic_imports(&self) -> Vec<&str> {
    self.metadata.get_dynamic_imports()
  }

  #[napi(getter, ts_return_type = "'script' | 'module' | 'commonjs'")]
  pub fn get_source_type(&self) -> &'static str {
    self.source_type.as_str()
  }
}
