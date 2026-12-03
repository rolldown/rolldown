use std::sync::Arc;

use oxc::semantic::NodeId;
use oxc_index::IndexVec;
use rustc_hash::FxHashMap;

use crate::{
  Chunk, ChunkIdx, ModuleInfoMap, types::member_expr_ref_resolution::MemberExprRefResolution,
};

pub type IndexChunks = IndexVec<ChunkIdx, Chunk>;

pub type MemberExprRefResolutionMap = FxHashMap<NodeId, MemberExprRefResolution>;

pub type SharedModuleInfoDashMap = Arc<ModuleInfoMap>;
