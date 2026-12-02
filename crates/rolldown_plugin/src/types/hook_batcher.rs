//! Runs a run of consecutive plugins of one hook in a single call.
//!
//! The plugin driver calls plugins one at a time. For plugins that live across an expensive
//! boundary (JS plugins: each call is a threadsafe-function round trip to the JS thread), a
//! run of consecutive plugins that share one batcher is handed to the batcher at once, which
//! calls them in order on the other side and stops at the first non-null result.
//!
//! Prototype for the `perf/batch-js-hooks-study` investigation.

use std::{future::Future, pin::Pin, sync::Arc};

use rolldown_common::PluginIdx;

use crate::{
  HookLoadArgs, HookLoadOutput, HookResolveIdArgs, HookResolveIdOutput, PluginContext,
  SharedLoadPluginContext, pluginable::Pluginable,
};

pub type BatchFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `Ok(Some((i, output)))`: member `i` returned `output`; members after `i` were not called.
/// `Ok(None)`: every member was called and returned nothing.
/// `Err((i, err))`: member `i` failed; members after `i` were not called.
pub type BatchResult<T> = std::result::Result<Option<(usize, T)>, (usize, anyhow::Error)>;

pub struct BatchMember<'a, Ctx> {
  pub plugin_idx: PluginIdx,
  pub plugin: &'a Pluginable,
  pub ctx: Ctx,
}

pub trait HookBatcher: Send + Sync {
  fn resolve_id<'a>(
    &'a self,
    members: Vec<BatchMember<'a, PluginContext>>,
    args: &'a HookResolveIdArgs<'a>,
  ) -> BatchFuture<'a, BatchResult<HookResolveIdOutput>>;

  fn load<'a>(
    &'a self,
    members: Vec<BatchMember<'a, SharedLoadPluginContext>>,
    args: &'a HookLoadArgs<'a>,
  ) -> BatchFuture<'a, BatchResult<HookLoadOutput>>;
}

pub type SharedHookBatcher = Arc<dyn HookBatcher>;
