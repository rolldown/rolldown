use std::{cmp::Reverse, future::Future, sync::Arc};

use anyhow::Result;
use arcstr::ArcStr;
use futures::future::try_join_all;
use rolldown_common::{
  Chunk, ChunkTable, EcmaViewMeta, InsChunkIdx, InstantiatedChunk, ModuleTable,
  RollupRenderedChunk, SharedNormalizedBundlerOptions,
};
use rolldown_error::{BuildDiagnostic, BuildResult};
use rolldown_plugin::{HookRenderChunkArgs, RenderBundleChunk, SharedPluginDriver};
use rolldown_sourcemap::{SourceMap, collapse_sourcemaps};
use rolldown_utils::indexmap::FxIndexMap;

use crate::{
  stages::generate_stage::minify_chunks::{ChunkMinifier, PendingChunk},
  type_alias::IndexInstantiatedChunks,
};

#[tracing::instrument(level = "debug", skip_all)]
/// Calls `renderChunk` for every chunk, followed by any `renderBundle` hooks and minification.
///
/// Without `renderBundle` hooks, a chunk starts minifying on the rayon pool as soon as its own
/// `renderChunk` hooks return, overlapping the hooks of the other chunks. The results are taken
/// only after every chunk's hooks return, so hook errors take precedence over minification errors.
/// When chunks share property names, only collecting those names starts early. The rest waits for
/// every chunk.
pub async fn render_chunks(
  plugin_driver: &SharedPluginDriver,
  assets: &mut IndexInstantiatedChunks,
  options: &SharedNormalizedBundlerOptions,
  chunk_table: &ChunkTable,
  module_table: &ModuleTable,
  minifier: Option<&Arc<ChunkMinifier>>,
) -> Result<Vec<BuildDiagnostic>> {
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
  // more than a sixteenth of the code to minify starts first: it reaches each hook first, so its
  // minification, the longest, starts first. 16 is fixed rather than the thread count, so the
  // order of calls is the same on every machine.
  const SHARES: usize = 16;
  let minified_len = |asset: &InstantiatedChunk| {
    if ChunkMinifier::should_minify(asset) { asset.content.as_bytes().len() } else { 0 }
  };
  let mut order = assets.iter_mut().enumerate().collect::<Vec<_>>();
  if minifier.is_some() && order.len() > SHARES {
    let share = order.iter().map(|(_, asset)| minified_len(asset)).sum::<usize>() / SHARES;
    // A stable sort, so the other chunks keep chunk order.
    order.sort_by_key(|(_, asset)| {
      let len = minified_len(asset);
      Reverse(if len > share { len } else { 0 })
    });
  }
  let render = order.into_iter().map(|(index, asset)| {
    let chunks = Arc::clone(&chunks);
    async move {
      let (code, sourcemaps, warnings) = plugin_driver
        .render_chunk(HookRenderChunkArgs {
          code: Arc::new(std::mem::take(&mut asset.content).try_into_inner_string()?),
          chunk: Arc::clone(
            chunks.get(&asset.ecma_meta.rendered_chunk.filename).expect("should have chunk"),
          ),
          options,
          chunk_table,
          chunk_idx: asset.originate_from,
          module_table,
          chunks,
        })
        .await?;

      Ok::<_, anyhow::Error>(RenderedChunk { index, asset, code, sourcemaps, warnings })
    }
  });

  let finish = |RenderedChunk { index, asset, code, sourcemaps, warnings }| {
    let minified = match minifier {
      Some(minifier) if ChunkMinifier::should_minify(asset) => {
        let job = MinifyJob {
          code,
          map: asset.map.take(),
          sourcemaps,
          filename: asset.preliminary_filename.to_string(),
          preserve_tdz: chunk_table[asset.originate_from].modules.iter().any(|&idx| {
            module_table[idx]
              .as_normal()
              .is_some_and(|module| module.meta.contains(EcmaViewMeta::MayReadUninitializedBinding))
          }),
          keep_imports: has_external_phase_import(
            &chunk_table[asset.originate_from],
            module_table,
            options,
          ),
        };
        let minifier = Arc::clone(minifier);
        Some(spawn_on_rayon(move || job.run(&minifier)))
      }
      _ => {
        asset.content = Arc::unwrap_or_clone(code).into();
        if let Some(map) = chain_render_chunk_sourcemaps(asset.map.as_ref(), &sourcemaps) {
          asset.map = Some(map);
        }
        None
      }
    };
    (index, warnings, minified)
  };

  let mut bundle_warnings = vec![];
  let rendered = if plugin_driver.has_render_bundle_hooks() {
    // The whole bundle must be available before minification. See internal-docs/chunk-hash/implementation.md.
    let mut rendered = try_join_all(render).await?;
    rendered.sort_unstable_by_key(|chunk| chunk.index);
    let mut bundle = rendered
      .iter_mut()
      .map(|rendered| RenderBundleChunk {
        chunk: Arc::clone(&rendered.asset.ecma_meta.rendered_chunk),
        code: std::mem::take(&mut rendered.code),
        sourcemaps: std::mem::take(&mut rendered.sourcemaps),
      })
      .collect();
    bundle_warnings =
      plugin_driver.render_bundle(options, chunk_table, module_table, &mut bundle).await?;
    rendered
      .into_iter()
      .zip(bundle)
      .map(|(mut rendered, edited)| {
        rendered.code = edited.code;
        rendered.sourcemaps = edited.sourcemaps;
        finish(rendered)
      })
      .collect::<Vec<_>>()
  } else {
    let mut rendered = try_join_all(
      render.map(|render| async move { Ok::<_, anyhow::Error>(finish(render.await?)) }),
    )
    .await?;
    // Taken in chunk order, so warnings keep their order.
    rendered.sort_unstable_by_key(|(index, ..)| *index);
    rendered
  };

  let mut warnings = vec![];
  let mut pending = vec![];
  for (index, chunk_warnings, minified) in rendered {
    if let Some(minified) = minified {
      let index = InsChunkIdx::from(index);
      match minified.await? {
        MinifyJobOutput::Minified(code, map) => {
          let asset = &mut assets[index];
          asset.content = code.into();
          asset.map = map;
        }
        MinifyJobOutput::Pending(chunk) => pending.push((index, chunk)),
      }
    }
    warnings.extend(chunk_warnings);
  }
  if let Some(minifier) = minifier
    && !pending.is_empty()
  {
    let minifier = Arc::clone(minifier);
    for (index, code, map) in spawn_on_rayon(move || minifier.minify_pending(pending)).await? {
      let asset = &mut assets[index];
      asset.content = code.into();
      asset.map = map;
    }
  }
  warnings.extend(bundle_warnings);
  Ok(warnings)
}

struct RenderedChunk<'a> {
  index: usize,
  asset: &'a mut InstantiatedChunk,
  #[expect(clippy::rc_buffer, reason = "Arc<String> lets the renderer recover owned code")]
  code: Arc<String>,
  sourcemaps: Vec<SourceMap>,
  warnings: Vec<BuildDiagnostic>,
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

/// Whether the chunk can emit an unused phase import (`import source`, or `import defer` in `esm`
/// output) of an external module. The minifier removes an unused phase import unless
/// `invalid_import_side_effects` is set, so the minifier must keep the imports of this chunk.
/// See Principle 6 of internal-docs/source-phase-imports/design.md and "External modules" of
/// internal-docs/import-defer/implementation.md.
fn has_external_phase_import(
  chunk: &Chunk,
  module_table: &ModuleTable,
  options: &SharedNormalizedBundlerOptions,
) -> bool {
  let is_esm = options.format.is_esm();
  let keep_all = options.treeshake.is_none();
  chunk.direct_imports_from_external_modules.iter().any(|(external_idx, named_imports)| {
    (keep_all || module_table[*external_idx].side_effects().has_side_effects())
      && named_imports.iter().any(|(importer, named_import)| {
        module_table[*importer].as_normal().is_some_and(|module| {
          let rec = &module.import_records[named_import.record_idx];
          rec.is_source_phase() || (is_esm && rec.is_defer_phase())
        })
      })
  })
}

/// One chunk after its render hooks: its code, its map, and the hooks' maps.
struct MinifyJob {
  #[expect(clippy::rc_buffer, reason = "Share the code with unread renderBundle getters")]
  code: Arc<String>,
  map: Option<SourceMap>,
  sourcemaps: Vec<SourceMap>,
  filename: String,
  /// Keep each import as written. See `has_external_phase_import`.
  keep_imports: bool,
  preserve_tdz: bool,
}

enum MinifyJobOutput {
  Minified(String, Option<SourceMap>),
  Pending(PendingChunk),
}

impl MinifyJob {
  fn run(self, minifier: &ChunkMinifier) -> BuildResult<MinifyJobOutput> {
    let Self { code, map, sourcemaps, filename, keep_imports, preserve_tdz } = self;
    let map = match chain_render_chunk_sourcemaps(map.as_ref(), &sourcemaps) {
      Some(chained) => Some(chained),
      None => map,
    };
    drop(sourcemaps);
    if minifier.shares_property_names() {
      let property_names = minifier.collect_property_names(&code, &filename)?;
      let chunk = PendingChunk { code, map, filename, keep_imports, preserve_tdz, property_names };
      return Ok(MinifyJobOutput::Pending(chunk));
    }
    let (code, map) = minifier.minify(code, map, &filename, keep_imports, preserve_tdz, None)?;
    Ok(MinifyJobOutput::Minified(code, map))
  }
}

/// Starts `f` on the rayon pool; the returned future yields its result. Everything `f` captured
/// is dropped before the result is sent. A panic in `f` is resumed where the result is awaited,
/// where it fails the build as any other panic does: the pool has no panic handler, so a panic in
/// a spawned job would abort the process.
#[cfg(not(target_family = "wasm"))]
pub fn spawn_on_rayon<T: Send + 'static>(
  f: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = T> {
  let (sender, receiver) = futures::channel::oneshot::channel();
  rayon::spawn(move || {
    // The receiver only goes away when the build already failed.
    let _ = sender.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)));
  });
  async move {
    match receiver.await.expect("the job always sends its result") {
      Ok(value) => value,
      Err(panic) => std::panic::resume_unwind(panic),
    }
  }
}

#[cfg(target_family = "wasm")]
fn spawn_on_rayon<T>(f: impl FnOnce() -> T) -> impl Future<Output = T> {
  std::future::ready(f())
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
  use super::spawn_on_rayon;

  #[tokio::test]
  async fn a_panic_in_a_rayon_job_reaches_the_caller() {
    let result = tokio::spawn(spawn_on_rayon(|| -> () { panic!("minifier bug") })).await;
    let panic = result.expect_err("the panic reaches the awaiting task").into_panic();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"minifier bug"));
  }
}
