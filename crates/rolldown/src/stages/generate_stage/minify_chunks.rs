use std::{
  borrow::Cow,
  collections::BTreeMap,
  sync::{Arc, OnceLock},
};

use oxc::{
  codegen::{CodegenOptions, CommentOptions, LegalComment},
  minifier::{
    ManglePropertiesOptions, ManglePropertyCache, MinifierOptions as OxcMinifierOptions,
    OwnedPropertyMangleCollection, PropertyMangler, SharedPropertyMapping,
  },
  span::SourceType,
};
use oxc_allocator::{Allocator, AllocatorPool};
use rolldown_common::{InsChunkIdx, InstantiatedChunk, MinifyOptions, NormalizedBundlerOptions};
use rolldown_ecmascript::{EcmaCompiler, MinifyMode};
use rolldown_error::{BuildDiagnostic, BuildResult, Diagnostics, InvalidOptionType};
use rolldown_sourcemap::{SourceMap, collapse_two_sourcemaps_owned};
use rolldown_utils::rayon::{IntoParallelIterator, ParallelIterator, current_num_threads};

use crate::type_alias::IndexInstantiatedChunks;

/// Everything needed to minify ECMAScript chunks, computed once per build. It owns its options,
/// so `render_chunks` can hand each chunk to the rayon pool as soon as its rendering hooks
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

/// A chunk that waits for the property names of the other chunks.
pub struct PendingChunk {
  #[expect(clippy::rc_buffer, reason = "Share the code with unread renderBundle getters")]
  pub code: Arc<String>,
  pub map: Option<SourceMap>,
  pub filename: String,
  pub keep_imports: bool,
  pub preserve_tdz: bool,
  pub property_names: OwnedPropertyMangleCollection,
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
      // A small edit to one chunk then renames few properties, so other chunks keep their hash.
      options.stable = true;
      // Other chunks can read an export as a property, through `import()` or `require()`.
      let exports = chunks.iter().flat_map(|chunk| &chunk.ecma_meta.rendered_chunk.exports);
      for name in exports.filter(|name| options.include.is_match(name)) {
        options.cache.insert(name.as_str().into(), None).expect("a kept name has no target");
      }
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
  /// `keep_imports`, no import declaration loses a binding, even an unused one. `property_names`
  /// are the names assigned for all chunks, when chunks share them.
  #[tracing::instrument(level = "debug", skip_all)]
  #[expect(clippy::rc_buffer, reason = "Share the code with unread renderBundle getters")]
  pub fn minify(
    &self,
    content: Arc<String>,
    map: Option<SourceMap>,
    filename: &str,
    keep_imports: bool,
    preserve_tdz: bool,
    property_names: Option<&SharedPropertyMapping<'_>>,
  ) -> BuildResult<(String, Option<SourceMap>)> {
    let has_map = map.is_some();
    let allocator_guard = self.allocator_pool.get();
    let mut minify_options = self.minify_options.clone();
    let mode = if preserve_tdz {
      MinifyMode::PreserveTdz
    } else if self.compress {
      MinifyMode::Compress
    } else {
      MinifyMode::Dce
    };
    if keep_imports && let Some(compress) = &mut minify_options.compress {
      // oxc reads this flag only to keep the bindings of an import declaration.
      compress.treeshake.invalid_import_side_effects = true;
    }
    let (minified_content, detached_new_map, chunk_property_mangle_cache) = {
      // TODO: Do we need to ensure `chunk.preliminary_filename` to be absolute path?
      let (minified_content, new_map, chunk_property_mangle_cache) = EcmaCompiler::dce_or_minify(
        &allocator_guard,
        &content,
        self.source_type,
        has_map,
        filename,
        mode,
        minify_options,
        self.codegen_options.clone(),
        property_names,
      )?;
      let detached = new_map.map(|m| {
        let p = m.into_parts();
        let names = p.names.into_iter().map(|n| Cow::Owned(n.into_owned())).collect();
        SourceMap::new(None, names, None, vec![], vec![], p.tokens, None)
      });
      (minified_content, detached, chunk_property_mangle_cache)
    };
    // Release the Oxc AST arena and unminified chunk string before sourcemap composition allocates.
    drop(allocator_guard);
    drop(content);

    if let Some(cache) = chunk_property_mangle_cache {
      self.property_mangle_cache.set(cache).expect("only a lone chunk names its own properties");
    }
    let collapsed_map = map
      .zip(detached_new_map)
      .map(|(origin_map, new_map)| collapse_two_sourcemaps_owned(origin_map, new_map));
    Ok((minified_content, collapsed_map))
  }

  pub fn shares_property_names(&self) -> bool {
    self.shared_mangle_options.is_some()
  }

  /// Parses a chunk only to collect its property names. The chunk is parsed again by
  /// `minify_pending`, so no syntax tree is kept while other chunks render.
  pub fn collect_property_names(
    &self,
    content: &str,
    filename: &str,
  ) -> BuildResult<OwnedPropertyMangleCollection> {
    let options = self.shared_mangle_options.as_ref().expect("chunks share property names");
    let allocator = Allocator::default();
    EcmaCompiler::collect_property_names(&allocator, content, self.source_type, filename, options)
  }

  #[tracing::instrument(level = "debug", skip_all)]
  pub fn minify_pending(
    &self,
    chunks: Vec<(InsChunkIdx, PendingChunk)>,
  ) -> BuildResult<Vec<(InsChunkIdx, String, Option<SourceMap>)>> {
    let allocator = Allocator::default();
    let mapping = self.assign_property_names(&chunks, &allocator);
    chunks
      .into_par_iter()
      .map(|(index, chunk)| {
        let PendingChunk { code, map, filename, keep_imports, preserve_tdz, .. } = chunk;
        let (code, map) =
          self.minify(code, map, &filename, keep_imports, preserve_tdz, Some(&mapping))?;
        Ok((index, code, map))
      })
      .collect()
  }

  fn assign_property_names<'a>(
    &self,
    chunks: &[(InsChunkIdx, PendingChunk)],
    allocator: &'a Allocator,
  ) -> SharedPropertyMapping<'a> {
    let options = self.shared_mangle_options.as_ref().expect("chunks share property names");
    let mangler_allocator = Allocator::default();
    let mut mangler = PropertyMangler::new_in(options.clone(), &mangler_allocator);
    for (_, chunk) in chunks {
      mangler.merge_owned(&chunk.property_names);
    }
    mangler.assign();
    let mapping = mangler.shared_mapping_in(allocator);
    self.property_mangle_cache.set(mangler.into_cache()).expect("names are assigned once");
    mapping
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
