use std::sync::Arc;

use napi_derive::napi;
use rolldown_common::RenderedChunk;
use rolldown_plugin::RenderBundleChunk;

use crate::types::binding_output_hook_chunk::BindingOutputHookChunk;

use super::{
  binding_hook_render_chunk_output::BindingHookRenderChunkOutput,
  binding_shared_string::BindingSharedString,
};

#[napi]
pub struct BindingRenderBundleChunk {
  chunk: RenderedChunk,
  code: Option<BindingSharedString>,
}

#[napi]
impl BindingRenderBundleChunk {
  pub fn new(chunk: &RenderBundleChunk) -> Self {
    Self {
      chunk: chunk.chunk.clone(),
      code: Some(BindingSharedString::from(Arc::clone(&chunk.code))),
    }
  }

  #[napi(getter)]
  pub fn get_chunk(&self) -> BindingOutputHookChunk {
    BindingOutputHookChunk::new(self.chunk.clone())
  }

  #[napi(ts_return_type = "string")]
  pub fn take_code(&mut self) -> napi::Result<BindingSharedString> {
    self.code.take().ok_or_else(|| napi::Error::from_reason("Chunk code was already read"))
  }
}

#[napi_derive::napi(object, object_to_js = false)]
pub struct BindingRenderBundleEdit {
  pub file_name: String,
  pub output: BindingHookRenderChunkOutput,
}
