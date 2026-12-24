use std::{
  borrow::Cow,
  collections::BTreeMap,
  sync::{Arc, OnceLock},
};

use oxc::{
  codegen::{CodegenOptions, CommentOptions, LegalComment},
  minifier::{ManglePropertyCache, MinifierOptions as OxcMinifierOptions},
  span::SourceType,
};
use oxc_allocator::AllocatorPool;
use rolldown_common::{
  InstantiatedChunk, MinifyOptions, NormalizedBundlerOptions, Output, OutputFormat,
};
use rolldown_ecmascript::{EcmaCompiler, MinifyMode};
use rolldown_error::{BuildDiagnostic, BuildResult, Diagnostics, InvalidOptionType};
use rolldown_sourcemap::{SourceMap, collapse_two_sourcemaps_owned};
use rolldown_utils::rayon::current_num_threads;

use crate::type_alias::IndexInstantiatedChunks;

use super::GenerateStage;

/// Everything needed to minify ECMAScript chunks, computed once per build. It owns its options,
/// so `render_chunks` can hand each chunk to the rayon pool as soon as its rendering hooks
/// return.
pub struct ChunkMinifier {
  compress: bool,
  minify_options: OxcMinifierOptions,
  codegen_options: CodegenOptions,
  source_type: SourceType,
  allocator_pool: AllocatorPool,
  property_mangle_cache: OnceLock<ManglePropertyCache>,
}

impl ChunkMinifier {
  /// Returns `None` when minification is disabled.
  pub fn new(
    options: &NormalizedBundlerOptions,
    chunks: &IndexInstantiatedChunks,
    diagnostics: &mut Diagnostics,
  ) -> BuildResult<Option<Self>> {
    let Some((compress, minify_options, remove_whitespace, ascii_only, legal_comments)) =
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
    let mut minify_options = minify_options.clone();
    if let Some(mangle_options) = &mut minify_options.mangle_properties
      && matches!(options.format, OutputFormat::Cjs | OutputFormat::Iife | OutputFormat::Umd)
    {
      // These formats write exports as properties of `exports` or of the global object.
      // Reserving them in the cache also tells later builds that share it to keep them.
      for name in chunks.iter().flat_map(|chunk| &chunk.ecma_meta.rendered_chunk.exports) {
        if mangle_options.include.is_match(name)
          && !mangle_options.exclude.as_ref().is_some_and(|exclude| exclude.is_match(name))
        {
          mangle_options.cache.insert(name.clone(), None).expect("a reservation has no target");
        }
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
    Ok(Some(Self {
      compress,
      minify_options,
      codegen_options,
      source_type: options.format.source_type().with_jsx(true),
      allocator_pool: AllocatorPool::new(current_num_threads()),
      property_mangle_cache: OnceLock::new(),
    }))
  }

  pub fn should_minify(chunk: &InstantiatedChunk) -> bool {
    is_minifiable_ecma_chunk(chunk)
  }

  /// Minifies one chunk's code, returning the new code and its map chained onto `map`. With
  /// `keep_imports`, no import declaration loses a binding, even an unused one.
  #[tracing::instrument(level = "debug", skip_all)]
  #[expect(clippy::rc_buffer, reason = "Share the code with unread renderBundle getters")]
  pub fn minify(
    &self,
    content: Arc<String>,
    map: Option<SourceMap>,
    filename: &str,
    keep_imports: bool,
    preserve_tdz: bool,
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
      self
        .property_mangle_cache
        .set(cache)
        .expect("property mangling is limited to one JavaScript chunk");
    }
    let collapsed_map = map
      .zip(detached_new_map)
      .map(|(origin_map, new_map)| collapse_two_sourcemaps_owned(origin_map, new_map));
    Ok((minified_content, collapsed_map))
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

impl GenerateStage<'_> {
  /// Checks the final output after `generateBundle`.
  ///
  /// Plugins can emit prebuilt chunks after minification, so the early check alone is not enough.
  pub(crate) fn validate_mangle_properties_output(
    options: &NormalizedBundlerOptions,
    outputs: &[Output],
  ) -> BuildResult<()> {
    let Some((_, minify_options, ..)) = chunk_minify_options(&options.minify) else {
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
