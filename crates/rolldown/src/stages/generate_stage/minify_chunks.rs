use std::{
  collections::BTreeMap,
  sync::{Arc, Mutex, OnceLock, PoisonError},
};

use oxc::{
  codegen::{self, CodegenOptions, CommentOptions},
  minifier::MinifierOptions as OxcMinifierOptions,
};
use oxc_allocator::AllocatorPool;
use rolldown_common::{
  ChunkIdx, InstantiatedChunk, MinifyOptions, ModuleTable, NormalizedBundlerOptions, Output,
  RollupRenderedChunk,
};
use rolldown_ecmascript::EcmaCompiler;
use rolldown_error::{BuildDiagnostic, BuildResult, InvalidOptionType};
use rolldown_sourcemap::{SourceMap, collapse_sourcemaps};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  type_alias::IndexInstantiatedChunks,
  types::generator::GenerateContext,
  utils::render_chunks::{AfterRenderChunk, chain_render_chunk_sourcemaps},
};

use super::{
  GenerateStage,
  chunk_ast_dce::{FinalTextSource, PendingChunk},
};

/// Minifies each chunk that was not optimized before the render hooks, as soon as its own
/// `renderChunk` hooks return (`render_chunks`): a retained AST is assembled and optimized, and
/// actual hook or addon text enters the optimizer through `optimize_final_text`.
/// See internal-docs/chunk-ast-minify/implementation.md ("Render hooks").
pub(super) struct ChunkMinifier<'a, C> {
  options: &'a NormalizedBundlerOptions,
  module_table: &'a ModuleTable,
  compress: bool,
  minify_options: &'a OxcMinifierOptions,
  remove_whitespace: bool,
  ascii_only: bool,
  /// Chunks optimized on their AST before rendering.
  optimized: FxHashSet<ChunkIdx>,
  /// Chunks whose rendered text enters the optimizer (addons, or glue the AST path does not build).
  rendered_text: FxHashSet<ChunkIdx>,
  /// Retained ASTs, each taken by its chunk's job. Owners are `Send`, not `Sync`; no AST is shared
  /// across jobs.
  pending: FxHashMap<ChunkIdx, Mutex<Option<PendingChunk>>>,
  /// Rebuilds the chunk's generate context for post-hook assembly.
  make_ctx: C,
  property_mangle_cache: OnceLock<oxc::minifier::ManglePropertyCache>,
  /// Final module metadata of retained ASTs, published after `augmentChunkHash`, which receives
  /// the preliminary snapshots.
  final_metadata: Mutex<Vec<(ChunkIdx, Arc<RollupRenderedChunk>)>>,
  allocator_pool: AllocatorPool,
}

impl<'a, C> ChunkMinifier<'a, C>
where
  C: Fn(ChunkIdx) -> GenerateContext<'a> + Sync,
{
  /// `None` when minification is disabled. Fails when properties are mangled across chunks.
  #[expect(clippy::too_many_arguments)]
  pub(super) fn new(
    options: &'a NormalizedBundlerOptions,
    module_table: &'a ModuleTable,
    chunks: &IndexInstantiatedChunks,
    optimized: FxHashSet<ChunkIdx>,
    property_cache: Option<oxc::minifier::ManglePropertyCache>,
    pending: FxHashMap<ChunkIdx, PendingChunk>,
    rendered_text: FxHashSet<ChunkIdx>,
    make_ctx: C,
  ) -> BuildResult<Option<Self>> {
    let Some((compress, minify_options, remove_whitespace, ascii_only)) =
      chunk_minify_options(&options.minify)
    else {
      return Ok(None);
    };
    if minify_options.mangle_properties.is_some()
      && chunks.iter().filter(|chunk| is_minifiable_ecma_chunk(chunk)).take(2).count() > 1
    {
      return Err(
        BuildDiagnostic::invalid_option(InvalidOptionType::ManglePropertiesWithMultipleChunks)
          .into(),
      );
    }
    let property_mangle_cache = OnceLock::new();
    if let Some(cache) = property_cache {
      property_mangle_cache.set(cache).expect("only one property-mangled chunk is permitted");
    }
    Ok(Some(Self {
      options,
      module_table,
      compress,
      minify_options,
      remove_whitespace,
      ascii_only,
      optimized,
      rendered_text,
      pending: pending.into_iter().map(|(idx, owner)| (idx, Mutex::new(Some(owner)))).collect(),
      make_ctx,
      property_mangle_cache,
      final_metadata: Mutex::new(vec![]),
      allocator_pool: AllocatorPool::new(rayon::current_num_threads()),
    }))
  }

  /// Checks that every minifiable chunk had an admitted input, publishes the final metadata of
  /// retained ASTs and returns the property mangle cache. Runs after `augmentChunkHash`.
  pub(super) fn finish(
    self,
    chunks: &mut IndexInstantiatedChunks,
  ) -> BuildResult<Option<BTreeMap<String, Option<String>>>> {
    if let Some((idx, _)) = self
      .pending
      .iter()
      .find(|(_, slot)| slot.lock().unwrap_or_else(PoisonError::into_inner).is_some())
    {
      return Err(
        BuildDiagnostic::unhandleable_error(anyhow::anyhow!(
          "missing pending output for chunk {}",
          idx.raw()
        ))
        .into(),
      );
    }
    for chunk in chunks.iter() {
      if !is_minifiable_ecma_chunk(chunk) || self.wants(chunk) {
        continue;
      }
      if !self.optimized.contains(&chunk.originate_from) {
        return Err(
          BuildDiagnostic::unhandleable_error(anyhow::anyhow!(
            "chunk AST pipeline has no admitted input for {:?}",
            chunk.preliminary_filename
          ))
          .into(),
        );
      }
      #[cfg(feature = "testing")]
      super::chunk_ast_dce::record_coverage(
        self.options,
        "late_minify",
        "skipped_ast",
        Some(chunk.preliminary_filename.as_str()),
      );
    }
    let final_metadata = self.final_metadata.into_inner().unwrap_or_else(PoisonError::into_inner);
    if !final_metadata.is_empty() {
      let mut final_metadata: FxHashMap<_, _> = final_metadata.into_iter().collect();
      for chunk in chunks.iter_mut() {
        if let Some(rendered) = final_metadata.remove(&chunk.originate_from) {
          chunk.ecma_meta.rendered_chunk = rendered;
        }
      }
    }
    Ok(self.property_mangle_cache.into_inner().map(|cache| {
      cache
        .into_iter()
        .map(|(original, target)| {
          (original.into_string(), target.map(oxc_str::CompactStr::into_string))
        })
        .collect()
    }))
  }

  /// Assembles (flat chunks) and optimizes a retained AST whose render hooks kept the code.
  fn optimize_retained(
    &self,
    chunk: &mut InstantiatedChunk,
    mut owner: PendingChunk,
  ) -> BuildResult<()> {
    owner.assemble(&(self.make_ctx)(chunk.originate_from))?;
    let optimized = owner.optimize(
      self.options,
      self.module_table,
      chunk.preliminary_filename.as_str(),
      self.minify_options,
    );
    chunk.content = optimized.code.into();
    chunk.map = optimized.map;
    let rendered = &chunk.ecma_meta.rendered_chunk;
    let mut modules = rendered.modules.clone();
    let module_indices: FxHashMap<_, _> =
      modules.keys.iter().enumerate().map(|(index, id)| (id, index)).collect();
    for (module_idx, sources) in optimized.modules {
      let id = &self.module_table[module_idx].as_normal().expect("normal metadata donor").id;
      if let Some(&index) = module_indices.get(id) {
        let previous = &modules.values[index];
        modules.values[index] = Arc::new(rolldown_common::RenderedModule::new(
          sources,
          previous.rendered_exports.clone(),
          previous.exec_order,
        ));
      }
    }
    // Hook arguments are immutable Arc snapshots. Publish a new final metadata object.
    let final_metadata = Arc::new(RollupRenderedChunk {
      originate_from: rendered.originate_from,
      name: rendered.name.clone(),
      is_entry: rendered.is_entry,
      is_dynamic_entry: rendered.is_dynamic_entry,
      facade_module_id: rendered.facade_module_id.clone(),
      module_ids: rendered.module_ids.clone(),
      exports: rendered.exports.clone(),
      filename: rendered.filename.clone(),
      modules,
      imports: rendered.imports.clone(),
      dynamic_imports: rendered.dynamic_imports.clone(),
    });
    self
      .final_metadata
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .push((chunk.originate_from, final_metadata));
    if let Some(cache) = optimized.property_cache {
      self.property_mangle_cache.set(cache).expect("one property-mangled chunk");
    }
    Ok(())
  }

  /// Parses actual hook or addon text into the shared optimizer.
  fn optimize_text(
    &self,
    chunk: &mut InstantiatedChunk,
    source: FinalTextSource,
  ) -> BuildResult<()> {
    #[cfg(not(feature = "testing"))]
    let _ = source;
    #[cfg(feature = "testing")]
    super::chunk_ast_dce::record_coverage(
      self.options,
      "late_minify",
      source.coverage_reason(),
      Some(chunk.preliminary_filename.as_str()),
    );
    let options = self.options;
    let remove_whitespace = self.remove_whitespace;
    let codegen_options = CodegenOptions {
      minify: remove_whitespace,
      ascii_only: options.charset.is_ascii() || self.ascii_only,
      comments: CommentOptions {
        normal: !remove_whitespace,
        jsdoc: options.comments.jsdoc && !remove_whitespace,
        annotation: options.comments.annotation,
        legal: if options.comments.legal || !remove_whitespace {
          codegen::LegalComment::Inline
        } else {
          codegen::LegalComment::None
        },
      },
      ..CodegenOptions::default()
    };

    let allocator_guard = self.allocator_pool.get();
    // The minify map borrows the pre-minify `chunk.content` (as `sourcesContent`,
    // which the collapse discards), so collapse before swapping in the minified
    // content instead of paying an `into_owned` copy of the whole chunk text.
    let (minified_content, collapsed_map) = {
      // TODO: Do we need to ensure `chunk.preliminary_filename` to be absolute path?
      let (minified_content, new_map, chunk_property_mangle_cache) = optimize_final_text(
        &allocator_guard,
        chunk.content.try_as_inner_str()?,
        options.format.source_type().with_jsx(true),
        chunk.map.is_some(),
        chunk.preliminary_filename.as_str(),
        self.compress,
        self.minify_options.clone(),
        codegen_options,
      )?;
      if let Some(cache) = chunk_property_mangle_cache {
        self
          .property_mangle_cache
          .set(cache)
          .expect("property mangling is limited to one JavaScript chunk");
      }
      let collapsed_map = match (&chunk.map, &new_map) {
        (Some(origin_map), Some(new_map)) => Some(collapse_sourcemaps(&[origin_map, new_map])),
        _ => {
          // TODO: Map is dirty. Should we reset the `chunk.map` to `None`?
          None
        }
      };
      (minified_content, collapsed_map)
    };
    chunk.content = minified_content.into();
    if let Some(map) = collapsed_map {
      chunk.map = Some(map);
    }
    Ok(())
  }
}

impl<'a, C> AfterRenderChunk for ChunkMinifier<'a, C>
where
  C: Fn(ChunkIdx) -> GenerateContext<'a> + Sync,
{
  /// Chunks optimized before the render hooks have nothing left to do.
  fn wants(&self, chunk: &InstantiatedChunk) -> bool {
    is_minifiable_ecma_chunk(chunk)
      && (self.pending.contains_key(&chunk.originate_from)
        || self.rendered_text.contains(&chunk.originate_from))
  }

  fn optimized_before_hooks(&self, chunk: &InstantiatedChunk) -> bool {
    is_minifiable_ecma_chunk(chunk)
      && self.optimized.contains(&chunk.originate_from)
      && !self.wants(chunk)
  }

  fn run(
    &self,
    chunk: &mut InstantiatedChunk,
    sourcemaps: Vec<SourceMap>,
    replaced: bool,
  ) -> BuildResult<()> {
    let owner = self
      .pending
      .get(&chunk.originate_from)
      .and_then(|slot| slot.lock().unwrap_or_else(PoisonError::into_inner).take());
    let source = match owner {
      // The retained AST replaces the code and map, so the hooks' (absent) maps are not chained.
      Some(owner) if !replaced => return self.optimize_retained(chunk, owner),
      // A chunk whose code a hook replaced drops its retained ASTs unassembled, before parsing.
      Some(owner) => {
        drop(owner);
        FinalTextSource::Hook
      }
      None => FinalTextSource::Addon,
    };
    if let Some(map) = chain_render_chunk_sourcemaps(chunk.map.as_ref(), &sourcemaps) {
      chunk.map = Some(map);
    }
    self.optimize_text(chunk, source)
  }
}

impl GenerateStage<'_> {
  /// Checks the final output after `generateBundle`.
  ///
  /// Plugins can emit prebuilt chunks after `minify_chunks`, so the early check alone is not
  /// enough.
  pub(crate) fn validate_mangle_properties_output(
    options: &NormalizedBundlerOptions,
    outputs: &[Output],
  ) -> BuildResult<()> {
    let Some((_, minify_options, _, _)) = chunk_minify_options(&options.minify) else {
      return Ok(());
    };
    if minify_options.mangle_properties.is_some()
      && outputs
        .iter()
        .filter(|output| {
          matches!(output, Output::Chunk(chunk) if !test_d_ts_pattern(chunk.filename.as_str()))
        })
        .take(2)
        .count()
        > 1
    {
      return Err(
        BuildDiagnostic::invalid_option(InvalidOptionType::ManglePropertiesWithMultipleChunks)
          .into(),
      );
    }
    Ok(())
  }
}

/// Parse actual hook/addon text into the shared AST optimizer. The map borrows this input until composition.
#[expect(clippy::too_many_arguments)]
fn optimize_final_text<'a>(
  allocator: &'a oxc_allocator::Allocator,
  source_text: &'a str,
  source_type: oxc::span::SourceType,
  enable_sourcemap: bool,
  filename: &str,
  compress: bool,
  minify_options: OxcMinifierOptions,
  codegen_options: CodegenOptions,
) -> BuildResult<(
  String,
  Option<oxc_sourcemap::SourceMap<'a>>,
  Option<oxc::minifier::ManglePropertyCache>,
)> {
  use oxc::{
    codegen::Codegen,
    parser::{ParseOptions, Parser},
  };
  let ret = Parser::new(allocator, source_text, source_type)
    .with_options(ParseOptions { preserve_parens: false, ..ParseOptions::default() })
    .parse();
  if ret.fatal_error || !ret.diagnostics.is_empty() {
    return Err(
      BuildDiagnostic::from_oxc_diagnostics(
        ret.diagnostics,
        &arcstr::ArcStr::from(source_text),
        filename,
        rolldown_error::Severity::Error,
        rolldown_error::EventKind::ParseError,
      )
      .into(),
    );
  }
  let mut program = ret.program;
  let ret = EcmaCompiler::minify_program(allocator, &mut program, minify_options, compress, false);
  let property_mangle_cache = ret.property_mangle_cache;
  let ret = Codegen::new()
    .with_options(CodegenOptions {
      source_map_path: enable_sourcemap.then(|| std::path::PathBuf::from(filename)),
      ..codegen_options
    })
    .with_scoping(ret.scoping)
    .with_private_member_mappings(ret.class_private_mappings)
    .build(&program);
  Ok((ret.code, ret.map, property_mangle_cache))
}

fn chunk_minify_options(
  options: &MinifyOptions,
) -> Option<(bool, &OxcMinifierOptions, bool, bool)> {
  match options {
    MinifyOptions::Disabled => None,
    MinifyOptions::DeadCodeEliminationOnly(options) => Some((false, options, false, false)),
    MinifyOptions::Enabled(options) => {
      Some((true, &options.options, options.remove_whitespace, options.ascii_only))
    }
  }
}

fn is_minifiable_ecma_chunk(chunk: &InstantiatedChunk) -> bool {
  !test_d_ts_pattern(chunk.preliminary_filename.as_str())
}

fn test_d_ts_pattern(input: &str) -> bool {
  input.ends_with(".d.ts") || input.ends_with(".d.cts") || input.ends_with(".d.mts")
}

#[cfg(test)]
mod tests {
  use super::*;

  fn chunk(id: u32, filename: &str) -> InstantiatedChunk {
    use rolldown_common::{EcmaAssetMeta, Modules, PreliminaryFilename, RollupRenderedChunk};

    let filename: arcstr::ArcStr = filename.into();
    let preliminary_filename = PreliminaryFilename::new(filename.clone(), None);
    InstantiatedChunk {
      originate_from: ChunkIdx::from_raw(id),
      content: "export const value = 1 + 2;".to_owned().into(),
      map: Some(rolldown_sourcemap::empty_sourcemap()),
      ecma_meta: Box::new(EcmaAssetMeta {
        rendered_chunk: std::sync::Arc::new(RollupRenderedChunk {
          originate_from: ChunkIdx::from_raw(id),
          name: "test".into(),
          is_entry: true,
          is_dynamic_entry: false,
          facade_module_id: None,
          module_ids: vec![],
          exports: vec![],
          filename,
          modules: Modules { keys: vec![], values: vec![] },
          imports: vec![],
          dynamic_imports: vec![],
        }),
        debug_id: 0,
        imports: vec![],
        dynamic_imports: vec![],
        sourcemap_filename: None,
        file_dir: std::path::PathBuf::default(),
        preliminary_filename: preliminary_filename.clone(),
      }),
      augment_chunk_hash: None,
      preliminary_filename,
      preliminary_sourcemap_filename: None,
      post_banner: None,
      post_footer: None,
    }
  }

  fn minify_options() -> NormalizedBundlerOptions {
    let mut options = NormalizedBundlerOptions::default();
    options.minify = rolldown_common::RawMinifyOptions::Bool(true).normalize(&options);
    options
  }

  #[test]
  fn property_validation_precedes_chunk_input_invariant() {
    let mut options = minify_options();
    let MinifyOptions::Enabled(ref mut minify) = options.minify else { unreachable!() };
    minify.options.mangle_properties =
      Some(oxc::minifier::ManglePropertiesOptions::from_pattern("^private_").unwrap());
    let chunks = [chunk(0, "first.js"), chunk(1, "second.js")].into_iter().collect();
    let module_table = rolldown_common::ModuleTable::default();
    let Err(error) = ChunkMinifier::new(
      &options,
      &module_table,
      &chunks,
      FxHashSet::default(),
      None,
      FxHashMap::default(),
      FxHashSet::default(),
      |_| -> GenerateContext<'_> { unreachable!("no chunk is assembled") },
    ) else {
      panic!("properties are mangled across two chunks");
    };
    assert!(error.to_string().contains("property mangling is currently supported only"));
  }

  #[test]
  fn test_edge_cases() {
    assert!(test_d_ts_pattern(".d.ts"));
    assert!(test_d_ts_pattern(".d.cts"));
    assert!(test_d_ts_pattern(".d.mts"));
  }

  #[test]
  fn test_invalid_patterns_wrong_extension() {
    assert!(!test_d_ts_pattern(".d.tsx"));
    assert!(!test_d_ts_pattern(".d.ctsx"));
    assert!(!test_d_ts_pattern(".d.mtsx"));
    assert!(!test_d_ts_pattern(".d.cjs"));
  }

  #[test]
  fn test_invalid_patterns_missing_d() {
    assert!(!test_d_ts_pattern(".c.ts"));
    assert!(!test_d_ts_pattern(".m.ts"));
    assert!(!test_d_ts_pattern("abc.ts"));
    assert!(!test_d_ts_pattern("d.ts"));
  }

  #[test]
  fn test_invalid_patterns_extra_chars() {
    assert!(!test_d_ts_pattern(".da.ts"));
    assert!(!test_d_ts_pattern(".d.ats"));
    assert!(!test_d_ts_pattern(".d.tsa"));
  }

  #[test]
  fn test_invalid_patterns_short_input() {
    assert!(!test_d_ts_pattern(".d"));
    assert!(!test_d_ts_pattern(".t"));
    assert!(!test_d_ts_pattern("."));
    assert!(!test_d_ts_pattern(""));
    assert!(!test_d_ts_pattern(".ts")); // added test
  }
}
