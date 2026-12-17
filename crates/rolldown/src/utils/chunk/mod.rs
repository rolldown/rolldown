use self::render_chunk_exports::get_chunk_export_names;
use arcstr::ArcStr;
use rolldown_common::{
  Chunk, ChunkKind, ChunkMeta, ExternalModule, FileEmitter, ModuleId, ModuleIdx, PathsOutputOption,
  PreserveEntrySignatures, RenderedModule, RollupPreRenderedChunk, RollupRenderedChunk,
  SharedNormalizedBundlerOptions, StaticImport,
};
use rolldown_plugin_source_phase_wasm::SOURCE_PHASE_WASM_PREFIX;
use rustc_hash::FxHashMap;

use crate::{stages::link_stage::LinkStageOutput, types::generator::GenerateContext};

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
  let GenerateContext {
    chunk_idx,
    chunk_graph,
    chunk,
    link_output,
    plugin_driver,
    resolved_paths,
    ..
  } = chunk;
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
        StaticImport::External(module_idx) => link_output.module_table[module_idx]
          .as_external()
          .expect("a static import that is not a chunk should be an external module")
          .get_file_name(*resolved_paths),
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
        let external = link_output.module_table[*idx]
          .as_external()
          .expect("dynamic_imports_from_external_modules should only contain external modules");
        external_dynamic_import_file_name(external, *resolved_paths, &plugin_driver.file_emitter)
      }))
      .collect(),
  }
}

/// Resolves the filename published in `chunk.dynamicImports` for an external dynamic import.
/// Builtin `preserve` / `default-import` wasm source imports point at an internal placeholder id
/// (`__ROLLDOWN_SOURCE_PHASE_WASM__#<ref>`); map that placeholder to the emitted asset filename so
/// `renderChunk`, `generateBundle`, and returned chunks expose the actual output file.
pub fn external_dynamic_import_file_name(
  external: &ExternalModule,
  resolved_paths: Option<&PathsOutputOption>,
  file_emitter: &FileEmitter,
) -> ArcStr {
  if let Some(reference_id) = external.name.strip_prefix(SOURCE_PHASE_WASM_PREFIX)
    && let Ok(filename) = file_emitter.get_file_name(reference_id)
  {
    return filename;
  }
  external.get_file_name(resolved_paths)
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
