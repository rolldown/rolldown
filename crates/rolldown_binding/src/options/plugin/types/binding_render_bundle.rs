use crate::types::binding_rendered_chunk::BindingRenderedChunk;

use super::{
  binding_hook_render_chunk_output::BindingHookRenderChunkOutput,
  binding_shared_string::BindingSharedString,
};

#[napi_derive::napi(object, object_from_js = false)]
pub struct BindingRenderBundleChunk {
  pub chunk: BindingRenderedChunk,
  #[napi(ts_type = "string")]
  pub code: BindingSharedString,
}

#[napi_derive::napi(object, object_to_js = false)]
pub struct BindingRenderBundleEdit {
  pub file_name: String,
  pub output: BindingHookRenderChunkOutput,
}
