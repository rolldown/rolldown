use std::{path::PathBuf, sync::Arc};

use arcstr::ArcStr;

use crate::{ModuleIdx, PreliminaryFilename, RollupRenderedChunk, StaticImport};

#[derive(Debug)]

pub struct EcmaAssetMeta {
  pub rendered_chunk: Arc<RollupRenderedChunk>,
  pub debug_id: u128,
  /// Static imports of the rendered chunk, including chunk imports and emitted external imports.
  pub static_imports: Vec<StaticImport>,
  /// The externals of `static_imports` that only module bodies load, with the import path that
  /// the bodies write. Minification can remove such a load, for example a `require()` in a
  /// `console.log()` that `dropConsole` removes. Then `render_chunks` removes the external from
  /// `static_imports`.
  pub body_only_external_imports: Vec<(ModuleIdx, ArcStr)>,
  // The updated fields of rendered_chunk after the final render
  pub imports: Vec<ArcStr>,
  pub dynamic_imports: Vec<ArcStr>,
  pub sourcemap_filename: Option<String>,
  pub file_dir: PathBuf,
  pub preliminary_filename: PreliminaryFilename,
}
