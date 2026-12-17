use std::{borrow::Cow, collections::BTreeMap, sync::OnceLock};

use oxc::{
  codegen::{CodegenOptions, CommentOptions, LegalComment},
  minifier::{
    ManglePropertiesOptions, ManglePropertyCache, MinifierOptions as OxcMinifierOptions,
    PropertyMangleCollection, PropertyMangler, SharedPropertyMapping,
  },
  parser::ParseOptions,
  span::SourceType,
};
use oxc_allocator::{Allocator, AllocatorPool};
use rolldown_common::{InsChunkIdx, InstantiatedChunk, MinifyOptions, NormalizedBundlerOptions};
use rolldown_ecmascript::{EcmaAst, EcmaCompiler};
use rolldown_error::{BuildDiagnostic, BuildResult, Diagnostics, InvalidOptionType};
use rolldown_sourcemap::{SourceMap, SourceMapRef, collapse_two_sourcemaps_owned};
use rolldown_utils::rayon::{
  IntoParallelIterator, IntoParallelRefMutIterator, ParallelIterator, current_num_threads,
};

use crate::type_alias::IndexInstantiatedChunks;

/// Everything needed to minify ECMAScript chunks, computed once per build. It owns its options,
/// so `render_chunks` can hand each chunk to the rayon pool as soon as its `renderChunk` hooks
/// return.
pub struct ChunkMinifier {
  compress: bool,
  minify_options: OxcMinifierOptions,
  shared_mangle_options: Option<ManglePropertiesOptions>,
  codegen_options: CodegenOptions,
  source_type: SourceType,
  allocator_pool: AllocatorPool,
  property_mangle_cache: OnceLock<ManglePropertyCache>,
}

pub struct ParsedChunk {
  pub ast: EcmaAst,
  pub map: Option<SourceMap>,
  pub filename: String,
  pub keep_imports: bool,
}

impl ChunkMinifier {
  /// Returns `None` when minification is disabled.
  pub fn new(
    options: &NormalizedBundlerOptions,
    chunks: &IndexInstantiatedChunks,
    diagnostics: &mut Diagnostics,
  ) -> Option<Self> {
    let (compress, minify_options, remove_whitespace, ascii_only, legal_comments) =
      chunk_minify_options(&options.minify)?;
    let mut minify_options = minify_options.clone();
    let mut shared_mangle_options = minify_options.mangle_properties.take_if(|_| {
      chunks.iter().filter(|chunk| is_minifiable_ecma_chunk(chunk)).take(2).count() > 1
    });
    if let Some(options) = &mut shared_mangle_options {
      // Other chunks can read an export as a property, through `import()` or `require()`.
      let exports = chunks.iter().flat_map(|chunk| &chunk.ecma_meta.rendered_chunk.exports);
      options.reserved.extend(exports.filter(|name| options.include.is_match(name)).cloned());
    }
    let legal_comments = match legal_comments {
      Some(LegalComment::External | LegalComment::Linked(_)) => {
        diagnostics.push(
          BuildDiagnostic::invalid_option(InvalidOptionType::UnsupportedMinifyLegalComments)
            .with_severity_warning(),
        );
        None
      }
      mode => mode,
    };
    let codegen_options = CodegenOptions {
      minify: remove_whitespace,
      ascii_only: options.charset.is_ascii() || ascii_only,
      comments: CommentOptions {
        normal: !remove_whitespace,
        jsdoc: options.comments.jsdoc && !remove_whitespace,
        annotation: options.comments.annotation,
        legal: match legal_comments {
          Some(mode) => mode.clone(),
          None if options.comments.legal || !remove_whitespace => LegalComment::Inline,
          None => LegalComment::None,
        },
      },
      ..CodegenOptions::default()
    };
    Some(Self {
      compress,
      minify_options,
      shared_mangle_options,
      codegen_options,
      source_type: options.format.source_type().with_jsx(true),
      allocator_pool: AllocatorPool::new(current_num_threads()),
      property_mangle_cache: OnceLock::new(),
    })
  }

  pub fn should_minify(chunk: &InstantiatedChunk) -> bool {
    is_minifiable_ecma_chunk(chunk)
  }

  /// Minifies one chunk's code, returning the new code and its map chained onto `map`. With
  /// `keep_imports`, no import declaration loses a binding, even an unused one.
  #[tracing::instrument(level = "debug", skip_all)]
  pub fn minify(
    &self,
    content: String,
    map: Option<SourceMap>,
    filename: &str,
    keep_imports: bool,
  ) -> BuildResult<(String, Option<SourceMap>)> {
    let has_map = map.is_some();
    let allocator_guard = self.allocator_pool.get();
    let (minified_content, detached_new_map, chunk_property_mangle_cache) = {
      // TODO: Do we need to ensure `chunk.preliminary_filename` to be absolute path?
      let (minified_content, new_map, chunk_property_mangle_cache) = EcmaCompiler::dce_or_minify(
        &allocator_guard,
        &content,
        self.source_type,
        has_map,
        filename,
        self.compress,
        self.options_for_chunk(keep_imports),
        self.codegen_options.clone(),
      )?;
      (minified_content, new_map.map(detach_sourcemap), chunk_property_mangle_cache)
    };
    // Release the Oxc AST arena and unminified chunk string before sourcemap composition allocates.
    drop(allocator_guard);
    drop(content);

    if let Some(cache) = chunk_property_mangle_cache {
      self.property_mangle_cache.set(cache).expect("several chunks go through `minify_parsed`");
    }
    let collapsed_map = map
      .zip(detached_new_map)
      .map(|(origin_map, new_map)| collapse_two_sourcemaps_owned(origin_map, &new_map));
    Ok((minified_content, collapsed_map))
  }

  pub fn shares_property_names(&self) -> bool {
    self.shared_mangle_options.is_some()
  }

  pub fn parse(&self, content: String, filename: &str) -> BuildResult<EcmaAst> {
    let options = ParseOptions { preserve_parens: false, ..ParseOptions::default() };
    EcmaCompiler::parse_with(filename, content, self.source_type, options)
  }

  #[tracing::instrument(level = "debug", skip_all)]
  pub fn minify_parsed(
    &self,
    mut chunks: Vec<(InsChunkIdx, ParsedChunk)>,
  ) -> Vec<(InsChunkIdx, String, Option<SourceMap>)> {
    let allocator = Allocator::default();
    let mapping = self.assign_property_names(&mut chunks, &allocator);
    chunks
      .into_par_iter()
      .map(|(index, ParsedChunk { mut ast, map, filename, keep_imports })| {
        // SAFETY: Renaming and minifying create nodes with the program allocator.
        let (code, new_map) = unsafe { ast.program_cell_mut() }.with_mut(|fields| {
          mapping.rewrite(fields.program, fields.allocator);
          let (code, new_map, _) = EcmaCompiler::dce_or_minify_program(
            fields.allocator,
            fields.program,
            map.is_some(),
            &filename,
            self.compress,
            self.options_for_chunk(keep_imports),
            self.codegen_options.clone(),
          );
          (code, new_map.map(detach_sourcemap))
        });
        drop(ast);
        let map =
          map.zip(new_map).map(|(map, new_map)| collapse_two_sourcemaps_owned(map, &new_map));
        (index, code, map)
      })
      .collect()
  }

  fn assign_property_names<'a>(
    &self,
    chunks: &mut [(InsChunkIdx, ParsedChunk)],
    allocator: &'a Allocator,
  ) -> SharedPropertyMapping<'a> {
    let options = self.shared_mangle_options.as_ref().expect("chunks share property names");
    let collections = chunks
      .par_iter_mut()
      .map(|(_, chunk)| {
        let cell = chunk.ast.program_cell();
        PropertyMangleCollection::from_program(
          options,
          cell.program(),
          &cell.borrow_owner().allocator,
        )
      })
      .collect::<Vec<_>>();
    let mangler_allocator = Allocator::default();
    let mut mangler = PropertyMangler::new_in(options.clone(), &mangler_allocator);
    for collection in &collections {
      mangler.merge_collected(collection);
    }
    mangler.assign();
    let mapping = mangler.shared_mapping_in(allocator);
    self.property_mangle_cache.set(mangler.into_cache()).expect("names are assigned once");
    mapping
  }

  fn options_for_chunk(&self, keep_imports: bool) -> OxcMinifierOptions {
    let mut minify_options = self.minify_options.clone();
    if keep_imports && let Some(compress) = &mut minify_options.compress {
      // oxc reads this flag only to keep the bindings of an import declaration.
      compress.treeshake.invalid_import_side_effects = true;
    }
    minify_options
  }

  pub fn into_mangle_cache(self) -> Option<BTreeMap<String, Option<String>>> {
    self.property_mangle_cache.into_inner().map(|cache| {
      cache
        .into_iter()
        .map(|(original, target)| {
          (original.into_string(), target.map(oxc_str::CompactStr::into_string))
        })
        .collect()
    })
  }
}

fn detach_sourcemap(map: SourceMapRef<'_>) -> SourceMap {
  let p = map.into_parts();
  let names = p.names.into_iter().map(|n| Cow::Owned(n.into_owned())).collect();
  SourceMap::new(None, names, None, vec![], vec![], p.tokens, None)
}

fn chunk_minify_options(
  options: &MinifyOptions,
) -> Option<(bool, &OxcMinifierOptions, bool, bool, Option<&LegalComment>)> {
  match options {
    MinifyOptions::Disabled => None,
    MinifyOptions::DeadCodeEliminationOnly(options) => Some((false, options, false, false, None)),
    MinifyOptions::Enabled(options) => Some((
      true,
      &options.options,
      options.remove_whitespace,
      options.ascii_only,
      options.legal_comments.as_ref(),
    )),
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
