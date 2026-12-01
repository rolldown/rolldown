use std::{borrow::Cow, collections::BTreeMap, sync::OnceLock};

use oxc::{
  allocator::Allocator,
  codegen::{self, CodegenOptions, CommentOptions},
  minifier::{ManglePropertyCache, MinifierOptions as OxcMinifierOptions},
  span::SourceType,
};
use oxc_allocator::AllocatorPool;
use rolldown_common::{InstantiatedChunk, MinifyOptions, NormalizedBundlerOptions, Output};
use rolldown_ecmascript::EcmaCompiler;
use rolldown_error::{BuildDiagnostic, BuildResult, InvalidOptionType};
use rolldown_sourcemap::{
  SourceMap, collapse_two_sourcemaps_owned, compact_traced_token_chunks,
  trace_token_in_lookup_table,
};
#[cfg(not(target_family = "wasm"))]
use rolldown_utils::rayon::{IndexedParallelIterator, ParallelSliceMut};
use rolldown_utils::rayon::{ParallelIterator, ParallelSlice, current_num_threads};

use crate::type_alias::IndexInstantiatedChunks;

use super::GenerateStage;

/// Everything needed to minify ECMAScript chunks, computed once per build. It owns its options,
/// so `render_chunks` can hand each chunk to the rayon pool as soon as its `renderChunk` hooks
/// return.
pub struct ChunkMinifier {
  compress: bool,
  minify_options: OxcMinifierOptions,
  codegen_options: CodegenOptions,
  source_type: SourceType,
  allocator_pool: AllocatorPool,
  single_minifiable_chunk: bool,
  property_mangle_cache: OnceLock<ManglePropertyCache>,
}

impl ChunkMinifier {
  /// Returns `None` when minification is disabled.
  pub fn new(
    options: &NormalizedBundlerOptions,
    chunks: &IndexInstantiatedChunks,
  ) -> BuildResult<Option<Self>> {
    let Some((compress, minify_options, remove_whitespace, ascii_only)) =
      chunk_minify_options(&options.minify)
    else {
      return Ok(None);
    };
    let minifiable_up_to_two =
      chunks.iter().filter(|chunk| is_minifiable_ecma_chunk(chunk)).take(2).count();
    if minify_options.mangle_properties.is_some() && minifiable_up_to_two > 1 {
      return Err(
        BuildDiagnostic::invalid_option(InvalidOptionType::ManglePropertiesWithMultipleChunks)
          .into(),
      );
    }
    let codegen_options = CodegenOptions {
      minify: remove_whitespace,
      ascii_only: options.charset.is_ascii() || ascii_only,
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
    Ok(Some(Self {
      compress,
      minify_options: minify_options.clone(),
      codegen_options,
      source_type: options.format.source_type().with_jsx(true),
      allocator_pool: AllocatorPool::new(current_num_threads()),
      single_minifiable_chunk: minifiable_up_to_two == 1,
      property_mangle_cache: OnceLock::new(),
    }))
  }

  pub fn should_minify(chunk: &InstantiatedChunk) -> bool {
    is_minifiable_ecma_chunk(chunk)
  }

  /// Minifies one chunk's code, returning the new code and its map chained onto `map`.
  #[tracing::instrument(level = "debug", skip_all)]
  pub fn minify(
    &self,
    content: String,
    map: Option<SourceMap>,
    filename: &str,
  ) -> BuildResult<(String, Option<SourceMap>)> {
    let has_map = map.is_some();
    let presized_allocator = (self.single_minifiable_chunk && content.len() >= 256 * 1024)
      .then(|| Allocator::with_capacity(content.len().saturating_mul(4)));
    let pooled_allocator = presized_allocator.is_none().then(|| self.allocator_pool.get());
    let allocator: &Allocator = match (&presized_allocator, &pooled_allocator) {
      (Some(alloc), _) => alloc,
      (None, Some(guard)) => guard,
      (None, None) => unreachable!(),
    };
    let (minified_content, detached_new_map, chunk_property_mangle_cache) = {
      // TODO: Do we need to ensure `chunk.preliminary_filename` to be absolute path?
      let (minified_content, new_map, chunk_property_mangle_cache) = EcmaCompiler::dce_or_minify(
        allocator,
        &content,
        self.source_type,
        has_map,
        filename,
        self.compress,
        self.minify_options.clone(),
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
    drop(presized_allocator);
    drop(pooled_allocator);
    drop(content);

    if let Some(cache) = chunk_property_mangle_cache {
      self
        .property_mangle_cache
        .set(cache)
        .expect("property mangling is limited to one JavaScript chunk");
    }
    let collapsed_map = match (map, detached_new_map) {
      (Some(origin_map), Some(new_map)) => Some(collapse_minified_sourcemap(origin_map, new_map)),
      (origin_map, None) => origin_map,
      (None, Some(_)) => None,
    };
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

fn build_lookup_table(tokens: &[rolldown_sourcemap::Token]) -> Vec<&[rolldown_sourcemap::Token]> {
  let Some(last_token) = tokens.last() else {
    return Vec::new();
  };
  let num_lines = last_token.get_dst_line() as usize + 1;
  let empty = &tokens[..0];
  let mut table = vec![empty; num_lines];
  #[cfg(not(target_family = "wasm"))]
  if tokens.len() >= 65_536 && num_lines >= 4096 && current_num_threads() > 1 {
    let band_lines = (num_lines / (current_num_threads() * 2)).max(2048);
    table.par_chunks_mut(band_lines).enumerate().for_each(|(band_idx, band)| {
      let line_lo = band_idx * band_lines;
      let line_hi = line_lo + band.len();
      let tok_start = tokens.partition_point(|t| (t.get_dst_line() as usize) < line_lo);
      if tok_start >= tokens.len() {
        return;
      }
      let first_line = tokens[tok_start].get_dst_line() as usize;
      if first_line >= line_hi {
        return;
      }
      let tok_end =
        tok_start + tokens[tok_start..].partition_point(|t| (t.get_dst_line() as usize) < line_hi);
      let sub = &tokens[tok_start..tok_end];
      let mut s = 0usize;
      let mut cur_line = first_line;
      for (i, tok) in sub.iter().enumerate() {
        let dl = tok.get_dst_line() as usize;
        if dl != cur_line {
          band[cur_line - line_lo] = &sub[s..i];
          s = i;
          cur_line = dl;
        }
      }
      band[cur_line - line_lo] = &sub[s..];
    });
    return table;
  }

  let mut start = 0usize;
  let mut line = 0u32;
  for (idx, token) in tokens.iter().enumerate() {
    let dst_line = token.get_dst_line();
    if dst_line != line {
      table[line as usize] = &tokens[start..idx];
      start = idx;
      line = dst_line;
    }
  }
  table[line as usize] = &tokens[start..];
  table
}

fn collapse_minified_sourcemap(origin_map: SourceMap, new_map: SourceMap) -> SourceMap {
  if new_map.get_tokens().len() < 16_384 || current_num_threads() <= 1 {
    return collapse_two_sourcemaps_owned(origin_map, &new_map);
  }
  #[expect(clippy::cast_possible_truncation)]
  let origin_name_count = origin_map.get_names().len() as u32;
  let mut parts = origin_map.into_parts();
  let new_parts = new_map.into_parts();
  let tokens = {
    let origin_lines = build_lookup_table(&parts.tokens);
    let traced_chunks: Vec<Vec<Option<rolldown_sourcemap::Token>>> = new_parts
      .tokens
      .par_chunks(8192)
      .map(|chunk| {
        let mut prev = None;
        chunk
          .iter()
          .map(|&token| {
            trace_token_in_lookup_table(token, &origin_lines, origin_name_count, &mut prev)
          })
          .collect()
      })
      .collect();
    compact_traced_token_chunks(&new_parts.tokens, traced_chunks)
  };
  parts.names.reserve(new_parts.names.len());
  parts.names.extend(new_parts.names);
  SourceMap::new(None, parts.names, None, parts.sources, parts.source_contents, tokens, None)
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
