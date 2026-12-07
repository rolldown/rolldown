use std::path::Path;

use self::render_chunk_exports::get_chunk_export_names;
use arcstr::ArcStr;
use rolldown_common::{
  Chunk, ChunkIdx, ChunkKind, ChunkMeta, ExternalModule, ModuleId, ModuleIdx, PathsOutputOption,
  PreserveEntrySignatures, RenderedModule, RollupPreRenderedChunk, RollupRenderedChunk,
  SharedNormalizedBundlerOptions, StaticImport,
};
use rolldown_std_utils::relative_path_as_js_specifier;
use rolldown_utils::concat_string;
use rustc_hash::FxHashMap;

use crate::{
  chunk_graph::ChunkGraph, stages::link_stage::LinkStageOutput, types::generator::GenerateContext,
};

pub mod conflict_resolver;
pub mod deconflict_chunk_symbols;
pub mod determine_export_mode;
pub mod finalize_chunks;
pub mod namespace_marker;
pub mod render_chunk_exports;
pub mod validate_options_for_multi_chunk_output;

pub fn generate_pre_rendered_chunk(
  chunk: &Chunk,
  chunk_name: &ArcStr,
  graph: &LinkStageOutput,
) -> RollupPreRenderedChunk {
  let is_entry = matches!(&chunk.kind, ChunkKind::EntryPoint { meta, .. } if meta.intersects(ChunkMeta::UserDefinedEntry | ChunkMeta::EmittedChunk));
  let is_dynamic_entry = matches!(&chunk.kind, ChunkKind::EntryPoint { meta, .. } if !meta.intersects(ChunkMeta::UserDefinedEntry | ChunkMeta::EmittedChunk));

  RollupPreRenderedChunk {
    name: chunk_name.clone(),
    is_entry,
    is_dynamic_entry,
    facade_module_id: match &chunk.kind {
      ChunkKind::EntryPoint { module, .. } => {
        Some(graph.module_table[*module].id().as_str().into())
      }
      ChunkKind::Common => None,
    },
    module_ids: chunk
      .modules
      .iter()
      .map(|id| graph.module_table[*id].id().as_str().into())
      .collect(),
    exports: get_chunk_export_names(chunk, graph),
  }
}

pub fn generate_rendered_chunk(
  chunk: &GenerateContext<'_>,
  render_modules: FxHashMap<ModuleId, RenderedModule>,
  static_imports: &[StaticImport],
) -> RollupRenderedChunk {
  let GenerateContext { chunk_idx, chunk_graph, chunk, link_output, resolved_paths, .. } = chunk;
  let pre_rendered_chunk =
    chunk.pre_rendered_chunk.as_ref().expect("Should have pre-rendered chunk");
  RollupRenderedChunk {
    originate_from: *chunk_idx,
    name: pre_rendered_chunk.name.clone(),
    is_entry: pre_rendered_chunk.is_entry,
    is_dynamic_entry: pre_rendered_chunk.is_dynamic_entry,
    facade_module_id: pre_rendered_chunk.facade_module_id.clone(),
    module_ids: pre_rendered_chunk.module_ids.clone(),
    exports: pre_rendered_chunk.exports.clone(),
    filename: chunk
      .preliminary_filename
      .as_deref()
      .expect("should have preliminary_filename")
      .clone(),
    modules: render_modules.into(),
    imports: static_imports
      .iter()
      .map(|static_import| match *static_import {
        StaticImport::Chunk(chunk_idx) => chunk_graph.chunk_table[chunk_idx]
          .preliminary_filename
          .as_deref()
          .expect("should have preliminary_filename")
          .clone(),
        StaticImport::External(module_idx) => {
          let external = link_output.module_table[module_idx]
            .as_external()
            .expect("a static import that is not a chunk should be an external module");
          aggregator_external_import_path(chunk_graph, *chunk_idx, external, *resolved_paths)
            .unwrap_or_else(|| external.get_file_name(*resolved_paths))
        }
      })
      .collect(),
    dynamic_imports: chunk
      .cross_chunk_dynamic_imports
      .iter()
      .map(|id| {
        chunk_graph.chunk_table[*id]
          .preliminary_filename
          .as_deref()
          .expect("should have preliminary_filename")
          .clone()
      })
      .chain(chunk.dynamic_imports_from_external_modules.iter().map(|idx| {
        link_output.module_table[*idx]
          .as_external()
          .expect("dynamic_imports_from_external_modules should only contain external modules")
          .get_file_name(*resolved_paths)
      }))
      .collect(),
  }
}

pub fn normalize_preserve_entry_signature(
  overrode_preserve_entry_signature_map: &FxHashMap<ModuleIdx, PreserveEntrySignatures>,
  options: &SharedNormalizedBundlerOptions,
  module_idx: ModuleIdx,
) -> PreserveEntrySignatures {
  overrode_preserve_entry_signature_map
    .get(&module_idx)
    .copied()
    .unwrap_or(options.preserve_entry_signatures)
}

/// Whether an external specifier is chunk-relative (`.`, `..`, `./...`, `../...`).
pub fn is_relative_external_specifier(specifier: &str) -> bool {
  let path_part = specifier.find(['?', '#']).map_or(specifier, |idx| &specifier[..idx]);
  path_part == "."
    || path_part == ".."
    || path_part.starts_with("./")
    || path_part.starts_with("../")
}

/// Rebases a chunk-relative external specifier for an aggregator chunk by prepending the
/// directory prefix without normalizing the specifier (preserving `%2e`, queries, and hashes).
pub fn aggregator_external_import_path(
  chunk_graph: &ChunkGraph,
  chunk_idx: ChunkIdx,
  external: &ExternalModule,
  resolved_paths: Option<&PathsOutputOption>,
) -> Option<ArcStr> {
  let origin_idx = *chunk_graph.external_star_aggregator_origins.get(&chunk_idx)?;
  if external.need_renormalize_render_path {
    return None;
  }
  let raw = external.get_file_name(resolved_paths);
  if !is_relative_external_specifier(raw.as_str()) {
    return Some(raw);
  }
  let origin_dir = Path::new(
    chunk_graph.chunk_table[origin_idx]
      .absolute_preliminary_filename
      .as_deref()
      .expect("origin chunk should have absolute_preliminary_filename"),
  )
  .parent()
  .expect("origin chunk filename should have a parent");
  let agg_dir = Path::new(
    chunk_graph.chunk_table[chunk_idx]
      .absolute_preliminary_filename
      .as_deref()
      .expect("chunk should have absolute_preliminary_filename"),
  )
  .parent()
  .expect("chunk filename should have a parent");
  if origin_dir == agg_dir {
    return Some(raw);
  }
  let prefix = relative_path_as_js_specifier(origin_dir, agg_dir);
  let rest = raw.strip_prefix("./").unwrap_or(raw.as_str());
  Some(concat_string!(prefix, "/", rest).into())
}
