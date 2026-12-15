use std::{borrow::Cow, hash::Hash, mem, path::Path};

use arcstr::ArcStr;
use futures::future::try_join_all;
use itertools::{Either, Itertools};
use oxc_index::IndexVec;
use rolldown_common::{
  Asset, HashCharacters, InsChunkIdx, InstantiatedChunk, InstantiationKind,
  NormalizedBundlerOptions, PathsOutputOption, SourceMapType, StaticImport, StrOrBytes,
};
use rolldown_error::BuildResult;
#[cfg(not(target_family = "wasm"))]
use rolldown_utils::rayon::IndexedParallelIterator;
use rolldown_utils::{
  base64::to_url_safe_base64,
  concat_string,
  hash_placeholder::{
    HASH_PLACEHOLDER_LEFT_FINDER, find_hash_placeholders, replace_placeholder_with_hash,
    visit_with_placeholders_defaulted,
  },
  rayon::{
    IntoParallelIterator, IntoParallelRefIterator, IntoParallelRefMutIterator, ParallelIterator,
  },
  rustc_hash::FxHashSetExt,
  xxhash::{encode_hash_with_base, xxhash_base64_url},
};
use rustc_hash::{FxHashMap, FxHashSet};
use xxhash_rust::xxh3::{Xxh3, Xxh3Default};

use crate::{
  chunk_graph::ChunkGraph,
  stages::link_stage::LinkStageOutput,
  type_alias::{AssetVec, IndexChunkToInstance, IndexInstantiatedChunks},
  utils::{
    chunk::aggregator_external_import_path,
    process_code_and_sourcemap::{emit_sourcemap, prepare_sourcemap, sourcemap_file_url},
  },
};

#[tracing::instrument(level = "debug", skip_all)]
pub async fn finalize_assets(
  chunk_graph: &ChunkGraph,
  link_output: &LinkStageOutput,
  mut index_instantiated_chunks: IndexInstantiatedChunks,
  index_chunk_to_instance: &IndexChunkToInstance,
  hash_characters: HashCharacters,
  options: &NormalizedBundlerOptions,
  resolved_paths: Option<&PathsOutputOption>,
) -> BuildResult<AssetVec> {
  // Prepare maps once, before hashing comments that contain map data or a map content hash.
  // Final chunk names are substituted below. See internal-docs/chunk-hash/implementation.md.
  // Static options finish on Rayon. Submit callback futures to the caller in chunk order.
  let maps = index_instantiated_chunks
    .par_iter_mut()
    .filter_map(|chunk| {
      let map = chunk.map.as_mut()?;
      let ecma_meta = &mut chunk.ecma_meta;
      let filename = chunk.preliminary_filename.as_str();
      let file_path = options.cwd.join(&options.out_dir).join(filename);
      ecma_meta.file_dir =
        file_path.parent().expect("chunk file name should have a parent").to_path_buf();
      Some(prepare_sourcemap(options, map, &ecma_meta.file_dir, filename))
    })
    .collect::<Vec<_>>();
  try_join_all(maps).await?;

  let ins_chunk_idx_by_placeholder = index_instantiated_chunks
    .iter_enumerated()
    .filter_map(|(ins_chunk_idx, ins_chunk)| {
      ins_chunk.preliminary_filename.hash_placeholder().map(move |placeholders| {
        placeholders.iter().map(move |hash_placeholder| (hash_placeholder.as_str(), ins_chunk_idx))
      })
    })
    .flatten()
    .collect::<FxHashMap<_, _>>();

  let index_direct_dependencies: IndexVec<InsChunkIdx, Vec<InsChunkIdx>> =
    index_instantiated_chunks
      .par_iter()
      .map(|asset| {
        if let StrOrBytes::Str(content) = &asset.content {
          find_hash_placeholders(content, &HASH_PLACEHOLDER_LEFT_FINDER)
            .filter_map(|(_, _, placeholder)| {
              ins_chunk_idx_by_placeholder.get(placeholder).copied()
            })
            .collect_vec()
        } else {
          vec![]
        }
      })
      .collect::<Vec<_>>()
      .into();

  let index_sourcemap_hash_placeholders: IndexVec<InsChunkIdx, Option<Vec<String>>> =
    index_instantiated_chunks
      .iter()
      .map(|chunk| {
        chunk
          .preliminary_sourcemap_filename
          .as_ref()
          .and_then(|filename| filename.hash_placeholder())
          .map(<[String]>::to_vec)
      })
      .collect::<Vec<_>>()
      .into();

  let hash_base = hash_characters.base();
  let index_standalone_content_hashes: IndexVec<InsChunkIdx, String> = index_instantiated_chunks
    .par_iter()
    .map(|chunk| {
      // Normalize rolldown-generated placeholders before hashing so the hash is stable across
      // their (transient) index drift. See `internal-docs/chunk-hash/implementation.md` for the full reasoning.
      let mut hash = match &chunk.content {
        StrOrBytes::Str(content) => {
          let mut hasher = Xxh3::default();
          visit_with_placeholders_defaulted(
            content,
            &HASH_PLACEHOLDER_LEFT_FINDER,
            |placeholder| ins_chunk_idx_by_placeholder.contains_key(placeholder),
            |bytes| hasher.update(bytes),
          );
          hash_sourcemap_comment(&mut hasher, chunk, &ins_chunk_idx_by_placeholder, options)?;
          to_url_safe_base64(hasher.digest128().to_le_bytes())
        }
        StrOrBytes::Bytes(_) => xxhash_base64_url(chunk.content.as_bytes()),
      };
      if let Some(augment_chunk_hash) = &chunk.augment_chunk_hash {
        hash.push_str(augment_chunk_hash);
        hash = xxhash_base64_url(hash.as_bytes());
      }
      Ok(hash)
    })
    .collect::<BuildResult<Vec<_>>>()?
    .into();

  let mut index_final_hashes: IndexVec<InsChunkIdx, (String, u128)> = (0
    ..index_instantiated_chunks.len())
    .into_par_iter()
    .map(|asset_idx| {
      let mut hasher = Xxh3::default();
      let asset_idx = InsChunkIdx::from(asset_idx);
      index_standalone_content_hashes[asset_idx].hash(&mut hasher);

      // Calculate this asset's transitive closure only for the duration of its hash. Retaining
      // every closure at once makes memory quadratic for output graphs with many shared chunks.
      let repeated_references =
        visit_transitive_dependencies(asset_idx, &index_direct_dependencies, |dep_id| {
          index_standalone_content_hashes[dep_id].hash(&mut hasher);
        });
      if let Some(digest) = repeated_references {
        hasher.update(&digest.to_le_bytes());
      }

      let digested = hasher.digest128();
      (encode_hash_with_base(&digested.to_le_bytes(), hash_base), digested)
    })
    .collect::<Vec<_>>()
    .into();

  deconflict_filenames(&index_instantiated_chunks, &mut index_final_hashes, hash_base);

  let chunk_hashes_by_placeholder = index_final_hashes
    .iter_enumerated()
    .filter_map(|(idx, (hash, _))| {
      index_instantiated_chunks[idx].preliminary_filename.hash_placeholder().map(|placeholders| {
        placeholders.iter().map(|placeholder| (placeholder.clone(), &hash[..placeholder.len()]))
      })
    })
    .flatten()
    .collect::<FxHashMap<_, _>>();

  let mut assets: AssetVec = index_instantiated_chunks
    .into_par_iter()
    .enumerate()
    .map(|(asset_idx, mut instantiated_chunk)| {
      let asset_idx = InsChunkIdx::from(asset_idx);

      let filename: ArcStr = replace_placeholder_with_hash(
        instantiated_chunk.preliminary_filename.as_str(),
        &chunk_hashes_by_placeholder,
        &HASH_PLACEHOLDER_LEFT_FINDER,
      )
      .into();

      // Only chunks that actually produced a map report a sourcemap filename; Rollup reports
      // `sourcemapFileName: null` otherwise.
      let preliminary_filename_str = if instantiated_chunk.map.is_some() {
        instantiated_chunk.preliminary_sourcemap_filename.as_ref().map(|f| f.as_str())
      } else {
        None
      };

      let ecma_meta = &mut instantiated_chunk.ecma_meta;
      let (_, debug_id) = index_final_hashes[asset_idx];
      ecma_meta.debug_id = debug_id;
      ecma_meta.sourcemap_filename = preliminary_filename_str.map(|str| {
        replace_placeholder_with_hash(
          str,
          &chunk_hashes_by_placeholder,
          &HASH_PLACEHOLDER_LEFT_FINDER,
        )
        .into()
      });
      if let Some(map) = &mut instantiated_chunk.map {
        let file_path = options.cwd.join(&options.out_dir).join(filename.as_str());
        ecma_meta.file_dir =
          file_path.parent().expect("chunk file name should have a parent").to_path_buf();
        // An empty filename has no basename; output validation rejects it later.
        let filename_path = Path::new(filename.as_str());
        map.set_file(filename_path.file_name().map_or(filename.as_str(), |n| n.to_str().unwrap()));
        replace_sourcemap_source_placeholders(map, &chunk_hashes_by_placeholder);
      }
      if let StrOrBytes::Str(content) = &mut instantiated_chunk.content {
        if let Cow::Owned(replaced) = replace_placeholder_with_hash(
          content,
          &chunk_hashes_by_placeholder,
          &HASH_PLACEHOLDER_LEFT_FINDER,
        ) {
          *content = replaced;
        }
      }

      instantiated_chunk.finalize(filename)
    })
    .collect::<Vec<_>>();

  let index_ins_chunk_to_filename: IndexVec<InsChunkIdx, ArcStr> =
    assets.iter().map(|ins_chunk| ins_chunk.filename.clone()).collect::<Vec<_>>().into();

  assets.par_iter_mut().for_each(|ins_chunk| {
    if let (InstantiationKind::Ecma(ecma_meta), Some(originate_from)) =
      (&mut ins_chunk.meta, ins_chunk.originate_from)
    {
      let chunk = &chunk_graph.chunk_table[originate_from];
      ecma_meta.imports = ecma_meta
        .static_imports
        .iter()
        .flat_map(|static_import| match *static_import {
          StaticImport::Chunk(importee_idx) => Either::Left(
            index_chunk_to_instance[importee_idx]
              .iter()
              .map(|importee_asset_idx| index_ins_chunk_to_filename[*importee_asset_idx].clone()),
          ),
          StaticImport::External(module_idx) => {
            Either::Right(std::iter::once(finalize_external_import_path(
              chunk_graph,
              originate_from,
              link_output,
              module_idx,
              resolved_paths,
              &chunk_hashes_by_placeholder,
            )))
          }
        })
        .collect();

      ecma_meta.dynamic_imports = chunk
        .cross_chunk_dynamic_imports
        .iter()
        .flat_map(|importee_idx| &index_chunk_to_instance[*importee_idx])
        .map(|importee_asset_idx| index_ins_chunk_to_filename[*importee_asset_idx].clone())
        .chain(chunk.dynamic_imports_from_external_modules.iter().map(|idx| {
          link_output.module_table[*idx]
            .as_external()
            .expect("dynamic_imports_from_external_modules should only contain external modules")
            .get_file_name(resolved_paths)
        }))
        .collect();
    }
  });

  finalize_sourcemaps(&mut assets, &index_sourcemap_hash_placeholders, options, hash_base)?;

  Ok(assets)
}

fn finalize_external_import_path(
  chunk_graph: &ChunkGraph,
  chunk_idx: rolldown_common::ChunkIdx,
  link_output: &LinkStageOutput,
  module_idx: rolldown_common::ModuleIdx,
  resolved_paths: Option<&PathsOutputOption>,
  chunk_hashes_by_placeholder: &FxHashMap<String, &str>,
) -> ArcStr {
  let external = link_output.module_table[module_idx]
    .as_external()
    .expect("a static import that is not a chunk should be an external module");
  aggregator_external_import_path(chunk_graph, chunk_idx, external, resolved_paths)
    .map(|path| {
      match replace_placeholder_with_hash(
        path.as_str(),
        chunk_hashes_by_placeholder,
        &HASH_PLACEHOLDER_LEFT_FINDER,
      ) {
        Cow::Borrowed(_) => path,
        Cow::Owned(replaced) => replaced.into(),
      }
    })
    .unwrap_or_else(|| external.get_file_name(resolved_paths))
}

fn hash_sourcemap_comment(
  hasher: &mut Xxh3,
  chunk: &InstantiatedChunk,
  chunks_by_placeholder: &FxHashMap<&str, InsChunkIdx>,
  options: &NormalizedBundlerOptions,
) -> BuildResult<()> {
  let (Some(map), Some(sourcemap)) = (&chunk.map, options.sourcemap) else {
    return Ok(());
  };
  if options.sourcemap_debug_ids {
    // The debug ID is derived from this hash; only its presence is an independent input.
    hasher.update(b"\n//# debugId=00000000-0000-4000-8000-000000000000");
  }
  match sourcemap {
    SourceMapType::Hidden => {}
    SourceMapType::Inline => {
      // Hash raw JSON before Base64 encoding can hide generated placeholders.
      hasher.update(b"\n//# sourceMappingURL=data:application/json,");
      visit_with_placeholders_defaulted(
        &map.to_json_string(),
        &HASH_PLACEHOLDER_LEFT_FINDER,
        |placeholder| chunks_by_placeholder.contains_key(placeholder),
        |bytes| hasher.update(bytes),
      );
    }
    SourceMapType::File => {
      let mut map_filename = chunk.preliminary_sourcemap_filename.as_ref().map_or_else(
        || Cow::Owned(concat_string!(chunk.preliminary_filename.as_str(), ".map")),
        |filename| Cow::Borrowed(filename.as_str()),
      );
      if let Some(placeholders) =
        chunk.preliminary_sourcemap_filename.as_ref().and_then(|name| name.hash_placeholder())
      {
        // The emitted map hash includes the final chunk name, which depends on this hash.
        // Use the prepared map with normalized chunk placeholders as its stable hash input.
        let mut map_hasher = Xxh3::default();
        visit_with_placeholders_defaulted(
          &map.to_json_string(),
          &HASH_PLACEHOLDER_LEFT_FINDER,
          |placeholder| chunks_by_placeholder.contains_key(placeholder),
          |bytes| map_hasher.update(bytes),
        );
        let map_hash = encode_hash_with_base(
          &map_hasher.digest128().to_le_bytes(),
          options.hash_characters.base(),
        );
        let map_hashes = placeholders
          .iter()
          .map(|placeholder| (placeholder.clone(), &map_hash[..placeholder.len()]))
          .collect();
        map_filename = Cow::Owned(
          replace_placeholder_with_hash(&map_filename, &map_hashes, &HASH_PLACEHOLDER_LEFT_FINDER)
            .into_owned(),
        );
      }
      // Normalize the raw filename before URL encoding escapes the placeholder delimiters.
      let mut normalized_filename = Vec::with_capacity(map_filename.len());
      visit_with_placeholders_defaulted(
        &map_filename,
        &HASH_PLACEHOLDER_LEFT_FINDER,
        |placeholder| chunks_by_placeholder.contains_key(placeholder),
        |bytes| normalized_filename.extend_from_slice(bytes),
      );
      let normalized_filename =
        String::from_utf8(normalized_filename).expect("placeholder normalization preserves UTF-8");
      hasher.update(b"\n//# sourceMappingURL=");
      hasher.update(sourcemap_file_url(options, &normalized_filename)?.as_bytes());
    }
  }
  Ok(())
}

fn finalize_sourcemaps(
  assets: &mut AssetVec,
  index_sourcemap_hash_placeholders: &IndexVec<InsChunkIdx, Option<Vec<String>>>,
  options: &NormalizedBundlerOptions,
  hash_base: u8,
) -> BuildResult<()> {
  // Inline sourcemaps also resolve `[hash]`: the name is still reported on the output chunk
  // even though no `.map` asset is written.
  let sourcemap_final_hashes =
    generate_sourcemap_hashes_by_idx(assets, index_sourcemap_hash_placeholders, hash_base);
  let sourcemap_hashes_by_placeholder =
    get_sourcemap_hashes_by_placeholder(&sourcemap_final_hashes, index_sourcemap_hash_placeholders)
      .collect::<FxHashMap<_, _>>();

  let derived = assets
    .par_iter_mut()
    .map(|asset| -> BuildResult<_> {
      let InstantiationKind::Ecma(meta) = &mut asset.meta else {
        return Ok(None);
      };
      if let Some(filename) = &mut meta.sourcemap_filename
        && let Cow::Owned(replaced) = replace_placeholder_with_hash(
          filename,
          &sourcemap_hashes_by_placeholder,
          &HASH_PLACEHOLDER_LEFT_FINDER,
        )
      {
        *filename = replaced;
      }

      let mut code = mem::take(&mut asset.content).try_into_string()?;
      let emitted = if let Some(map) = &mut asset.map {
        let filename = meta
          .sourcemap_filename
          .as_deref()
          .map_or_else(|| Cow::Owned(concat_string!(asset.filename, ".map")), Cow::Borrowed);
        emit_sourcemap(options, &mut code, map, &filename, meta.debug_id)?
      } else {
        None
      };
      asset.content = code.into();
      Ok(emitted.map(|map| {
        if meta.sourcemap_filename.is_none() {
          meta.sourcemap_filename = Some(map.filename.to_string());
        }
        Asset {
          originate_from: None,
          filename: map.filename,
          content: map.source,
          map: None,
          meta: InstantiationKind::Sourcemap(Box::new(rolldown_common::SourcemapAssetMeta {
            names: map.names,
            original_file_names: map.original_file_names,
          })),
        }
      }))
    })
    .collect::<Vec<_>>();

  // Keep emitted assets and the first reported error in chunk order.
  for map in derived {
    assets.extend(map?);
  }
  Ok(())
}

fn replace_sourcemap_source_placeholders(
  map: &mut rolldown_sourcemap::SourceMap,
  chunk_hashes_by_placeholder: &FxHashMap<String, &str>,
) {
  // A callback may have included the preliminary map path in a source path.
  if map.get_sources().flatten().any(|source| source.contains("!~{")) {
    let sources = map
      .get_sources()
      .map(|source| {
        source.map(|source| {
          replace_placeholder_with_hash(
            source,
            chunk_hashes_by_placeholder,
            &HASH_PLACEHOLDER_LEFT_FINDER,
          )
          .into_owned()
        })
      })
      .collect_vec();
    map.set_sources(sources);
  }
}

fn generate_sourcemap_hashes_by_idx(
  assets: &AssetVec,
  index_sourcemap_hash_placeholders: &IndexVec<InsChunkIdx, Option<Vec<String>>>,
  hash_base: u8,
) -> Vec<(InsChunkIdx, String)> {
  assets
    .par_iter()
    .enumerate()
    .filter_map(|(idx, asset)| {
      let idx = InsChunkIdx::from(idx);
      let (Some(map), InstantiationKind::Ecma(_)) = (&asset.map, &asset.meta) else {
        return None;
      };
      index_sourcemap_hash_placeholders[idx].as_ref()?;
      let mut hasher = Xxh3::default();
      hasher.update(map.to_json_string().as_bytes());
      let hash = encode_hash_with_base(&hasher.digest128().to_le_bytes(), hash_base);
      Some((idx, hash))
    })
    .collect()
}

fn get_sourcemap_hashes_by_placeholder<'a>(
  sourcemap_final_hashes: &'a [(InsChunkIdx, String)],
  index_sourcemap_hash_placeholders: &IndexVec<InsChunkIdx, Option<Vec<String>>>,
) -> impl Iterator<Item = (String, &'a str)> {
  sourcemap_final_hashes
    .iter()
    .filter_map(|(idx, hash)| {
      index_sourcemap_hash_placeholders[*idx].as_ref().map(|placeholders| {
        placeholders.iter().map(|placeholder| (placeholder.clone(), &hash[..placeholder.len()]))
      })
    })
    .flatten()
}

// Bound the memory retained by each thread even when the walk records many repeated references.
const REPEATED_REFERENCE_BATCH_BYTES: usize = 682 * 3 * size_of::<u32>();

const UNVISITED: u32 = u32::MAX;

#[derive(Default)]
struct TransitiveDepsScratch {
  /// Each chunk's number in the current walk, indexed by `InsChunkIdx`; all `UNVISITED` between walks.
  ordinals: Vec<u32>,
  /// Visited chunks in order, starting with the root.
  touched: Vec<InsChunkIdx>,
  /// Explicit DFS stack of `(chunk, next direct dependency to inspect)`.
  stack: Vec<(InsChunkIdx, usize)>,
  repeated_refs: Vec<u8>,
}

thread_local! {
  static TRANSITIVE_DEPS_SCRATCH: std::cell::RefCell<TransitiveDepsScratch> =
    std::cell::RefCell::default();
}

/// Visits each transitive dependency once, excluding the root, in depth-first preorder.
/// Returns a digest of repeated references when there are any.
///
/// This is called once per output chunk, so it reuses per-thread scratch storage and clears only
/// the entries it touched: hashing each closure into a fresh ordered hash set dominated
/// finalization for graphs with thousands of chunks sharing large common dependencies.
fn visit_transitive_dependencies(
  index: InsChunkIdx,
  index_direct_dependencies: &IndexVec<InsChunkIdx, Vec<InsChunkIdx>>,
  mut visit: impl FnMut(InsChunkIdx),
) -> Option<u128> {
  TRANSITIVE_DEPS_SCRATCH.with_borrow_mut(|scratch| {
    let TransitiveDepsScratch { ordinals, touched, stack, repeated_refs } = scratch;
    if ordinals.len() < index_direct_dependencies.len() {
      ordinals.resize(index_direct_dependencies.len(), UNVISITED);
    }
    let mut repeated_hasher = None;
    ordinals[index.index()] = 0;
    touched.push(index);
    stack.push((index, 0));
    while let Some(top) = stack.last_mut() {
      let (current, next) = *top;
      let Some(&dep) = index_direct_dependencies[current].get(next) else {
        stack.pop();
        continue;
      };
      top.1 += 1;
      let dep_ordinal = ordinals[dep.index()];
      if dep_ordinal == UNVISITED {
        ordinals[dep.index()] =
          u32::try_from(touched.len()).expect("chunk count should fit in u32");
        touched.push(dep);
        visit(dep);
        stack.push((dep, 0));
      } else {
        let hasher = repeated_hasher.get_or_insert_with(|| {
          repeated_refs.reserve_exact(REPEATED_REFERENCE_BATCH_BYTES);
          Xxh3Default::new()
        });
        // Encode fixed-width fields so WASI and native builds hash the same bytes.
        let position = u32::try_from(next).expect("chunk reference position should fit in u32");
        for field in [ordinals[current.index()], position, dep_ordinal] {
          repeated_refs.extend_from_slice(&field.to_le_bytes());
        }
        if repeated_refs.len() == REPEATED_REFERENCE_BATCH_BYTES {
          hasher.update(repeated_refs);
          repeated_refs.clear();
        }
      }
    }
    for idx in touched.drain(..) {
      ordinals[idx.index()] = UNVISITED;
    }
    repeated_hasher.map(|mut hasher| {
      hasher.update(repeated_refs);
      repeated_refs.clear();
      hasher.digest128()
    })
  })
}

/// Walks chunks in a deterministic order and rehashes any chunk whose resolved file name would
/// collide with a previously assigned one. Comparison is case-insensitive so the output is safe
/// to write on case-insensitive filesystems (macOS HFS+, Windows NTFS).
///
/// Mirrors Rollup's `generateFinalHashes` rehash loop.
fn deconflict_filenames(
  index_instantiated_chunks: &IndexInstantiatedChunks,
  index_final_hashes: &mut IndexVec<InsChunkIdx, (String, u128)>,
  hash_base: u8,
) {
  let mut taken: FxHashSet<String> = FxHashSet::with_capacity(index_instantiated_chunks.len());
  for (asset_idx, chunk) in index_instantiated_chunks.iter_enumerated() {
    let preliminary_filename = chunk.preliminary_filename.as_str();
    let Some(placeholders) = chunk.preliminary_filename.hash_placeholder() else {
      taken.insert(preliminary_filename.to_lowercase());
      continue;
    };
    loop {
      let candidate =
        resolve_filename(preliminary_filename, placeholders, &index_final_hashes[asset_idx].0);
      if taken.insert(candidate.to_lowercase()) {
        break;
      }
      index_final_hashes[asset_idx] = rehash(&index_final_hashes[asset_idx].0, hash_base);
    }
  }
}

fn resolve_filename(preliminary_filename: &str, placeholders: &[String], hash_str: &str) -> String {
  let mut result = preliminary_filename.to_string();
  for placeholder in placeholders {
    result = result.replace(placeholder.as_str(), &hash_str[..placeholder.len()]);
  }
  result
}

fn rehash(prev_hash_str: &str, hash_base: u8) -> (String, u128) {
  let mut hasher = Xxh3::default();
  hasher.update(prev_hash_str.as_bytes());
  let digest = hasher.digest128();
  (encode_hash_with_base(&digest.to_le_bytes(), hash_base), digest)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A recursive reference traversal with the root already visited.
  fn reference(
    index: InsChunkIdx,
    deps: &IndexVec<InsChunkIdx, Vec<InsChunkIdx>>,
  ) -> Vec<InsChunkIdx> {
    fn traverse(
      index: InsChunkIdx,
      deps: &IndexVec<InsChunkIdx, Vec<InsChunkIdx>>,
      out: &mut Vec<InsChunkIdx>,
    ) {
      for dep in &deps[index] {
        if !out.contains(dep) {
          out.push(*dep);
          traverse(*dep, deps, out);
        }
      }
    }
    let mut out = vec![index];
    traverse(index, deps, &mut out);
    out.remove(0);
    out
  }

  fn graph(edges: &[&[usize]]) -> IndexVec<InsChunkIdx, Vec<InsChunkIdx>> {
    edges.iter().map(|deps| deps.iter().map(|&d| InsChunkIdx::from(d)).collect()).collect()
  }

  fn dependency_walk(
    root: InsChunkIdx,
    deps: &IndexVec<InsChunkIdx, Vec<InsChunkIdx>>,
  ) -> (Vec<InsChunkIdx>, Option<u128>) {
    let mut visited = vec![];
    let digest = visit_transitive_dependencies(root, deps, |dep| visited.push(dep));
    (visited, digest)
  }

  fn digest_records(records: &[[u32; 3]]) -> Option<u128> {
    (!records.is_empty()).then(|| {
      let bytes: Vec<_> = records.iter().flatten().flat_map(|field| field.to_le_bytes()).collect();
      xxhash_rust::xxh3::xxh3_128(&bytes)
    })
  }

  #[test]
  fn transitive_dependencies_match_recursive_preorder() {
    let graphs = [
      // diamond with shared tail
      graph(&[&[1, 2], &[3], &[3, 4], &[4], &[]]),
      // cycle back to the root and a self loop
      graph(&[&[1], &[2, 1], &[0, 3], &[]]),
      // isolated and empty nodes
      graph(&[&[], &[0], &[]]),
      // dependency order is not index order
      graph(&[&[4, 2, 3], &[0], &[4], &[2, 1], &[]]),
    ];
    for deps in &graphs {
      // Traverse every root twice to check that per-thread scratch is reset between calls.
      for _ in 0..2 {
        for root in deps.indices() {
          let (actual, _) = dependency_walk(root, deps);
          assert_eq!(actual, reference(root, deps), "root {root:?}");
        }
      }
    }
  }

  fn assert_repeated_references(
    deps: &IndexVec<InsChunkIdx, Vec<InsChunkIdx>>,
    expected: &[&[[u32; 3]]],
  ) {
    assert_eq!(deps.len(), expected.len());
    for _ in 0..2 {
      for (root, records) in deps.indices().zip(expected) {
        let digest = visit_transitive_dependencies(root, deps, |_| {});
        assert_eq!(digest, digest_records(records), "root {root:?}, records {records:?}");
      }
    }
  }

  #[test]
  fn transitive_dependencies_record_repeated_references() {
    // The diamond visits 0, 1, 3, 2, 4. Chunk 4 is first visited after the first repeat.
    assert_repeated_references(
      &graph(&[&[1, 2, 4, 4], &[3], &[3], &[], &[]]),
      &[&[[3, 0, 2], [0, 3, 4]], &[], &[], &[], &[]],
    );
    assert_repeated_references(&graph(&[&[1], &[0]]), &[&[[1, 0, 0]], &[[1, 0, 0]]]);
    assert_repeated_references(&graph(&[&[0]]), &[&[[0, 0, 0]]]);
    assert_repeated_references(
      &graph(&[&[1], &[2], &[1]]),
      &[&[[2, 0, 1]], &[[1, 0, 0]], &[[1, 0, 0]]],
    );

    let repeat_a = graph(&[&[1, 2, 1], &[], &[]]);
    let repeat_b = graph(&[&[1, 2, 2], &[], &[]]);
    assert_repeated_references(&repeat_a, &[&[[0, 2, 1]], &[], &[]]);
    assert_repeated_references(&repeat_b, &[&[[0, 2, 2]], &[], &[]]);
    let root = InsChunkIdx::from(0);
    assert_ne!(dependency_walk(root, &repeat_a).1, dependency_walk(root, &repeat_b).1);
    assert_repeated_references(&graph(&[&[1, 2], &[], &[]]), &[&[], &[], &[]]);
  }

  #[test]
  fn transitive_dependencies_hash_repeated_references_in_fixed_batches() {
    let batch = REPEATED_REFERENCE_BATCH_BYTES / (3 * size_of::<u32>());
    let root = InsChunkIdx::from(0);
    for count in [batch - 1, batch, batch + 1, 3 * batch + 17] {
      let deps = graph(&[&vec![0; count]]);
      let records: Vec<_> = (0_u32..).take(count).map(|position| [0, position, 0]).collect();
      assert_eq!(visit_transitive_dependencies(root, &deps, |_| {}), digest_records(&records));
      TRANSITIVE_DEPS_SCRATCH.with_borrow(|scratch| {
        assert_eq!(scratch.repeated_refs.len(), 0);
        assert!(scratch.repeated_refs.capacity() <= REPEATED_REFERENCE_BATCH_BYTES);
      });
    }
  }

  #[test]
  fn transitive_dependencies_handle_deep_chain_on_small_stack() {
    let n = 200_000;
    let deps: IndexVec<InsChunkIdx, Vec<InsChunkIdx>> =
      (0..n).map(|i| if i + 1 < n { vec![InsChunkIdx::from(i + 1)] } else { vec![] }).collect();
    // A recursive traversal overflows this stack long before the end of the chain.
    let count = std::thread::Builder::new()
      .stack_size(256 * 1024)
      .spawn(move || {
        let mut count = 0;
        let digest = visit_transitive_dependencies(InsChunkIdx::from(0), &deps, |_| count += 1);
        assert!(digest.is_none());
        count
      })
      .unwrap()
      .join()
      .unwrap();
    assert_eq!(count, n - 1);
  }
}
