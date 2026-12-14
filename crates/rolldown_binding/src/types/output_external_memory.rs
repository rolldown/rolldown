//! See `internal-docs/memory-reclaim/implementation.md`.

use napi::{Env, bindgen_prelude::ClassInstance};
use napi_derive::napi;

use super::{binding_output_asset::BindingOutputAsset, binding_output_chunk::BindingOutputChunk};

/// Native memory that an output object keeps alive, and whether V8 has been told about it.
pub struct ExternalMemory {
  bytes: i64,
  tracked: bool,
}

impl ExternalMemory {
  pub fn new(bytes: usize) -> Self {
    Self { bytes: i64::try_from(bytes).unwrap_or(i64::MAX), tracked: false }
  }

  fn untracked_bytes(&self) -> i64 {
    if self.tracked { 0 } else { self.bytes }
  }

  /// Called by the finalizer of the object that owns this.
  pub fn untrack(&mut self, env: &Env) -> napi::Result<()> {
    if self.tracked {
      self.tracked = false;
      env.adjust_external_memory(-self.bytes)?;
    }
    Ok(())
  }
}

/// Tells V8 how much native memory these output objects keep alive. V8 cannot see it, so
/// without this a small JS heap gives it no reason to collect them. Each object gives its share
/// back when it is finalized.
///
/// This makes one adjustment for the whole output. Once the total passes V8's external memory
/// limit, every adjustment runs a step of incremental marking on this thread, so one call per
/// object marked the whole heap here, a step at a time, instead of on V8's background threads.
#[napi]
pub fn track_output_external_memory(
  env: &Env,
  mut chunks: Vec<ClassInstance<BindingOutputChunk>>,
  mut assets: Vec<ClassInstance<BindingOutputAsset>>,
) -> napi::Result<()> {
  let total = chunks
    .iter()
    .map(|chunk| chunk.external_memory.untracked_bytes())
    .chain(assets.iter().map(|asset| asset.external_memory.untracked_bytes()))
    .fold(0, i64::saturating_add);
  if total == 0 {
    return Ok(());
  }
  env.adjust_external_memory(total)?;
  for chunk in &mut chunks {
    chunk.external_memory.tracked = true;
  }
  for asset in &mut assets {
    asset.external_memory.tracked = true;
  }
  Ok(())
}
