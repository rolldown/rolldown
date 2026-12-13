use std::{cmp::Reverse, future::Future, sync::Arc};

use anyhow::Result;
use arcstr::ArcStr;
use futures::future::try_join_all;
use rolldown_common::{
  Chunk, ChunkTable, InsChunkIdx, InstantiatedChunk, ModuleTable, RollupRenderedChunk,
  SharedNormalizedBundlerOptions,
};
use rolldown_error::{BuildDiagnostic, BuildResult};
use rolldown_plugin::{HookRenderChunkArgs, SharedPluginDriver};
use rolldown_sourcemap::{SourceMap, collapse_sourcemaps};
use rolldown_utils::indexmap::FxIndexMap;
use rustc_hash::FxHashMap;

use crate::{
  ecmascript::ecma_generator::is_unminified_chunk_enclosed_in_strict_scope,
  stages::generate_stage::minify_chunks::ChunkMinifier, type_alias::IndexInstantiatedChunks,
  types::generator::DeferredWriteStrictCheck,
};

#[tracing::instrument(level = "debug", skip_all)]
/// Calls `renderChunk` for every chunk, then minifies each chunk when `minifier` is given.
///
/// A chunk's minification starts on the rayon pool as soon as its own `renderChunk` hooks
/// return, so it overlaps the hooks of the other chunks, which run one at a time on the main
/// thread when they are JavaScript hooks. The results are taken only after every chunk's hooks
/// have returned, so an error from a hook is reported before an error from minification.
pub async fn render_chunks(
  plugin_driver: &SharedPluginDriver,
  assets: &mut IndexInstantiatedChunks,
  options: &SharedNormalizedBundlerOptions,
  chunk_table: &ChunkTable,
  module_table: &ModuleTable,
  minifier: Option<&Arc<ChunkMinifier>>,
  deferred_write_checks: &mut FxHashMap<InsChunkIdx, DeferredWriteStrictCheck>,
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
  let mut rendered = try_join_all(order.into_iter().map(|(index, asset)| {
    let chunks = Arc::clone(&chunks);
    let mut deferred_check = deferred_write_checks.remove(&InsChunkIdx::from(index));
    async move {
      let pre_render_code = std::mem::take(&mut asset.content).try_into_inner_string()?;
      let pre_render_meta = deferred_check.as_ref().map(|check| {
        let orig_module_code = check
          .module_byte_range
          .as_ref()
          .and_then(|range| pre_render_code.get(range.clone()))
          .filter(|slice| !slice.is_empty())
          .map(str::to_owned);
        (xxhash_rust::xxh3::xxh3_128(pre_render_code.as_bytes()), orig_module_code)
      });

      let (code, sourcemaps, chunk_warnings) = plugin_driver
        .render_chunk(HookRenderChunkArgs {
          code: Arc::new(pre_render_code),
          chunk: Arc::clone(
            chunks.get(&asset.ecma_meta.rendered_chunk.filename).expect("should have chunk"),
          ),
          options,
          chunk_table,
          module_table,
          chunks,
        })
        .await?;

      let will_minify = minifier.is_some() && ChunkMinifier::should_minify(asset);
      if let (Some(check), Some((pre_hash, orig_module_code))) =
        (&mut deferred_check, pre_render_meta)
      {
        let unchanged_by_hook = xxhash_rust::xxh3::xxh3_128(code.as_bytes()) == pre_hash;
        if unchanged_by_hook && check.initially_strict && !will_minify {
          deferred_check = None;
        } else {
          check.code_modified = !unchanged_by_hook || will_minify;
          if !unchanged_by_hook {
            check.module_byte_range = orig_module_code.as_deref().and_then(|module_code| {
              let start = code.find(module_code)?;
              (code.rfind(module_code) == Some(start)).then_some(start..start + module_code.len())
            });
          }
          if will_minify || check.module_byte_range.is_none() {
            check.strict_inner_before_minify = is_unminified_chunk_enclosed_in_strict_scope(
              options.format,
              &code,
              check.module_byte_range.clone(),
              &check.writes,
            );
          }
          if will_minify {
            check.module_byte_range = None;
          }
        }
      }

      let minified = match minifier {
        Some(minifier) if will_minify => {
          let job = MinifyJob {
            code,
            map: asset.map.take(),
            sourcemaps,
            filename: asset.preliminary_filename.to_string(),
            keep_imports: has_external_source_import(
              &chunk_table[asset.originate_from],
              module_table,
            ),
          };
          let minifier = Arc::clone(minifier);
          Some(spawn_on_rayon(move || job.run(&minifier)))
        }
        _ => {
          asset.content = code.into();
          if let Some(map) = chain_render_chunk_sourcemaps(asset.map.as_ref(), &sourcemaps) {
            asset.map = Some(map);
          }
          None
        }
      };
      Ok::<_, anyhow::Error>((index, chunk_warnings, minified, deferred_check))
    }
  }))
  .await?;

  // Taken in chunk order, so warnings keep their order.
  rendered.sort_unstable_by_key(|(index, ..)| *index);
  let mut warnings = vec![];
  for (index, chunk_warnings, minified, deferred_check) in rendered {
    let ins_idx = InsChunkIdx::from(index);
    if let Some(minified) = minified {
      let (code, map) = minified.await?;
      let asset = &mut assets[ins_idx];
      asset.content = code.into();
      asset.map = map;
    }
    if let Some(check) = deferred_check {
      deferred_write_checks.insert(ins_idx, check);
    }
    warnings.extend(chunk_warnings);
  }
  Ok(warnings)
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

/// Whether the chunk imports an external in the source phase. The minifier removes an unused
/// `import source`, but Rolldown keeps it as Rollup keeps `import 'ext'` (Principle 6 of
/// internal-docs/source-phase-imports/design.md), so the minifier must keep the imports of this
/// chunk.
fn has_external_source_import(chunk: &Chunk, module_table: &ModuleTable) -> bool {
  chunk
    .direct_imports_from_external_modules
    .iter()
    .flat_map(|(_, named_imports)| named_imports)
    .any(|(importer, named_import)| {
      module_table[*importer]
        .as_normal()
        .is_some_and(|module| module.import_records[named_import.record_idx].is_source_phase())
    })
}

/// One chunk after its `renderChunk` hooks: its code, its map, and the hooks' maps.
struct MinifyJob {
  code: String,
  map: Option<SourceMap>,
  sourcemaps: Vec<SourceMap>,
  filename: String,
  /// Keep each import as written. See `has_external_source_import`.
  keep_imports: bool,
}

impl MinifyJob {
  fn run(self, minifier: &ChunkMinifier) -> BuildResult<(String, Option<SourceMap>)> {
    let Self { code, map, sourcemaps, filename, keep_imports } = self;
    let map = match chain_render_chunk_sourcemaps(map.as_ref(), &sourcemaps) {
      Some(chained) => Some(chained),
      None => map,
    };
    drop(sourcemaps);
    minifier.minify(code, map, &filename, keep_imports)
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
