use std::sync::Arc;

use arcstr::ArcStr;
use indexmap::IndexMap;
use rolldown_common::RollupRenderedChunk;
use rolldown_utils::indexmap::FxIndexMap;
use rustc_hash::FxBuildHasher;

use crate::types::{binding_rendered_chunk::BindingRenderedChunk, build_scope::BuildRef};

#[napi_derive::napi]
pub struct BindingRenderedChunkMeta {
  inner: BuildRef<FxIndexMap<ArcStr, Arc<RollupRenderedChunk>>>,
}

#[napi_derive::napi]
impl BindingRenderedChunkMeta {
  pub fn new(inner: BuildRef<FxIndexMap<ArcStr, Arc<RollupRenderedChunk>>>) -> Self {
    Self { inner }
  }

  #[napi(getter)]
  pub fn chunks(&self) -> napi::Result<IndexMap<String, BindingRenderedChunk, FxBuildHasher>> {
    let scope = self.inner.scope()?;
    Ok(
      self
        .inner
        .get()?
        .iter()
        .map(|(filename, chunk)| {
          (
            filename.to_string(),
            BindingRenderedChunk::new(BuildRef::new(&scope, Arc::clone(chunk))),
          )
        })
        .collect(),
    )
  }
}
