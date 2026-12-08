use std::{
  collections::{BTreeMap, HashMap, HashSet},
  sync::Arc,
};

use super::{
  binding_output_asset::{
    BindingOutputAsset, BindingOutputAssetData, JsOutputAsset, output_asset_for_js,
  },
  binding_output_chunk::{
    BindingOutputChunk, BindingOutputChunkData, JsOutputChunk, output_chunk_for_js,
    update_output_chunk,
  },
  build_scope::{BuildRef, BuildScope},
  error::BindingError,
};
use napi::Either;
use napi_derive::napi;
use rolldown_error::{BuildDiagnostic, DiagnosticOptions};
use rustc_hash::FxBuildHasher;

#[napi(object, object_from_js = false)]
pub struct BindingOutputs {
  pub chunks: Vec<Either<BindingOutputChunk, BindingOutputChunkData>>,
  pub assets: Vec<Either<BindingOutputAsset, BindingOutputAssetData>>,
  #[napi(ts_type = "Record<string, string | false>")]
  pub mangle_cache: Option<BTreeMap<String, Either<String, bool>>>,
}

impl BindingOutputs {
  fn new(
    outputs: Vec<rolldown_common::Output>,
    mangle_cache: Option<BTreeMap<String, Option<String>>>,
  ) -> Self {
    let mut chunks = vec![];
    let mut assets = vec![];
    outputs.into_iter().for_each(|o| match o {
      rolldown_common::Output::Chunk(chunk) => {
        chunks.push(output_chunk_for_js(chunk));
      }
      rolldown_common::Output::Asset(asset) => {
        assets.push(output_asset_for_js(asset));
      }
    });
    let mangle_cache = mangle_cache.map(|cache| {
      cache
        .into_iter()
        .map(|(original, target)| {
          let target = target.map_or(Either::B(false), Either::A);
          (original, target)
        })
        .collect()
    });
    Self { chunks, assets, mangle_cache }
  }

  /// The bundle that a `generateBundle` or `writeBundle` hook gets. It reads the outputs until the
  /// build finishes.
  pub fn for_hook(outputs: &[rolldown_common::Output], scope: &Arc<BuildScope>) -> Self {
    let mut chunks = vec![];
    let mut assets = vec![];
    for output in outputs {
      match output {
        rolldown_common::Output::Chunk(chunk) => chunks
          .push(Either::A(BindingOutputChunk::for_hook(BuildRef::new(scope, Arc::clone(chunk))))),
        rolldown_common::Output::Asset(asset) => assets
          .push(Either::A(BindingOutputAsset::for_hook(BuildRef::new(scope, Arc::clone(asset))))),
      }
    }
    Self { chunks, assets, mangle_cache: None }
  }
}

impl From<Vec<rolldown_common::Output>> for BindingOutputs {
  fn from(outputs: Vec<rolldown_common::Output>) -> Self {
    Self::new(outputs, None)
  }
}

impl From<rolldown::BundleOutput> for BindingOutputs {
  fn from(output: rolldown::BundleOutput) -> Self {
    Self::new(output.assets, output.mangle_cache)
  }
}

#[napi_derive::napi(object, object_to_js = false)]
pub struct JsChangedOutputs {
  pub deleted: HashSet<String, FxBuildHasher>,
  pub changes: HashMap<String, Either<JsOutputChunk, JsOutputAsset>, FxBuildHasher>,
}

impl JsChangedOutputs {
  pub fn apply_changes(
    &mut self,
    outputs: &mut Vec<rolldown_common::Output>,
  ) -> anyhow::Result<()> {
    let mut result = Ok(());
    if !self.deleted.is_empty() || !self.changes.is_empty() {
      outputs.retain_mut(|output| {
        if result.is_err() {
          return true;
        }
        let filename = output.filename();
        if self.deleted.contains(filename) {
          return false;
        }
        if let Some(change) = self.changes.remove(filename) {
          match (output, change) {
            (rolldown_common::Output::Chunk(old_chunk), Either::A(chunk)) => {
              if let Err(err) = update_output_chunk(old_chunk, chunk) {
                result = Err(err);
              }
            }
            (rolldown_common::Output::Asset(previous), Either::B(asset)) => {
              *previous = Arc::new(rolldown_common::OutputAsset {
                immutable: asset.immutable.unwrap_or_else(|| {
                  previous.immutable && previous.filename.as_str() == asset.filename
                }),
                names: asset.names,
                original_file_names: asset.original_file_names,
                filename: asset.filename.into(),
                source: asset.source.into(),
              });
            }
            _ => {}
          }
        }
        true
      });
    }
    result
  }
}

pub fn to_binding_error(diagnostic: &BuildDiagnostic, cwd: std::path::PathBuf) -> BindingError {
  match diagnostic.downcast_napi_error() {
    Ok(napi_error) => BindingError::from_napi_error(napi_error),
    Err(error) => {
      let diag = error.to_diagnostic_with(&DiagnosticOptions { cwd });
      let location = diag.get_primary_location();
      let frame = location.as_ref().and_then(|&(_, line, column, _)| diag.frame(line, column));

      // Extract location information from the diagnostic if available
      // Note: Line numbers, columns, and byte positions are cast to u32.
      // This is safe for practical use cases as files with >4 billion lines or bytes are extremely rare.
      #[expect(
        clippy::cast_possible_truncation,
        reason = "line/column/position values are unlikely to exceed u32::MAX in practical use"
      )]
      let (loc, pos) = if let Some((_file, line, column, position)) = location {
        (
          Some(super::binding_log::BindingLogLocation {
            line: line as u32,
            column: column as u32,
            // Use error.id() for the file path since the diagnostic may only store the filename.
            file: error.id(),
          }),
          Some(position as u32),
        )
      } else {
        (None, None)
      };

      BindingError::NativeError(super::error::native_error::NativeError {
        kind: error.kind().to_string(),
        message: diag.to_stderr_string(),
        id: error.id(),
        plugin: error.plugin(),
        frame,
        exporter: error.exporter(),
        loc,
        pos,
      })
    }
  }
}
