use std::sync::{Arc, Weak};

use arcstr::ArcStr;
use indexmap::IndexMap;
use rolldown_common::RollupRenderedChunk;
use rolldown_utils::indexmap::FxIndexMap;
use rustc_hash::FxBuildHasher;

use crate::types::{binding_rendered_chunk::BindingRenderedChunk, build_scope::upgrade};

#[napi_derive::napi]
pub struct BindingRenderedChunkMeta {
  inner: Weak<FxIndexMap<ArcStr, Arc<RollupRenderedChunk>>>,
}

#[napi_derive::napi]
impl BindingRenderedChunkMeta {
  /// The build must keep `inner` until it finishes. See `retained`.
  pub fn new(inner: Weak<FxIndexMap<ArcStr, Arc<RollupRenderedChunk>>>) -> Self {
    Self { inner }
  }

  #[napi(getter)]
  pub fn chunks(&self) -> napi::Result<IndexMap<String, BindingRenderedChunk, FxBuildHasher>> {
    Ok(
      upgrade(&self.inner)?
        .iter()
        .map(|(filename, chunk)| (filename.to_string(), BindingRenderedChunk::new(chunk)))
        .collect(),
    )
  }
}
