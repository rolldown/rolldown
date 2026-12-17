use std::sync::{Arc, Weak};

use arcstr::ArcStr;
use oxc_str::CompactStr;
use rolldown_sourcemap::SourceMap;
use rustc_hash::FxHashMap;

use crate::{ModuleId, OutputAsset};

use super::rendered_module::RenderedModule;

#[derive(Debug, Clone)]
pub struct OutputChunk {
  // PreRenderedChunk
  pub name: ArcStr,
  pub is_entry: bool,
  pub is_dynamic_entry: bool,
  pub facade_module_id: Option<ModuleId>,
  pub module_ids: Vec<ModuleId>,
  pub exports: Vec<CompactStr>,
  // RenderedChunk
  pub filename: ArcStr,
  pub modules: Arc<Modules>,
  pub imports: Vec<ArcStr>,
  pub dynamic_imports: Vec<ArcStr>,
  // OutputChunk
  /// Initially `true` when `entryFileNames` or `chunkFileNames` expands `[hash]` for the filename or the prebuilt chunk's emitter marks it immutable.
  /// Clear the flag on rename. A later explicit assignment takes precedence.
  /// Editing `code` preserves the flag.
  pub immutable: bool,
  pub code: String,
  pub map: Option<SourceMap>,
  /// The `.map` asset that the render wrote from `map`, while neither has changed: a new `map`
  /// clears it, and a changed asset is a new allocation, which the `Weak` keeps from being reused.
  /// See `internal-docs/bundler-data-lifecycle/implementation.md`.
  pub map_asset: Option<Weak<OutputAsset>>,
  pub sourcemap_filename: Option<String>,
  pub preliminary_filename: String,
}

#[derive(Debug, Clone, Default)]
pub struct Modules {
  pub keys: Vec<ModuleId>,
  pub values: Vec<Arc<RenderedModule>>,
}

impl From<FxHashMap<ModuleId, RenderedModule>> for Modules {
  fn from(value: FxHashMap<ModuleId, RenderedModule>) -> Self {
    let mut kvs = value.into_iter().collect::<Vec<_>>();
    kvs.sort_unstable_by_key(|a| a.1.exec_order);
    let mut keys = Vec::with_capacity(kvs.len());
    let mut values = Vec::with_capacity(kvs.len());
    for (k, v) in kvs {
      keys.push(k);
      values.push(Arc::new(v));
    }
    Self { keys, values }
  }
}
