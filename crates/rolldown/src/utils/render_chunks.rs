use std::{cmp::Reverse, sync::Arc};

use anyhow::Result;
use arcstr::ArcStr;
use futures::future::try_join_all;
use rolldown_common::{
  ChunkIdx, ChunkTable, InsChunkIdx, InstantiatedChunk, MinifyOptions, ModuleTable,
  RollupRenderedChunk, SharedNormalizedBundlerOptions,
};
use rolldown_error::BuildDiagnostic;
use rolldown_plugin::{HookRenderChunkArgs, SharedPluginDriver};
use rolldown_sourcemap::{SourceMap, collapse_sourcemaps};
use rolldown_utils::indexmap::FxIndexMap;
use rustc_hash::FxHashSet;

use crate::type_alias::IndexInstantiatedChunks;

#[tracing::instrument(level = "debug", skip_all)]
/// Calls `renderChunk` for every chunk. Returns the warnings and the chunks whose code a hook
/// replaced: those enter the chunk AST minifier as final text (`minify_chunks`).
pub async fn render_chunks(
  plugin_driver: &SharedPluginDriver,
  assets: &mut IndexInstantiatedChunks,
  options: &SharedNormalizedBundlerOptions,
  chunk_table: &ChunkTable,
  module_table: &ModuleTable,
) -> Result<(Vec<BuildDiagnostic>, FxHashSet<ChunkIdx>)> {
  let chunks = Arc::new(
    assets
      .iter()
      .map(|asset| {
        let rendered_chunk = &asset.ecma_meta.rendered_chunk;
        (rendered_chunk.filename.clone(), Arc::clone(rendered_chunk))
      })
      .collect::<FxIndexMap<ArcStr, Arc<RollupRenderedChunk>>>(),
  );

  // Every chunk starts its `renderChunk` hooks at once, so plugins see the same order of calls
  // on every run and a hook may wait for other chunks. With more than 16 chunks, a chunk holding
  // more than a sixteenth of the code to minify starts first. 16 is fixed rather than the thread
  // count, so the order of calls is the same on every machine.
  const SHARES: usize = 16;
  let minified_len = |asset: &InstantiatedChunk| {
    let name = asset.preliminary_filename.as_str();
    let declaration =
      name.ends_with(".d.ts") || name.ends_with(".d.cts") || name.ends_with(".d.mts");
    if declaration { 0 } else { asset.content.as_bytes().len() }
  };
  let mut order = assets.iter_mut().enumerate().collect::<Vec<_>>();
  if !matches!(options.minify, MinifyOptions::Disabled) && order.len() > SHARES {
    let share = order.iter().map(|(_, asset)| minified_len(asset)).sum::<usize>() / SHARES;
    // A stable sort, so the other chunks keep chunk order.
    order.sort_by_key(|(_, asset)| {
      let len = minified_len(asset);
      Reverse(if len > share { len } else { 0 })
    });
  }
  let rendered = try_join_all(order.into_iter().map(|(index, asset)| {
    let chunks = Arc::clone(&chunks);
    async move {
      let render_chunk_ret = plugin_driver
        .render_chunk(HookRenderChunkArgs {
          code: Arc::new(std::mem::take(&mut asset.content).try_into_inner_string()?),
          chunk: Arc::clone(
            chunks.get(&asset.ecma_meta.rendered_chunk.filename).expect("should have chunk"),
          ),
          options,
          chunk_table,
          module_table,
          chunks,
        })
        .await?;
      Ok::<_, anyhow::Error>((InsChunkIdx::from(index), render_chunk_ret))
    }
  }))
  .await?;

  let mut warnings = vec![];
  let mut replaced_chunks = FxHashSet::default();
  for (index, (code, sourcemaps, chunk_warnings, replaced)) in rendered {
    let asset = &mut assets[index];
    asset.content = code.into();
    if replaced {
      replaced_chunks.insert(asset.originate_from);
    }
    if let Some(map) = chain_render_chunk_sourcemaps(asset.map.as_ref(), &sourcemaps) {
      asset.map = Some(map);
    }
    warnings.extend(chunk_warnings);
  }
  Ok((warnings, replaced_chunks))
}

/// The chunk's map with the maps returned by its `renderChunk` hooks chained on, or `None` when
/// there is nothing to chain.
fn chain_render_chunk_sourcemaps(
  asset_map: Option<&SourceMap>,
  sourcemaps: &[SourceMap],
) -> Option<SourceMap> {
  let asset_map = asset_map?;
  if sourcemaps.is_empty() {
    return None;
  }
  let mut sourcemap_chain = Vec::with_capacity(sourcemaps.len() + 1);
  sourcemap_chain.push(asset_map);
  sourcemap_chain.extend(sourcemaps.iter());
  Some(collapse_sourcemaps(&sourcemap_chain))
}
