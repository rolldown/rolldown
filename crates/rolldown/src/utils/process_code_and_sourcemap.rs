use std::{
  borrow::Cow,
  ffi::OsStr,
  path::{Path, PathBuf},
};

use futures::future::{Either, ready};
use json_escape_simd::escape_into;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use rolldown_common::{NormalizedBundlerOptions, OutputAsset, SourceMapIgnoreList, SourceMapType};
use rolldown_error::{BuildResult, ResultExt};
use rolldown_sourcemap::SourceMap;
use rolldown_std_utils::path_buf_to_slash;
#[cfg(not(target_family = "wasm"))]
use rolldown_utils::rayon::IndexedParallelIterator;
use rolldown_utils::rayon::{IntoParallelRefMutIterator, ParallelIterator, ParallelSlice, join};
use sugar_path::SugarPath;
use url::Url;

use super::uuid::uuid_v4_string_from_u128;

// URL delimiters must remain filename data.
const SOURCEMAP_FILENAME_ENCODE_SET: &AsciiSet = &CONTROLS
  .add(b' ')
  .add(b'"')
  .add(b'#')
  .add(b'%')
  .add(b':')
  .add(b'<')
  .add(b'>')
  .add(b'?')
  .add(b'\\')
  .add(b'`')
  .add(b'{')
  .add(b'}');

#[cfg(feature = "experimental")]
pub async fn process_code_and_sourcemap(
  options: &NormalizedBundlerOptions,
  code: &mut String,
  map: &mut SourceMap,
  file_dir: &Path,
  filename: &str,
  debug_id: u128,
  sourcemap_filename: Option<String>,
) -> BuildResult<Option<OutputAsset>> {
  prepare_sourcemap(options, map, file_dir, filename).await?;
  let map_filename = sourcemap_filename.unwrap_or_else(|| format!("{filename}.map"));
  emit_sourcemap(options, code, map, &map_filename, debug_id)
}

// See internal-docs/chunk-hash/implementation.md for source indices and callback handling.
pub fn prepare_sourcemap<'a>(
  options: &'a NormalizedBundlerOptions,
  map: &'a mut SourceMap,
  file_dir: &'a Path,
  filename: &str,
) -> impl Future<Output = BuildResult<()>> + 'a {
  // An empty filename has no basename; output validation rejects it later.
  let file_base_name = Path::new(filename).file_name().unwrap_or(OsStr::new(filename));
  map.set_file(file_base_name.to_string_lossy().as_ref());

  if options.sourcemap_exclude_sources {
    map.set_source_contents(vec![]);
  }

  if options.sourcemap_path_transform.is_none()
    && !matches!(options.sourcemap_ignore_list, Some(SourceMapIgnoreList::Fn(_)))
  {
    set_relative_sources(map, file_dir, options.sourcemap_ignore_list.as_ref());
    return Either::Left(ready(Ok(())));
  }
  let map_filename = format!("{}.map", file_base_name.to_string_lossy());
  let map_path = file_dir.join(&map_filename);

  Either::Right(prepare_sourcemap_with_callbacks(options, map, file_dir, map_path))
}

async fn prepare_sourcemap_with_callbacks(
  options: &NormalizedBundlerOptions,
  map: &mut SourceMap,
  file_dir: &Path,
  map_path: PathBuf,
) -> BuildResult<()> {
  if let Some(source_map_ignore_list) = &options.sourcemap_ignore_list {
    let relative_sources = map
      .get_sources()
      .flatten()
      .map(|source| source.as_path().relative(file_dir).to_string_lossy().into_owned())
      .collect::<Vec<_>>();

    let ignored = match source_map_ignore_list {
      SourceMapIgnoreList::Boolean(_) | SourceMapIgnoreList::StringOrRegex(_) => {
        // Fast path: no async overhead for static values (boolean/string/regex)
        relative_sources
          .iter()
          .map(|source| source_map_ignore_list.exec_static(source))
          .collect::<Vec<_>>()
      }
      SourceMapIgnoreList::Fn(_) => {
        // Slow path: one call decides every source, so the napi boundary is crossed once per
        // sourcemap instead of once per source.
        let source_count = relative_sources.len();
        let ignored = source_map_ignore_list
          .exec_dynamic(relative_sources, map_path.to_string_lossy().as_ref())
          .await?;
        if ignored.len() != source_count {
          return Err(
            anyhow::anyhow!(
              "`sourcemapIgnoreList` returned {} results for {} sources",
              ignored.len(),
              source_count
            )
            .into(),
          );
        }
        ignored
      }
    };

    #[expect(clippy::cast_possible_truncation)]
    let ignore_list = map
      .get_sources()
      .enumerate()
      .filter_map(|(index, source)| source.map(|_| index))
      .zip(ignored)
      .filter_map(|(index, should_ignore)| should_ignore.then_some(index as u32))
      .collect::<Vec<_>>();

    if !ignore_list.is_empty() {
      map.set_ignore_list(ignore_list);
    }
  }

  if let Some(sourcemap_path_transform) = &options.sourcemap_path_transform {
    let map_path = map_path.to_string_lossy();
    let relative_sources = map
      .get_sources()
      .flatten()
      .map(|source| source.as_path().relative(file_dir).to_string_lossy().into_owned())
      .collect::<Vec<_>>();
    let source_count = relative_sources.len();

    // One call rewrites every source, so the napi boundary is crossed once per sourcemap instead
    // of once per source.
    let sources = sourcemap_path_transform.call(relative_sources, map_path.as_ref()).await?;
    if sources.len() != source_count {
      return Err(
        anyhow::anyhow!(
          "`sourcemapPathTransform` returned {} results for {} sources",
          sources.len(),
          source_count
        )
        .into(),
      );
    }

    #[cfg(windows)]
    // Normalize the windows path.
    let sources = sources
      .into_iter()
      .map(|source| source.replace(std::path::MAIN_SEPARATOR, "/"))
      .collect::<Vec<_>>();

    if map.get_sources().all(|source| source.is_some()) {
      map.set_sources(sources.into_iter().map(Some));
    } else {
      let mut transformed = sources.into_iter();
      let sources = map
        .get_sources()
        .map(|source| source.map(|_| transformed.next().expect("source count was checked")))
        .collect::<Vec<_>>();
      map.set_sources(sources);
    }
  } else {
    set_relative_sources(map, file_dir, None);
  }
  Ok(())
}

fn set_relative_sources(
  map: &mut SourceMap,
  file_dir: &Path,
  static_ignore_list: Option<&SourceMapIgnoreList>,
) {
  let mut parts = std::mem::take(map).into_parts();
  let to_relative = |source: &str| -> (String, bool) {
    let relative = source.as_path().relative(file_dir);
    let is_ignored =
      static_ignore_list.is_some_and(|list| list.exec_static(&relative.to_string_lossy()));
    let rel_str = if cfg!(windows) {
      path_buf_to_slash(relative.into_owned())
    } else {
      relative.to_string_lossy().into_owned()
    };
    (rel_str, is_ignored)
  };

  let ignored: Vec<u32> = if parts.sources.len() >= 256 {
    parts
      .sources
      .par_iter_mut()
      .enumerate()
      .filter_map(|(index, slot)| {
        let cur = slot.as_deref()?;
        let (rel_str, is_ignored) = to_relative(cur);
        *slot = Some(Cow::Owned(rel_str));
        #[expect(clippy::cast_possible_truncation)]
        is_ignored.then_some(index as u32)
      })
      .collect()
  } else {
    let mut ignored = Vec::new();
    for (index, slot) in parts.sources.iter_mut().enumerate() {
      if let Some(cur) = slot.as_deref() {
        let (rel_str, is_ignored) = to_relative(cur);
        *slot = Some(Cow::Owned(rel_str));
        if is_ignored {
          #[expect(clippy::cast_possible_truncation)]
          ignored.push(index as u32);
        }
      }
    }
    ignored
  };

  if !ignored.is_empty() {
    parts.ignore_list = Some(ignored);
  }
  *map = SourceMap::from_parts(parts);
}

fn escape_str_slice_chunks(items: &[Cow<'static, str>]) -> Vec<Vec<u8>> {
  if items.is_empty() {
    return Vec::new();
  }
  let encode_chunk = |(chunk_idx, chunk): (usize, &[Cow<'static, str>])| {
    let raw_bytes: usize = chunk.iter().map(|s| s.len()).sum();
    let mut out = Vec::with_capacity(raw_bytes + (raw_bytes >> 3) + chunk.len() * 3 + 1);
    for (i, item) in chunk.iter().enumerate() {
      if chunk_idx > 0 || i > 0 {
        out.push(b',');
      }
      escape_into(item.as_ref(), &mut out);
    }
    out
  };
  if items.len() >= 512 {
    items.par_chunks(256).enumerate().map(encode_chunk).collect()
  } else {
    vec![encode_chunk((0, items))]
  }
}

fn escape_opt_str_slice_chunks(items: &[Option<Cow<'static, str>>]) -> Vec<Vec<u8>> {
  if items.is_empty() {
    return Vec::new();
  }
  let encode_chunk = |(chunk_idx, chunk): (usize, &[Option<Cow<'static, str>>])| {
    let raw_bytes: usize = chunk.iter().map(|opt| opt.as_ref().map_or(4, |s| s.len())).sum();
    let mut out = Vec::with_capacity(raw_bytes + (raw_bytes >> 3) + chunk.len() * 3 + 1);
    for (i, item) in chunk.iter().enumerate() {
      if chunk_idx > 0 || i > 0 {
        out.push(b',');
      }
      match item {
        Some(s) => escape_into(s.as_ref(), &mut out),
        None => out.extend_from_slice(b"null"),
      }
    }
    out
  };
  if items.len() >= 256 {
    items.par_chunks(256).enumerate().map(encode_chunk).collect()
  } else {
    vec![encode_chunk((0, items))]
  }
}

/// Parallel, exact-sized v3 sourcemap JSON encoder for large chunk sourcemaps, avoiding both the
/// single-threaded `sourcesContent`/VLQ bottleneck and `oxc_sourcemap`'s `6 * total_string_bytes`
/// (~35+ MB `mmap`) over-allocation + `shrink_to_fit` copy while keeping `map` intact.
fn encode_sourcemap_to_json_string_fast(map: &mut SourceMap) -> String {
  if map.get_sources().len() < 256 && map.get_tokens().len() < 32_768 {
    let mut source = map.to_json_string();
    source.shrink_to_fit();
    return source;
  }

  let mut parts = std::mem::take(map).into_parts();
  let tokens = std::mem::take(&mut parts.tokens);
  let token_chunks = parts.token_chunks.take();
  let has_source_contents = parts.source_contents.iter().any(Option::is_some);

  let (mappings_and_parts, (names_chunks, (sources_chunks, sc_chunks))) = join(
    || {
      let tmp = SourceMap::new(None, vec![], None, vec![], vec![], tokens, token_chunks);
      let mappings = tmp.to_json().mappings;
      let tmp_parts = tmp.into_parts();
      (mappings, tmp_parts.tokens, tmp_parts.token_chunks)
    },
    || {
      join(
        || escape_str_slice_chunks(&parts.names),
        || {
          join(
            || escape_opt_str_slice_chunks(&parts.sources),
            || {
              if has_source_contents {
                escape_opt_str_slice_chunks(&parts.source_contents)
              } else {
                Vec::new()
              }
            },
          )
        },
      )
    },
  );

  let (mappings, restored_tokens, restored_token_chunks) = mappings_and_parts;
  parts.tokens = restored_tokens;
  parts.token_chunks = restored_token_chunks;

  let mut prefix = Vec::with_capacity(256);
  prefix.extend_from_slice(b"{\"version\":3,");
  if let Some(file) = parts.file.as_deref() {
    prefix.extend_from_slice(b"\"file\":");
    escape_into(file, &mut prefix);
    prefix.push(b',');
  }
  if let Some(source_root) = parts.source_root.as_deref() {
    prefix.extend_from_slice(b"\"sourceRoot\":");
    escape_into(source_root, &mut prefix);
    prefix.push(b',');
  }
  prefix.extend_from_slice(b"\"names\":[");

  let mut suffix = Vec::with_capacity(128);
  if let Some(debug_id) = parts.debug_id.as_deref() {
    suffix.extend_from_slice(b",\"debugId\":");
    escape_into(debug_id, &mut suffix);
  }
  suffix.push(b'}');

  let mut ignore_buf = Vec::new();
  if let Some(ignore_list) = parts.ignore_list.as_deref() {
    ignore_buf.reserve(16 + ignore_list.len() * 6);
    ignore_buf.extend_from_slice(b"],\"ignoreList\":[");
    let mut itoa_buf = itoa::Buffer::new();
    for (i, &id) in ignore_list.iter().enumerate() {
      if i > 0 {
        ignore_buf.push(b',');
      }
      ignore_buf.extend_from_slice(itoa_buf.format(id).as_bytes());
    }
  }

  *map = SourceMap::from_parts(parts);

  let names_len: usize = names_chunks.iter().map(Vec::len).sum();
  let sources_len: usize = sources_chunks.iter().map(Vec::len).sum();
  let sc_len: usize = sc_chunks.iter().map(Vec::len).sum();
  let sc_header = if has_source_contents { b"],\"sourcesContent\":[".as_slice() } else { b"" };
  let total_len = prefix.len()
    + names_len
    + b"],\"sources\":[".len()
    + sources_len
    + sc_header.len()
    + sc_len
    + ignore_buf.len()
    + b"],\"mappings\":\"".len()
    + mappings.len()
    + 1 // closing quote of mappings
    + suffix.len();

  let mut out = Vec::with_capacity(total_len);
  out.extend_from_slice(&prefix);
  for c in &names_chunks {
    out.extend_from_slice(c);
  }
  out.extend_from_slice(b"],\"sources\":[");
  for c in &sources_chunks {
    out.extend_from_slice(c);
  }
  if has_source_contents {
    out.extend_from_slice(sc_header);
    for c in &sc_chunks {
      out.extend_from_slice(c);
    }
  }
  out.extend_from_slice(&ignore_buf);
  out.extend_from_slice(b"],\"mappings\":\"");
  out.extend_from_slice(mappings.as_bytes());
  out.push(b'"');
  out.extend_from_slice(&suffix);
  debug_assert_eq!(out.len(), total_len);
  // SAFETY: every segment appended to `out` is valid UTF-8 (ASCII JSON punctuation, `itoa` digits,
  // `json_escape_simd::escape_into` UTF-8 output, and `mappings: String`).
  unsafe { String::from_utf8_unchecked(out) }
}

pub fn emit_sourcemap(
  options: &NormalizedBundlerOptions,
  code: &mut String,
  map: &mut SourceMap,
  map_filename: &str,
  debug_id: u128,
) -> BuildResult<Option<OutputAsset>> {
  if options.sourcemap_debug_ids && options.sourcemap.is_some() {
    let debug_id_str = uuid_v4_string_from_u128(debug_id);
    map.set_debug_id(&debug_id_str);

    process_sourcemap_related_reference(code, |source| {
      source.push_str("# debugId=");
      source.push_str(debug_id_str.as_str());
      Ok(())
    })?;
  }

  if let Some(sourcemap) = &options.sourcemap {
    match sourcemap {
      SourceMapType::File | SourceMapType::Hidden => {
        let source = encode_sourcemap_to_json_string_fast(map);
        if matches!(sourcemap, SourceMapType::File) {
          process_sourcemap_related_reference(code, |source| {
            source.push_str("# sourceMappingURL=");
            source.push_str(&sourcemap_file_url(options, map_filename)?);
            Ok(())
          })?;
        }
        return Ok(Some(OutputAsset {
          filename: map_filename.into(),
          immutable: false,
          source: source.into(),
          original_file_names: vec![],
          names: vec![],
        }));
      }
      SourceMapType::Inline => {
        let data_url = map.to_data_url();
        process_sourcemap_related_reference(code, |source| {
          source.push_str("# sourceMappingURL=");
          source.push_str(&data_url);
          Ok(())
        })?;
      }
    }
  }

  Ok(None)
}

pub fn sourcemap_file_url(
  options: &NormalizedBundlerOptions,
  map_filename: &str,
) -> BuildResult<String> {
  match &options.sourcemap_base_url {
    Some(url_string) => {
      let encoded_filename: Cow<'_, str> =
        utf8_percent_encode(map_filename, SOURCEMAP_FILENAME_ENCODE_SET).into();
      let url = Url::parse(url_string)
        .and_then(|base| base.join(&encoded_filename))
        .map_err_to_unhandleable()?;
      Ok(url.into())
    }
    None => {
      let filename = Path::new(map_filename)
        .file_name()
        .ok_or(anyhow::anyhow!("should have filename"))?
        .to_string_lossy();
      let encoded_filename: Cow<'_, str> =
        utf8_percent_encode(&filename, SOURCEMAP_FILENAME_ENCODE_SET).into();
      Ok(encoded_filename.into_owned())
    }
  }
}

fn process_sourcemap_related_reference(
  source: &mut String,
  mut reference_body_processor: impl FnMut(&mut String) -> BuildResult<()>,
) -> BuildResult<()> {
  source.push_str("\n//");
  reference_body_processor(source)
}

#[cfg(test)]
mod tests {
  use super::{emit_sourcemap, prepare_sourcemap};
  use rolldown_common::{
    NormalizedBundlerOptions, SourceMapIgnoreList, SourceMapPathTransform, SourceMapType,
  };
  use rolldown_sourcemap::{SourceMap, SourceMapBuilder};

  #[tokio::test]
  async fn null_sources_keep_their_indices_and_skip_path_callbacks() {
    let options = NormalizedBundlerOptions {
      sourcemap_ignore_list: Some(SourceMapIgnoreList::new(std::sync::Arc::new(|sources, _| {
        assert_eq!(sources, ["input.js"]);
        Box::pin(async { Ok(vec![true]) })
      }))),
      sourcemap_path_transform: Some(SourceMapPathTransform::new(std::sync::Arc::new(
        |sources, _| {
          assert_eq!(sources, ["input.js"]);
          Box::pin(async { Ok(vec!["renamed.js".into()]) })
        },
      ))),
      ..Default::default()
    };
    let dir = std::env::current_dir().unwrap();
    let input = dir.join("input.js").to_string_lossy().into_owned();
    let mut map = SourceMap::new(
      None,
      vec![],
      None,
      vec![None, Some(input.into())],
      vec![],
      Box::new([]),
      None,
    );
    prepare_sourcemap(&options, &mut map, &dir, "out.js").await.unwrap();
    assert_eq!(map.get_sources().collect::<Vec<_>>(), [None, Some("renamed.js")]);
    assert_eq!(map.get_ignore_list(), Some(&[1][..]));
  }

  #[tokio::test]
  async fn null_sources_survive_relative_path_normalization() {
    let dir = std::env::current_dir().unwrap();
    let input = dir.join("input.js").to_string_lossy().into_owned();
    let mut map = SourceMap::new(
      None,
      vec![],
      None,
      vec![None, Some(input.into())],
      vec![],
      Box::new([]),
      None,
    );
    prepare_sourcemap(&NormalizedBundlerOptions::default(), &mut map, &dir, "out.js")
      .await
      .unwrap();
    assert_eq!(map.get_sources().collect::<Vec<_>>(), [None, Some("input.js")]);
  }

  #[tokio::test]
  async fn static_ignore_list_matches_relative_paths_at_their_original_indices() {
    let dir = std::env::current_dir().unwrap().join("vendor");
    let options = NormalizedBundlerOptions {
      sourcemap_ignore_list: Some(SourceMapIgnoreList::from_string_or_regex(
        rolldown_utils::pattern_filter::StringOrRegex::String("vendor".into()),
      )),
      ..Default::default()
    };
    let file = |path: &str| Some(dir.join(path).to_str().unwrap().to_owned().into());
    let mut map = SourceMap::new(
      None,
      vec![],
      None,
      vec![file("app.js"), None, file("vendor/lib.js")],
      vec![],
      Box::new([]),
      None,
    );
    prepare_sourcemap(&options, &mut map, &dir, "out.js").await.unwrap();
    assert_eq!(
      map.get_sources().collect::<Vec<_>>(),
      [Some("app.js"), None, Some("vendor/lib.js")]
    );
    assert_eq!(map.get_ignore_list(), Some(&[2][..]));
  }

  #[test]
  fn sourcemap_filenames_remain_in_comments() {
    let options =
      NormalizedBundlerOptions { sourcemap: Some(SourceMapType::File), ..Default::default() };
    let mut map = SourceMapBuilder::default().into_sourcemap().into_owned();
    let filename = "test\u{2028}(filename,{}).map";
    let mut code = String::from("export const value = 42;");
    let asset = emit_sourcemap(&options, &mut code, &mut map, filename, 0).unwrap().unwrap();
    assert_eq!(asset.filename.as_str(), filename);
    assert_eq!(
      code,
      "export const value = 42;\n\
       //# sourceMappingURL=test%E2%80%A8(filename,%7B%7D).map"
    );
  }

  #[test]
  fn sourcemap_urls_preserve_filename_data() {
    for base_url in [None, Some("https://example.test/base*/")] {
      for (filename, encoded_filename) in [
        ("space #?%*.map", "space%20%23%3F%25*.map"),
        ("line\n\r\u{2028}\u{2029}.map", "line%0A%0D%E2%80%A8%E2%80%A9.map"),
        // spellchecker:ignore-next-line
        ("café.map", "caf%C3%A9.map"),
      ] {
        let options = NormalizedBundlerOptions {
          sourcemap: Some(SourceMapType::File),
          sourcemap_base_url: base_url.map(String::from),
          ..Default::default()
        };
        let mut map = SourceMapBuilder::default().into_sourcemap().into_owned();
        let mut code = String::new();
        emit_sourcemap(&options, &mut code, &mut map, filename, 0).unwrap();
        let base_url = base_url.unwrap_or_default();
        assert_eq!(code, format!("\n//# sourceMappingURL={base_url}{encoded_filename}"));
      }
    }
  }
}
