#![expect(clippy::inherent_to_string)]

use std::sync::{Arc, OnceLock};

use napi::bindgen_prelude::{Array, Either, This, Undefined};
use napi::{Env, JsString};
use napi_derive::napi;
use oxc_napi::JsRegExp;
use rolldown_sourcemap::{JSONSourceMap, SourceMap};
use rolldown_utils::base64::to_standard_base64;
use rolldown_utils::js_regex::{HybridMatch, HybridRegex};
use serde::Serialize;
use string_wizard::{MagicString, MagicStringOptions, SourceMapOptions, UpdateOptions};

/// Internal representation preserving the original JS format (flat `[start, end]` vs nested
/// `[[start, end], ...]`) so the getter returns the same shape the user passed in.
#[derive(Clone)]
enum IndentExclusionRanges {
  Flat(Vec<i64>),
  Nested(Vec<Vec<i64>>),
}

impl IndentExclusionRanges {
  fn from_either(either: Either<Vec<Vec<i64>>, Vec<i64>>) -> Self {
    match either {
      Either::A(nested) => Self::Nested(nested),
      Either::B(flat) => Self::Flat(flat),
    }
  }

  fn to_either(&self) -> Either<Vec<Vec<i64>>, Vec<i64>> {
    match self {
      Self::Flat(v) => Either::B(v.clone()),
      Self::Nested(v) => Either::A(v.clone()),
    }
  }
}

/// Normalizes an `Either<Vec<Vec<i64>>, Vec<i64>>` (nested or flat exclusion ranges from JS)
/// into `Vec<(u32, u32)>` byte-offset pairs suitable for the Rust indent implementation.
/// The `offset` is applied to each index before UTF-16→byte conversion, matching the
/// behavior of every other position-based API in this binding.
fn normalize_exclude_ranges(
  ranges: &Either<Vec<Vec<i64>>, Vec<i64>>,
  mapper: &Utf16ToByteMapper,
  source: &str,
  offset: i64,
) -> Vec<(u32, u32)> {
  let pairs: Vec<(i64, i64)> = match ranges {
    Either::B(flat) => {
      if flat.len() >= 2 {
        vec![(flat[0], flat[1])]
      } else {
        vec![]
      }
    }
    Either::A(nested) => {
      nested.iter().filter_map(|r| if r.len() >= 2 { Some((r[0], r[1])) } else { None }).collect()
    }
  };

  pairs
    .into_iter()
    .filter_map(|(s, e)| {
      let s_with_offset = u32::try_from(s + offset).ok()?;
      let e_with_offset = u32::try_from(e + offset).ok()?;
      let start = mapper.utf16_to_byte(source, s_with_offset)?;
      let end = mapper.utf16_to_byte(source, e_with_offset)?;
      Some((start, end))
    })
    .collect()
}

/// Serializable source map matching the SourceMap V3 specification.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SerializableSourceMap<'a> {
  version: u32,
  #[serde(skip_serializing_if = "Option::is_none")]
  file: Option<&'a String>,
  sources: &'a Vec<Option<String>>,
  #[serde(skip_serializing_if = "Option::is_none")]
  sources_content: Option<&'a Vec<Option<String>>>,
  names: &'a Vec<String>,
  mappings: &'a String,
  #[serde(rename = "x_google_ignoreList", skip_serializing_if = "Option::is_none")]
  x_google_ignore_list: Option<&'a Vec<u32>>,
}

/// Result of resolving a UTF-16 code unit index against a UTF-8 source string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedUtf16 {
  /// UTF-8 byte offset at this UTF-16 position (for a low surrogate, the byte offset
  /// immediately after the enclosing 4-byte supplementary character).
  byte_offset: u32,
  /// `true` when the UTF-16 index landed strictly inside a 4-byte supplementary character
  /// (on its low surrogate). In that case, `byte_offset >= 4` and the character spans
  /// `source[byte_offset - 4..byte_offset]`.
  is_low_surrogate: bool,
}

/// Character-boundary checkpoint that maps a UTF-16 code unit offset to a UTF-8 byte offset.
#[derive(Clone, Copy)]
struct Checkpoint {
  utf16: u32,
  byte: u32,
}

/// Backing representation initialized lazily on the first positional lookup.
#[derive(Clone)]
enum MapperInner {
  /// Pure ASCII source: the UTF-16 index equals the UTF-8 byte offset for all `0..=len`.
  /// Uses zero heap bytes.
  Ascii(u32),
  /// Non-ASCII source: strictly increasing character-boundary checkpoints covering
  /// `[ascii_prefix..=byte_len]`, shared across `clone()` and `snip()` through `Arc`.
  ///
  /// Invariants:
  /// - `checkpoints.len() >= 2`
  /// - `checkpoints[0]` is `(ascii_prefix, ascii_prefix)` where `source[..ascii_prefix]` is ASCII
  /// - `checkpoints.last()` is `(utf16_len, byte_len)`
  /// - An interval `[c0, c1]` with `(c1.byte - c0.byte) == (c1.utf16 - c0.utf16)` is pure ASCII
  ///   and resolves in O(1) without scanning `source`
  /// - Any non-ASCII interval has byte length `<= BLOCK_BYTES`
  NonAscii(Arc<[Checkpoint]>),
}

/// Returns the byte index of the first non-ASCII byte (`>= 0x80`), or `bytes.len()` if pure ASCII.
#[inline]
fn find_first_non_ascii(bytes: &[u8]) -> usize {
  const CHUNK: usize = 32;
  let mut i = 0;
  while i + CHUNK <= bytes.len() {
    if !bytes[i..i + CHUNK].is_ascii() {
      return i + bytes[i..i + CHUNK].iter().position(|&b| b >= 0x80).unwrap();
    }
    i += CHUNK;
  }
  i + bytes[i..].iter().position(|&b| b >= 0x80).unwrap_or(bytes.len() - i)
}

/// Encodes the 4-byte supplementary UTF-8 character starting at `source[byte_pos..]`
/// into its `[high, low]` UTF-16 surrogate pair.
#[inline]
fn decode_surrogate_pair(source: &str, byte_pos: usize) -> [u16; 2] {
  let ch = source[byte_pos..byte_pos + 4]
    .chars()
    .next()
    .expect("4-byte UTF-8 sequence must start a valid supplementary char");
  let mut buf = [0u16; 2];
  ch.encode_utf16(&mut buf);
  buf
}

impl MapperInner {
  /// Maximum byte span for a non-ASCII checkpoint block and minimum byte length for a skipped
  /// ASCII run. Must be at least 4 so `str::floor_char_boundary` always advances past any UTF-8 char.
  const BLOCK_BYTES: usize = 256;

  #[expect(clippy::cast_possible_truncation, reason = "JS strings are < 4 GiB in UTF-8")]
  fn build(source: &str) -> Self {
    const {
      assert!(Self::BLOCK_BYTES >= 4);
    }

    let bytes = source.as_bytes();
    let len = bytes.len();
    debug_assert!(u32::try_from(len).is_ok());

    let ascii_prefix = find_first_non_ascii(bytes);
    if ascii_prefix == len {
      return Self::Ascii(len as u32);
    }

    let mut checkpoints =
      vec![Checkpoint { utf16: ascii_prefix as u32, byte: ascii_prefix as u32 }];

    let mut b = ascii_prefix;
    let mut u = ascii_prefix as u32;

    while b < len {
      if len - b >= Self::BLOCK_BYTES && bytes[b..b + Self::BLOCK_BYTES].is_ascii() {
        let ascii_run = Self::BLOCK_BYTES + find_first_non_ascii(&bytes[b + Self::BLOCK_BYTES..]);
        b += ascii_run;
        u += ascii_run as u32;
      } else {
        let next_b = source.floor_char_boundary(b.saturating_add(Self::BLOCK_BYTES));
        u += simd_utf16_len::utf16_len_bytes(&bytes[b..next_b]) as u32;
        b = next_b;
      }
      checkpoints.push(Checkpoint { utf16: u, byte: b as u32 });
    }

    Self::NonAscii(Arc::from(checkpoints))
  }
}

/// Lazy mapper between UTF-16 code unit positions (JS string indices) and UTF-8 byte offsets.
///
/// JavaScript strings are UTF-16 encoded, so all indices from JS are UTF-16 code unit positions.
/// Characters outside the BMP (for example, emoji `🤷`) use 2 UTF-16 code units (a surrogate pair)
/// but are a single 4-byte UTF-8 `char`.
///
/// Construction allocates nothing and does not scan `source`. Lookups within a small leading ASCII
/// prefix (`<= 256` bytes) also resolve directly without initializing the index. On the first
/// remaining positional query, pure ASCII sources resolve to an inline length (0 heap bytes), and
/// non-ASCII sources build a compact `Arc<[Checkpoint]>` index that subsequent `clone()` and
/// `snip()` calls share without copying.
#[derive(Clone)]
struct Utf16ToByteMapper {
  inner: OnceLock<MapperInner>,
}

enum FastLookup<'a> {
  /// Offset resolves identically in UTF-16 and UTF-8 (pure ASCII prefix or pure ASCII source).
  Identity,
  /// Offset is past the end of `source`.
  OutOfBounds,
  /// Non-ASCII checkpoint table for full lookup.
  NonAscii(&'a [Checkpoint]),
}

impl Utf16ToByteMapper {
  /// Maximum leading ASCII prefix checked directly while uninitialized.
  /// Handles common header insertions (for example `"use strict"` or license comments near the
  /// start of a multi-MB chunk) in O(k) without scanning the rest of `source` or allocating
  /// checkpoints.
  const SMALL_ASCII_PREFIX_LIMIT: usize = MapperInner::BLOCK_BYTES;

  #[inline]
  fn new() -> Self {
    Self { inner: OnceLock::new() }
  }

  #[inline]
  fn clear(&mut self) {
    self.inner.take();
  }

  #[inline]
  fn get_or_init(&self, source: &str) -> &MapperInner {
    self.inner.get_or_init(|| MapperInner::build(source))
  }

  #[inline]
  fn fast_lookup(&self, source: &str, offset: u32) -> FastLookup<'_> {
    if offset == 0 {
      return FastLookup::Identity;
    }
    let inner = match self.inner.get() {
      Some(inner) => inner,
      None => {
        let idx = offset as usize;
        if idx > source.len() {
          return FastLookup::OutOfBounds;
        }
        if idx <= Self::SMALL_ASCII_PREFIX_LIMIT && source.as_bytes()[..idx].is_ascii() {
          return FastLookup::Identity;
        }
        self.get_or_init(source)
      }
    };
    match inner {
      MapperInner::Ascii(len) => {
        if offset <= *len {
          FastLookup::Identity
        } else {
          FastLookup::OutOfBounds
        }
      }
      MapperInner::NonAscii(checkpoints) => FastLookup::NonAscii(checkpoints),
    }
  }

  /// Resolves a UTF-16 code unit index to its UTF-8 byte offset and whether it lands on a
  /// low surrogate (strictly inside a 4-byte supplementary character).
  fn resolve_utf16(&self, source: &str, utf16_offset: u32) -> Option<ResolvedUtf16> {
    let checkpoints = match self.fast_lookup(source, utf16_offset) {
      FastLookup::Identity => {
        return Some(ResolvedUtf16 { byte_offset: utf16_offset, is_low_surrogate: false });
      }
      FastLookup::OutOfBounds => return None,
      FastLookup::NonAscii(checkpoints) => checkpoints,
    };

    if utf16_offset <= checkpoints[0].utf16 {
      return Some(ResolvedUtf16 { byte_offset: utf16_offset, is_low_surrogate: false });
    }
    let end = *checkpoints.last().unwrap();
    if utf16_offset >= end.utf16 {
      return (utf16_offset == end.utf16)
        .then_some(ResolvedUtf16 { byte_offset: end.byte, is_low_surrogate: false });
    }

    let pos = checkpoints.partition_point(|c| c.utf16 <= utf16_offset) - 1;
    let c0 = checkpoints[pos];
    let c1 = checkpoints[pos + 1];
    if c1.byte - c0.byte == c1.utf16 - c0.utf16 {
      return Some(ResolvedUtf16 {
        byte_offset: c0.byte + (utf16_offset - c0.utf16),
        is_low_surrogate: false,
      });
    }

    let bytes = source.as_bytes();
    let mut b = c0.byte;
    let mut u = c0.utf16;
    loop {
      if u == utf16_offset {
        return Some(ResolvedUtf16 { byte_offset: b, is_low_surrogate: false });
      }
      let (db, du) = match bytes[b as usize] {
        0x00..=0x7F => (1, 1),
        0x80..=0xDF => (2, 1),
        0xE0..=0xEF => (3, 1),
        _ => (4, 2),
      };
      b += db;
      u += du;
      if u > utf16_offset {
        // Only a 4-byte supplementary char (`du == 2`) can step past `utf16_offset`, meaning
        // `utf16_offset` landed on its low surrogate and `b` is now the byte offset after it.
        return Some(ResolvedUtf16 { byte_offset: b, is_low_surrogate: true });
      }
    }
  }

  #[inline]
  fn utf16_to_byte(&self, source: &str, utf16_offset: u32) -> Option<u32> {
    self.resolve_utf16(source, utf16_offset).map(|r| r.byte_offset)
  }

  /// Returns the UTF-16 code unit count of the original string.
  /// This matches JavaScript's `String.prototype.length`.
  #[inline]
  fn utf16_len(&self, source: &str) -> i64 {
    match self.get_or_init(source) {
      MapperInner::Ascii(len) => i64::from(*len),
      MapperInner::NonAscii(checkpoints) => i64::from(checkpoints.last().unwrap().utf16),
    }
  }

  /// Converts a UTF-8 byte offset to a UTF-16 code unit offset.
  /// Returns `None` if the byte offset is past the end of the string.
  #[expect(clippy::cast_possible_truncation, reason = "JS strings are < 4 GiB in UTF-8")]
  fn byte_to_utf16(&self, source: &str, byte_offset: u32) -> Option<u32> {
    let checkpoints = match self.fast_lookup(source, byte_offset) {
      FastLookup::Identity => return Some(byte_offset),
      FastLookup::OutOfBounds => return None,
      FastLookup::NonAscii(checkpoints) => checkpoints,
    };

    if byte_offset <= checkpoints[0].byte {
      return Some(byte_offset);
    }
    let end = *checkpoints.last().unwrap();
    if byte_offset >= end.byte {
      return (byte_offset == end.byte).then_some(end.utf16);
    }

    let pos = checkpoints.partition_point(|c| c.byte <= byte_offset) - 1;
    let c0 = checkpoints[pos];
    let c1 = checkpoints[pos + 1];
    if c1.byte - c0.byte == c1.utf16 - c0.utf16 {
      return Some(c0.utf16 + (byte_offset - c0.byte));
    }

    let target = source.ceil_char_boundary(byte_offset as usize);
    Some(c0.utf16 + simd_utf16_len::utf16_len(&source[c0.byte as usize..target]) as u32)
  }

  /// Normalizes a potentially negative index to a positive index.
  /// Negative indices count from the end of the string (matching original magic-string behavior).
  #[inline]
  fn normalize_index(&self, source: &str, index: i64) -> i64 {
    if index < 0 {
      let len = self.utf16_len(source);
      if len > 0 { ((index % len) + len) % len } else { index }
    } else {
      index
    }
  }
}

#[napi(object)]
#[derive(Default)]
pub struct BindingMagicStringOptions {
  pub filename: Option<String>,
  pub offset: Option<i64>,
  pub indent_exclusion_ranges: Option<Either<Vec<Vec<i64>>, Vec<i64>>>,
  pub ignore_list: Option<bool>,
  /// The resolution of the sourcemaps generated from this instance: `true`, `false` or
  /// `"boundary"`. It applies to the map that Rolldown generates when a hook returns this
  /// instance without a `map`, and to `generateMap()` without `hires`. When it is not set,
  /// Rolldown uses `"boundary"` and `generateMap()` uses `false`.
  #[napi(ts_type = "boolean | 'boundary'")]
  pub hires: Option<Either<bool, String>>,
}

/// @inline
#[napi(object)]
#[derive(Default)]
pub struct BindingUpdateOptions {
  /// Whether anything that was appended/prepended to the range will be overwritten along with the original content.
  pub overwrite: Option<bool>,
  /// Stores the replaced content in the generated sourcemap's `names` field.
  pub store_name: Option<bool>,
}

/// @inline
#[napi(object)]
#[derive(Default)]
pub struct BindingOverwriteOptions {
  /// Whether only the content is overwritten, or anything that was appended/prepended to the range as well.
  pub content_only: Option<bool>,
  /// Stores the replaced content in the generated sourcemap's `names` field.
  pub store_name: Option<bool>,
}

/// @inline
#[napi(object)]
#[derive(Default)]
pub struct BindingIndentOptions {
  /// An array of [start, end] character ranges to be excluded from the indentation.
  ///
  /// This is useful for (e.g.) multiline strings.
  pub exclude: Option<Either<Vec<Vec<i64>>, Vec<i64>>>,
}

/// @inline
#[napi(object)]
#[derive(Default)]
pub struct BindingSourceMapOptions {
  /// The filename for the generated file (goes into `map.file`)
  pub file: Option<String>,
  /// The filename of the original source (goes into `map.sources`)
  pub source: Option<String>,
  /// Whether to include the original content in `map.sourcesContent` array
  pub include_content: Option<bool>,
  /// Accepts boolean or string: true, false, "boundary"
  /// - true: high-resolution sourcemaps (character-level)
  /// - false: low-resolution sourcemaps (line-level) - default
  /// - "boundary": high-resolution only at word boundaries
  pub hires: Option<Either<bool, String>>,
}

/// A source map object with properties matching the SourceMap V3 specification.
#[napi]
pub struct BindingSourceMap {
  json: JSONSourceMap,
}

/// A decoded source map with mappings as an array of arrays instead of VLQ-encoded string.
#[napi]
pub struct BindingDecodedMap {
  inner: SourceMap,
  json: JSONSourceMap,
  generated_line_count: usize,
}

#[napi]
impl BindingSourceMap {
  /// The source map version (always 3).
  #[napi(getter)]
  pub fn version(&self) -> u32 {
    3
  }

  /// The generated file name.
  #[napi(getter)]
  pub fn file(&self) -> Option<String> {
    self.json.file.clone()
  }

  /// The list of original source files.
  #[napi(getter)]
  pub fn sources(&self) -> Vec<String> {
    self.json.sources.iter().map(|source| source.clone().unwrap_or_default()).collect()
  }

  /// The original source contents (if `includeContent` was true).
  #[napi(getter)]
  pub fn sources_content(&self) -> Vec<Option<String>> {
    self.json.sources_content.clone().unwrap_or_default()
  }

  /// The list of symbol names used in mappings.
  #[napi(getter)]
  pub fn names(&self) -> Vec<String> {
    self.json.names.clone()
  }

  /// The VLQ-encoded mappings string.
  #[napi(getter)]
  pub fn mappings(&self) -> String {
    self.json.mappings.clone()
  }

  /// The list of source indices that should be excluded from debugging, or `undefined` when
  /// the map has none. `magic-string` leaves the field out in that case.
  #[napi(getter, js_name = "x_google_ignoreList")]
  pub fn x_google_ignore_list(&self) -> Either<Vec<u32>, Undefined> {
    self.json.ignore_list.clone().map_or(Either::B(()), Either::A)
  }

  /// Returns the source map as a JSON string.
  #[napi]
  pub fn to_string(&self) -> String {
    let serializable = SerializableSourceMap {
      version: 3,
      file: self.json.file.as_ref(),
      sources: &self.json.sources,
      sources_content: self.json.sources_content.as_ref(),
      names: &self.json.names,
      mappings: &self.json.mappings,
      x_google_ignore_list: self.json.ignore_list.as_ref(),
    };
    serde_json::to_string(&serializable).expect("should be able to serialize source map")
  }

  /// Returns the source map as a base64-encoded data URL.
  #[napi]
  pub fn to_url(&self) -> String {
    let json = self.to_string();
    let base64 = to_standard_base64(&json);
    format!("data:application/json;charset=utf-8;base64,{base64}")
  }
}

#[napi]
impl BindingDecodedMap {
  /// The source map version (always 3).
  #[napi(getter)]
  pub fn version(&self) -> u32 {
    3
  }

  /// The generated file name.
  #[napi(getter)]
  pub fn file(&self) -> Option<String> {
    self.json.file.clone()
  }

  /// The list of original source files.
  #[napi(getter)]
  pub fn sources(&self) -> Vec<String> {
    self.json.sources.iter().map(|source| source.clone().unwrap_or_default()).collect()
  }

  /// The original source contents (if `includeContent` was true).
  #[napi(getter)]
  pub fn sources_content(&self) -> Vec<Option<String>> {
    self.json.sources_content.clone().unwrap_or_default()
  }

  /// The list of symbol names used in mappings.
  #[napi(getter)]
  pub fn names(&self) -> Vec<String> {
    self.json.names.clone()
  }

  /// The decoded mappings as an array of line arrays.
  /// Each line is an array of segments, where each segment is [generatedColumn, sourceIndex, originalLine, originalColumn, nameIndex?].
  #[napi(getter)]
  pub fn mappings(&self) -> Vec<Vec<Vec<i64>>> {
    let mut lines: Vec<Vec<Vec<i64>>> = vec![Vec::new(); self.generated_line_count];

    for token in self.inner.get_tokens() {
      let current_line = token.get_dst_line();

      let mut segment: Vec<i64> = vec![i64::from(token.get_dst_col())];

      if let Some(source_id) = token.get_source_id() {
        segment.push(i64::from(source_id));
        segment.push(i64::from(token.get_src_line()));
        segment.push(i64::from(token.get_src_col()));

        if let Some(name_id) = token.get_name_id() {
          segment.push(i64::from(name_id));
        }
      }

      lines[current_line as usize].push(segment);
    }

    lines
  }

  /// The list of source indices that should be excluded from debugging, or `undefined` when
  /// the map has none. `magic-string` leaves the field out in that case.
  #[napi(getter, js_name = "x_google_ignoreList")]
  pub fn x_google_ignore_list(&self) -> Either<Vec<u32>, Undefined> {
    self.json.ignore_list.clone().map_or(Either::B(()), Either::A)
  }
}

#[napi]
pub struct BindingMagicString<'a> {
  inner: MagicString<'a>,
  utf16_to_byte_mapper: Utf16ToByteMapper,
  pub(crate) offset: i64,
  indent_exclusion_ranges: Option<IndentExclusionRanges>,
  ignore_list: bool,
  /// Set once `sendMagicString` has moved `inner` out to the native sourcemap channel.
  /// The JS object outlives that move, so every method that touches `inner` has to refuse
  /// rather than silently operate on the empty `MagicString` left behind.
  consumed: bool,
}

impl<'a> BindingMagicString<'a> {
  /// Moves the inner `MagicString` out for delivery to the sourcemap worker, marking this
  /// instance unusable. Errors if the instance was already consumed: repeating the transfer
  /// would hand the empty `MagicString` left behind by the first move to the sourcemap
  /// channel, silently replacing the real map. See [`Self::consumed`].
  pub(crate) fn take_inner(&mut self) -> napi::Result<MagicString<'a>> {
    self.ensure_live()?;
    self.consumed = true;
    // Every method that reads the UTF-16 mapper refuses a consumed instance, so release its
    // `Arc<[Checkpoint]>` handle now rather than waiting for JS garbage collection.
    self.utf16_to_byte_mapper.clear();
    Ok(std::mem::take(&mut self.inner))
  }

  /// Errors if this instance was already consumed by `sendMagicString`.
  fn ensure_live(&self) -> napi::Result<()> {
    if self.consumed {
      return Err(napi::Error::from_reason(
        "This MagicString was already passed to `sendMagicString()`, which moves its contents \
         into the native sourcemap channel. Finish reading and editing it before returning it \
         from the `transform` hook.",
      ));
    }
    Ok(())
  }

  /// Resolves the `hires` of a `generateMap()` call: the value of the call, else the `hires`
  /// option of this instance, else `false`. A string other than `"boundary"` counts as `false`.
  fn resolve_hires(&self, hires: Option<&Either<bool, String>>) -> string_wizard::Hires {
    match hires {
      None => self.inner.hires().unwrap_or(string_wizard::Hires::False),
      Some(Either::A(true)) => string_wizard::Hires::True,
      Some(Either::B(s)) if s == "boundary" => string_wizard::Hires::Boundary,
      Some(_) => string_wizard::Hires::False,
    }
  }

  fn build_source_map(
    &mut self,
    options: Option<BindingSourceMapOptions>,
  ) -> napi::Result<(SourceMap, usize)> {
    self.ensure_live()?;
    let opts = options.unwrap_or_default();
    let hires = self.resolve_hires(opts.hires.as_ref());
    let (mut source_map, generated_line_count) =
      self.inner.source_map_with_generated_line_count(SourceMapOptions {
        source: opts.source.map(Into::into).unwrap_or_else(|| "".into()),
        include_content: opts.include_content.unwrap_or(false),
        hires,
      });

    if let Some(file) = opts.file {
      source_map.set_file(&file);
    }

    Ok((source_map, generated_line_count))
  }
}

#[napi]
impl BindingMagicString<'_> {
  #[napi(constructor)]
  pub fn new(source: String, options: Option<BindingMagicStringOptions>) -> napi::Result<Self> {
    if u32::try_from(source.len()).is_err() {
      return Err(napi::Error::from_reason(
        "Source string exceeds maximum supported size of 4 GiB",
      ));
    }
    let utf16_to_byte_mapper = Utf16ToByteMapper::new();
    let opts = options.unwrap_or_default();
    let offset = opts.offset.unwrap_or(0);
    let indent_exclusion_ranges =
      opts.indent_exclusion_ranges.map(IndentExclusionRanges::from_either);
    let ignore_list = opts.ignore_list.unwrap_or(false);
    // Unlike the `hires` of `generateMap()`, an unknown string is an error here: the value
    // stays on the instance, so a typo would silently change every map generated from it.
    let hires = match opts.hires {
      None => None,
      Some(Either::A(true)) => Some(string_wizard::Hires::True),
      Some(Either::A(false)) => Some(string_wizard::Hires::False),
      Some(Either::B(s)) if s == "boundary" => Some(string_wizard::Hires::Boundary),
      Some(Either::B(s)) => {
        return Err(napi::Error::from_reason(format!(
          "Invalid `hires` option {s:?}. Expected `true`, `false` or `\"boundary\"`."
        )));
      }
    };
    let magic_string_options = MagicStringOptions { filename: opts.filename, ignore_list, hires };
    Ok(Self {
      inner: MagicString::with_options(source, magic_string_options),
      utf16_to_byte_mapper,
      offset,
      indent_exclusion_ranges,
      ignore_list,
      consumed: false,
    })
  }

  /// @group Properties
  #[napi(getter)]
  pub fn original(&self) -> napi::Result<&str> {
    self.ensure_live()?;
    Ok(self.inner.source())
  }

  /// @group Properties
  #[napi(getter)]
  pub fn filename(&self) -> napi::Result<Option<&str>> {
    self.ensure_live()?;
    Ok(self.inner.filename())
  }

  /// @internal
  #[napi(getter)]
  pub fn indent_exclusion_ranges(&self) -> Option<Either<Vec<Vec<i64>>, Vec<i64>>> {
    self.indent_exclusion_ranges.as_ref().map(IndentExclusionRanges::to_either)
  }

  /// @internal
  #[napi(getter)]
  pub fn ignore_list(&self) -> bool {
    self.ignore_list
  }

  /// The `hires` option of this instance, or `null` when it is not set.
  /// @internal
  #[napi(getter, ts_return_type = "boolean | 'boundary' | null")]
  pub fn hires(&self) -> napi::Result<Option<Either<bool, &'static str>>> {
    self.ensure_live()?;
    Ok(self.inner.hires().map(|hires| match hires {
      string_wizard::Hires::True => Either::A(true),
      string_wizard::Hires::False => Either::A(false),
      string_wizard::Hires::Boundary => Either::B("boundary"),
    }))
  }

  /// @internal
  #[napi(getter)]
  pub fn get_offset(&self) -> i64 {
    self.offset
  }

  /// @internal
  #[napi(setter)]
  pub fn set_offset(&mut self, offset: i64) {
    self.offset = offset;
  }

  /// Performs regex-based replace on the original source string.
  /// When `global` is true, replaces all matches; otherwise replaces only the first.
  /// Handles `$&`, `$$`, and `$N` substitution patterns in the replacement string.
  ///
  /// NOTE: Uses `HybridRegex` which tries `regex::Regex` first (orders of magnitude
  /// faster) and only falls back to the ECMAScript engine when the pattern uses syntax
  /// not supported by the `regex` crate (e.g. backreferences, lookaround).
  /// Sticky (`y`) flag always uses the ECMAScript path since `regex` doesn't support it,
  /// and `lastIndex` is respected via `find_from`.
  fn regex_replace(&mut self, js_regex: &JsRegExp, replacement: &str) -> napi::Result<Option<u32>> {
    let global = js_regex.flags.contains('g');
    let flags_without_g: String = js_regex.flags.chars().filter(|&c| c != 'g').collect();
    let reg = HybridRegex::with_flags(&js_regex.source, &flags_without_g)
      .map_err(|e| napi::Error::from_reason(format!("Invalid regex: {e}")))?;
    let source = self.inner.source();

    let is_sticky = js_regex.flags.contains('y');

    // Only non-global sticky regexes update `lastIndex` from this return value; global regexes
    // always reset `lastIndex` to 0 and non-sticky regexes leave `lastIndex` unchanged.
    let mut last_match_end_utf16: Option<u32> = None;

    // Collect into Vec to release the borrow on `source` before mutating `self.inner`.
    #[expect(clippy::cast_possible_truncation)]
    let overwrites: Vec<(u32, u32, String)> = if !global && !is_sticky {
      // Single non-sticky replace.
      reg
        .find_first(source)
        .and_then(|m| {
          let range = m.range();
          let matched = &source[range.clone()];
          let rep = apply_replacement_ecma(replacement, matched, &m, source);
          (rep != matched).then_some((range.start as u32, range.end as u32, rep))
        })
        .into_iter()
        .collect()
    } else {
      match reg.as_optimized_for(source) {
        Some(r) => {
          // The `regex` crate path is only used for non-sticky patterns
          // (`HybridRegex::with_flags` sends the `y` flag to the ECMAScript engine).
          // For non-sticky regexes, JS resets `lastIndex` before matching, so we
          // always start from the beginning.
          r.captures_iter(source)
            .filter_map(|caps| {
              let full = caps.get(0).unwrap();
              let matched = full.as_str();
              let group_count = caps.len();
              let rep = apply_replacement_regex(replacement, matched, &caps, group_count);
              (rep != matched).then(|| (full.start() as u32, full.end() as u32, rep))
            })
            .collect()
        }
        None => {
          // For global regexes, JS resets lastIndex to 0 before matching.
          // For non-global sticky, use the caller's lastIndex (converted from UTF-16 to byte offset).
          // If lastIndex is out of bounds, sticky must immediately fail (no match).
          let start = if global || !is_sticky {
            0
          } else {
            match self.utf16_to_byte_mapper.utf16_to_byte(source, js_regex.last_index) {
              Some(byte_offset) => byte_offset as usize,
              None => return Ok(None),
            }
          };

          if is_sticky {
            // Sticky: only accept contiguous matches starting at `start`.
            // For non-global sticky, this is at most one match.
            let mut results = Vec::new();
            let mut pos = start;
            let matches = reg
              .find_from(source, start)
              .expect("fallback regex should use the ECMAScript engine");
            for m in matches {
              let range = m.range();
              if range.start != pos {
                break; // non-contiguous — stop
              }
              pos = range.end;
              let matched = &source[range.clone()];
              let rep = apply_replacement_ecma(replacement, matched, &m, source);
              if rep != matched {
                results.push((range.start as u32, range.end as u32, rep));
              }
              if !global {
                // Track match end even for no-op matches (replacement == matched text).
                last_match_end_utf16 =
                  self.utf16_to_byte_mapper.byte_to_utf16(source, range.end as u32);
                break; // non-global: one match only
              }
            }
            results
          } else {
            // Global non-sticky
            reg
              .find_from(source, 0)
              .expect("fallback regex should use the ECMAScript engine")
              .filter_map(|m| {
                let range = m.range();
                let matched = &source[range.clone()];
                let rep = apply_replacement_ecma(replacement, matched, &m, source);
                (rep != matched).then_some((range.start as u32, range.end as u32, rep))
              })
              .collect()
          }
        }
      }
    };

    for (start, end, rep) in overwrites {
      self
        .inner
        .update_with(start, end, rep, UpdateOptions { overwrite: true, keep_original: false })
        .map_err(napi::Error::from_reason)?;
    }
    Ok(last_match_end_utf16)
  }

  /// Applies `self.offset` to a u32 character index.
  /// Returns an error if the resulting index would be negative (underflow).
  #[inline]
  fn apply_offset_u32(&self, index: u32) -> napi::Result<u32> {
    let result = i64::from(index) + self.offset;
    if result < 0 || result > i64::from(u32::MAX) {
      return Err(napi::Error::from_reason(format!(
        "index {index} is out of bounds with offset {}",
        self.offset
      )));
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(result as u32)
  }

  /// Applies `self.offset` to an i64 character index.
  /// Uses saturating addition to avoid undefined behaviour on extreme offset values.
  #[inline]
  fn apply_offset_i64(&self, index: i64) -> i64 {
    index.saturating_add(self.offset)
  }

  /// Resolves a UTF-16 insertion index (with `self.offset` already applied) to a UTF-8 byte
  /// offset and rejects splits inside a surrogate pair on an already-edited chunk.
  ///
  /// A UTF-16 index inside a surrogate pair has no byte equivalent. `magic-string` splits
  /// the chunk there (into lone surrogates, which UTF-8 cannot hold), so on unedited content
  /// we round to the character boundary instead — but on an edited chunk `magic-string`
  /// throws, and rounding would swallow that error and place content at a boundary the
  /// caller never named.
  fn resolve_insert_byte_index(&self, utf16_index: u32) -> napi::Result<Option<u32>> {
    let Some(resolved) = self.utf16_to_byte_mapper.resolve_utf16(self.inner.source(), utf16_index)
    else {
      return Ok(None);
    };
    if resolved.is_low_surrogate
      && self.inner.is_range_within_edited_chunk(resolved.byte_offset - 4, resolved.byte_offset)
    {
      return Err(napi::Error::from_reason("Cannot split a chunk that has already been edited"));
    }
    Ok(Some(resolved.byte_offset))
  }

  #[napi]
  pub fn replace<'s>(
    &'s mut self,
    this: This<'s>,
    from: String,
    to: String,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    self.inner.replace(&from, to).map_err(napi::Error::from_reason)?;
    Ok(this)
  }

  #[napi]
  pub fn replace_all<'s>(
    &'s mut self,
    this: This<'s>,
    from: String,
    to: String,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    self.inner.replace_all(&from, to).map_err(napi::Error::from_reason)?;
    Ok(this)
  }

  /// Returns the UTF-16 offset past the match for non-global sticky regexes, or -1 otherwise
  /// (including when no match was found).
  /// The JS wrapper uses this to update `lastIndex` on the caller's RegExp.
  /// Global/sticky behavior is derived from the regex's own flags.
  /// @internal
  #[napi(js_name = "replaceRegex")]
  pub fn replace_regex(
    &mut self,
    #[napi(ts_arg_type = "RegExp")] from: JsRegExp,
    to: String,
  ) -> napi::Result<i32> {
    self.ensure_live()?;
    let last_end = self.regex_replace(&from, &to)?;
    #[expect(clippy::cast_possible_wrap)]
    Ok(last_end.map_or(-1, |v| v as i32))
  }

  /// Prepends the string with the specified content.
  #[napi]
  pub fn prepend<'s>(&'s mut self, this: This<'s>, content: String) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    self.inner.prepend(content);
    Ok(this)
  }

  /// Appends the specified content to the end of the string.
  #[napi]
  pub fn append<'s>(&'s mut self, this: This<'s>, content: String) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    self.inner.append(content);
    Ok(this)
  }

  /// Same as `s.appendLeft(...)`, except that the inserted content will go before any previous appends or prepends at index
  #[napi]
  pub fn prepend_left<'s>(
    &'s mut self,
    this: This<'s>,
    index: u32,
    content: String,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    // Match original magic-string: out-of-bound indices fall through to prepend_intro
    let index = self.apply_offset_u32(index)?;
    match self.resolve_insert_byte_index(index)? {
      Some(byte_index) => {
        self.inner.prepend_left(byte_index, content).map_err(napi::Error::from_reason)?;
      }
      None => {
        self.inner.prepend(content);
      }
    }
    Ok(this)
  }

  /// Same as `s.appendRight(...)`, except that the inserted content will go before any previous appends or prepends at index
  #[napi]
  pub fn prepend_right<'s>(
    &'s mut self,
    this: This<'s>,
    index: u32,
    content: String,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    // Match original magic-string: out-of-bound indices fall through to prepend_outro
    let index = self.apply_offset_u32(index)?;
    match self.resolve_insert_byte_index(index)? {
      Some(byte_index) => {
        self.inner.prepend_right(byte_index, content).map_err(napi::Error::from_reason)?;
      }
      None => {
        self.inner.prepend_outro(content);
      }
    }
    Ok(this)
  }

  /// Appends the specified `content` at the `index` in the original string.
  ///
  /// If a range *ending* with `index` is subsequently moved, the insert will be moved with it.
  #[napi]
  pub fn append_left<'s>(
    &'s mut self,
    this: This<'s>,
    index: u32,
    content: String,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    // Match original magic-string: out-of-bound indices fall through to append_intro
    let index = self.apply_offset_u32(index)?;
    match self.resolve_insert_byte_index(index)? {
      Some(byte_index) => {
        self.inner.append_left(byte_index, content).map_err(napi::Error::from_reason)?;
      }
      None => {
        self.inner.append_intro(content);
      }
    }
    Ok(this)
  }

  /// Appends the specified `content` at the `index` in the original string.
  ///
  /// If a range *starting* with `index` is subsequently moved, the insert will be moved with it.
  #[napi]
  pub fn append_right<'s>(
    &'s mut self,
    this: This<'s>,
    index: u32,
    content: String,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    // Match original magic-string: out-of-bound indices fall through to append_outro
    let index = self.apply_offset_u32(index)?;
    match self.resolve_insert_byte_index(index)? {
      Some(byte_index) => {
        self.inner.append_right(byte_index, content).map_err(napi::Error::from_reason)?;
      }
      None => {
        self.inner.append(content);
      }
    }
    Ok(this)
  }

  /// Replaces the characters from `start` to `end` with content, along with the appended/prepended content in that range.
  ///
  /// The same restrictions as `s.remove()` apply.
  ///
  /// It may be preferred to use `s.update(...)` instead if you wish to avoid overwriting the appended/prepended content.
  #[napi]
  pub fn overwrite<'s>(
    &'s mut self,
    this: This<'s>,
    start: u32,
    end: u32,
    content: String,
    options: Option<BindingOverwriteOptions>,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    let source = self.inner.source();
    let start_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, self.apply_offset_u32(start)?)
      .ok_or_else(|| napi::Error::from_reason("Invalid start character index"))?;
    let end_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, self.apply_offset_u32(end)?)
      .ok_or_else(|| napi::Error::from_reason("Invalid end character index"))?;
    let (content_only, store_name) = options
      .map_or((false, false), |o| (o.content_only.unwrap_or(false), o.store_name.unwrap_or(false)));
    self
      .inner
      .update_with(
        start_byte,
        end_byte,
        content,
        string_wizard::UpdateOptions { overwrite: !content_only, keep_original: store_name },
      )
      .map_err(napi::Error::from_reason)?;
    Ok(this)
  }

  /// Returns the generated string.
  #[napi]
  pub fn to_string(&self) -> napi::Result<String> {
    self.ensure_live()?;
    Ok(self.inner.to_string())
  }

  /// Indicates if the string has been changed.
  #[napi]
  pub fn has_changed(&self) -> napi::Result<bool> {
    self.ensure_live()?;
    Ok(self.inner.has_changed())
  }

  /// Returns the length of the generated string, counting only content attached to the original characters.
  ///
  /// Content that sits outside the string body is not counted, so `s.length()` and `s.toString().length` can disagree.
  /// `s.prepend()` and `s.append()` always land outside the body, as do inserts made before the first character or after the last one.
  #[napi]
  pub fn length(&self) -> napi::Result<u32> {
    self.ensure_live()?;
    // JS measures string length in UTF-16 code units, so this must use `len_utf16` rather
    // than `len`, which counts UTF-8 bytes and over-reports for any non-ASCII source.
    #[expect(clippy::cast_possible_truncation, reason = "files are < 4GB")]
    {
      Ok(self.inner.len_utf16() as u32)
    }
  }

  /// Returns `true` if the resulting source is empty (disregarding white space).
  #[napi]
  pub fn is_empty(&self) -> napi::Result<bool> {
    self.ensure_live()?;
    Ok(self.inner.is_empty())
  }

  /// Removes the characters from `start` to `end` (of the original string, not the generated string).
  ///
  /// Content appended or prepended at positions strictly inside the range is removed along with it, while content attached at `start` or `end` is preserved. Use `s.overwrite( start, end, '' )` to remove the range including its edge inserts. Repeated removals and removals with partially overlapping ranges are allowed.
  #[napi]
  pub fn remove<'s>(&'s mut self, this: This<'s>, start: i64, end: i64) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    let source = self.inner.source();
    // Apply offset, then handle negative indices (matching reset/slice pattern)
    let start = self.utf16_to_byte_mapper.normalize_index(source, self.apply_offset_i64(start));
    let end = self.utf16_to_byte_mapper.normalize_index(source, self.apply_offset_i64(end));

    if start == end {
      return Ok(this);
    }

    // Convert character indices to byte indices
    // indices are non-negative after normalize_index and files are < 4GB
    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let start_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, start as u32)
      .ok_or_else(|| napi::Error::from_reason("Character is out of bounds"))?;

    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let end_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, end as u32)
      .ok_or_else(|| napi::Error::from_reason("Character is out of bounds"))?;

    self.inner.remove(start_byte, end_byte).map_err(napi::Error::from_reason)?;
    Ok(this)
  }

  /// Replaces the characters from `start` to `end` with content.
  ///
  /// The same restrictions as `s.remove()` apply.
  ///
  /// Without `overwrite`, all of that content is kept, no matter how earlier edits have split the range: content attached at start stays in front of the new content, and the rest follows it in its original order.
  ///
  /// `s.update(start, end, content)` is equivalent to `s.overwrite(start, end, content, { contentOnly: true })`.
  #[napi]
  pub fn update<'s>(
    &'s mut self,
    this: This<'s>,
    start: u32,
    end: u32,
    content: String,
    options: Option<BindingUpdateOptions>,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    let source = self.inner.source();
    let start_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, self.apply_offset_u32(start)?)
      .ok_or_else(|| napi::Error::from_reason("Invalid start character index"))?;
    let end_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, self.apply_offset_u32(end)?)
      .ok_or_else(|| napi::Error::from_reason("Invalid end character index"))?;
    let (overwrite, store_name) = options
      .map_or((false, false), |o| (o.overwrite.unwrap_or(false), o.store_name.unwrap_or(false)));
    self
      .inner
      .update_with(
        start_byte,
        end_byte,
        content,
        string_wizard::UpdateOptions { overwrite, keep_original: store_name },
      )
      .map_err(napi::Error::from_reason)?;
    Ok(this)
  }

  /// @internal
  #[napi]
  pub fn relocate<'s>(
    &'s mut self,
    this: This<'s>,
    start: u32,
    end: u32,
    to: u32,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    let source = self.inner.source();
    let start_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, self.apply_offset_u32(start)?)
      .ok_or_else(|| napi::Error::from_reason("Invalid start character index"))?;
    let end_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, self.apply_offset_u32(end)?)
      .ok_or_else(|| napi::Error::from_reason("Invalid end character index"))?;
    let to_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, self.apply_offset_u32(to)?)
      .ok_or_else(|| napi::Error::from_reason("Invalid to character index"))?;
    self.inner.relocate(start_byte, end_byte, to_byte).map_err(napi::Error::from_reason)?;
    Ok(this)
  }

  /// Moves the characters from `start` to `end` to `index`.
  // Alias for `relocate` to match the original magic-string API.
  #[napi(js_name = "move")]
  pub fn move_<'s>(
    &'s mut self,
    this: This<'s>,
    start: u32,
    end: u32,
    index: u32,
  ) -> napi::Result<This<'s>> {
    self.relocate(this, start, end, index)
  }

  /// Prefixes each line of the string with prefix.
  ///
  /// If prefix is not supplied, the value of `s.getIndentString()` is used.
  #[napi]
  pub fn indent<'s>(
    &'s mut self,
    this: This<'s>,
    indentor: Option<String>,
    options: Option<BindingIndentOptions>,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    let source = self.inner.source();
    // Per-call exclude takes priority; fall back to constructor's indentExclusionRanges.
    let explicit_exclude = options.and_then(|opts| opts.exclude);
    let exclude_ranges = if let Some(ref e) = explicit_exclude {
      normalize_exclude_ranges(e, &self.utf16_to_byte_mapper, source, self.offset)
    } else if let Some(ref stored) = self.indent_exclusion_ranges {
      normalize_exclude_ranges(&stored.to_either(), &self.utf16_to_byte_mapper, source, self.offset)
    } else {
      vec![]
    };

    self
      .inner
      .indent_with(string_wizard::IndentOptions {
        indentor: indentor.as_deref(),
        exclude: &exclude_ranges,
      })
      .map_err(napi::Error::from_reason)?;
    Ok(this)
  }

  /// Trims whitespace or specified characters from the start and end.
  ///
  /// @param charType defaults to `\s`
  #[napi]
  pub fn trim<'s>(
    &'s mut self,
    this: This<'s>,
    char_type: Option<String>,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    self.inner.trim(char_type.as_deref());
    Ok(this)
  }

  /// Trims whitespace or specified characters from the start.
  ///
  /// @param charType defaults to `\s`
  #[napi]
  pub fn trim_start<'s>(
    &'s mut self,
    this: This<'s>,
    char_type: Option<String>,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    self.inner.trim_start(char_type.as_deref());
    Ok(this)
  }

  /// Trims whitespace or specified characters from the end.
  ///
  /// @param charType defaults to `\s`
  #[napi]
  pub fn trim_end<'s>(
    &'s mut self,
    this: This<'s>,
    char_type: Option<String>,
  ) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    self.inner.trim_end(char_type.as_deref());
    Ok(this)
  }

  /// Trims newlines from the start and end.
  #[napi]
  pub fn trim_lines<'s>(&'s mut self, this: This<'s>) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    self.inner.trim_lines();
    Ok(this)
  }

  /// Deprecated method that throws an error directing users to use prependRight or appendLeft.
  /// This matches the original magic-string API which deprecated this method.
  #[napi]
  pub fn insert(&self, _index: u32, _content: String) -> napi::Result<()> {
    Err(napi::Error::from_reason(
      "magicString.insert(...) is deprecated. Use prependRight(...) or appendLeft(...)",
    ))
  }

  /// Returns an independent copy of the MagicString instance, including edits, intro/outro, sourcemap locations, stored names, indent exclusion ranges, offset, filename and ignoreList.
  ///
  /// Later edits to either string do not affect the other.
  #[napi(js_name = "clone")]
  pub fn clone_instance(&self) -> napi::Result<Self> {
    self.ensure_live()?;
    Ok(Self {
      inner: self.inner.clone(),
      utf16_to_byte_mapper: self.utf16_to_byte_mapper.clone(),
      offset: self.offset,
      indent_exclusion_ranges: self.indent_exclusion_ranges.clone(),
      ignore_list: self.ignore_list,
      consumed: false,
    })
  }

  /// Returns the last character of the generated string, or an empty string if empty.
  #[napi]
  pub fn last_char(&self) -> napi::Result<String> {
    self.ensure_live()?;
    Ok(self.inner.last_char().map(|c| c.to_string()).unwrap_or_default())
  }

  /// Returns the content after the last newline in the generated string.
  ///
  /// This returns the whole string if there is no newline.
  #[napi]
  pub fn last_line(&self) -> napi::Result<String> {
    self.ensure_live()?;
    Ok(self.inner.last_line())
  }

  /// Returns the guessed indentation string, or `\t` if none is found.
  ///
  /// This is the value `s.indent()` uses when no prefix is supplied.
  #[napi]
  pub fn get_indent_string(&self) -> napi::Result<&str> {
    self.ensure_live()?;
    Ok(self.inner.get_indent_string())
  }

  /// Returns a clone with content outside the specified range removed.
  #[napi]
  pub fn snip(&self, start: u32, end: u32) -> napi::Result<Self> {
    self.ensure_live()?;
    let source = self.inner.source();
    let start_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, self.apply_offset_u32(start)?)
      .ok_or_else(|| napi::Error::from_reason("Invalid start character index"))?;
    let end_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, self.apply_offset_u32(end)?)
      .ok_or_else(|| napi::Error::from_reason("Invalid end character index"))?;
    Ok(Self {
      inner: self.inner.snip(start_byte, end_byte).map_err(napi::Error::from_reason)?,
      utf16_to_byte_mapper: self.utf16_to_byte_mapper.clone(),
      offset: self.offset,
      indent_exclusion_ranges: self.indent_exclusion_ranges.clone(),
      ignore_list: self.ignore_list,
      consumed: false,
    })
  }

  /// Resets the portion of the string from `start` to `end` to its original content.
  ///
  /// This undoes any modifications made to that range.
  /// Supports negative indices (counting from the end).
  #[napi]
  pub fn reset<'s>(&'s mut self, this: This<'s>, start: i64, end: i64) -> napi::Result<This<'s>> {
    self.ensure_live()?;
    let source = self.inner.source();
    // Apply offset, then handle negative indices (matching original magic-string behavior)
    let start = self.utf16_to_byte_mapper.normalize_index(source, self.apply_offset_i64(start));
    let end = self.utf16_to_byte_mapper.normalize_index(source, self.apply_offset_i64(end));

    // Convert character indices to byte indices
    // indices are non-negative after normalize_index and files are < 4GB
    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let start_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, start as u32)
      .ok_or_else(|| napi::Error::from_reason("Character is out of bounds"))?;

    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let end_byte = self
      .utf16_to_byte_mapper
      .utf16_to_byte(source, end as u32)
      .ok_or_else(|| napi::Error::from_reason("Character is out of bounds"))?;

    self.inner.reset(start_byte, end_byte).map_err(napi::Error::from_reason)?;
    Ok(this)
  }

  /// Returns the content between the specified UTF-16 code unit positions (JS string indices).
  ///
  /// Supports negative indices (counting from the end).
  //
  // When an index falls in the middle of a surrogate pair, the lone surrogate is
  // included in the result (matching the original magic-string / JS behavior).
  // This is done by returning a UTF-16 encoded JS string via `napi_create_string_utf16`.
  #[napi]
  pub fn slice<'env>(
    &self,
    env: &'env Env,
    start: Option<i64>,
    end: Option<i64>,
  ) -> napi::Result<JsString<'env>> {
    self.ensure_live()?;
    let source = self.inner.source();
    // Apply offset to both start and end (including defaults), then normalize negatives
    let start = self.apply_offset_i64(start.unwrap_or(0));

    // When end is omitted, default to the internal string end (char_count) directly,
    // without shifting by offset. Applying offset to the default would shift the end
    // left for negative offsets, collapsing the range to empty.
    let end = match end {
      Some(e) => self.apply_offset_i64(e),
      None => self.utf16_to_byte_mapper.utf16_len(source),
    };

    // Handle negative indices (matching original magic-string behavior)
    let start = self.utf16_to_byte_mapper.normalize_index(source, start);
    let end = self.utf16_to_byte_mapper.normalize_index(source, end);

    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let start_u32 = start as u32;
    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let end_u32 = end as u32;

    // Resolve both endpoints once. If start/end fall on a low surrogate (middle
    // of a surrogate pair), we need special handling:
    // - start at LOW: prepend the lone low surrogate, UTF-8 slice starts after the char.
    // - end at LOW (forward range): exclude the char (`raw_end_byte - 4`) and append its
    //   lone high surrogate.
    // - HIGH surrogate positions already have the correct byte offset (before the char).
    #[expect(clippy::cast_possible_truncation, reason = "JS strings are < 4 GiB in UTF-8")]
    let total_len = source.len() as u32;
    let start_resolved = self.utf16_to_byte_mapper.resolve_utf16(source, start_u32);
    let end_resolved = self.utf16_to_byte_mapper.resolve_utf16(source, end_u32);

    // When start == end, the result is always empty regardless of surrogate position.
    let (start_is_low, end_is_low) = if start_u32 == end_u32 {
      (false, false)
    } else {
      (
        start_resolved.is_some_and(|r| r.is_low_surrogate),
        end_resolved.is_some_and(|r| r.is_low_surrogate),
      )
    };

    let start_byte = start_resolved.map_or(total_len, |r| r.byte_offset);
    let raw_end_byte = end_resolved.map_or(total_len, |r| r.byte_offset);
    // For forward ranges (start < end), when end is a low surrogate we step back 4 bytes
    // (before the supplementary character) so the UTF-8 slice excludes it and we append
    // its lone high surrogate below. For reversed/moved ranges (start > end) this trick
    // does not work because the inner slice sees the end chunk before the start chunk, so
    // we post-process instead.
    let forward_end_split = end_is_low && start_u32 < end_u32;
    let end_byte = if forward_end_split { raw_end_byte - 4 } else { raw_end_byte };
    let utf8_result =
      self.inner.slice(start_byte, Some(end_byte)).map_err(napi::Error::from_reason)?;

    // Fast path: no lone surrogates involved — return the UTF-8 string directly,
    // avoiding the UTF-16 transcoding and allocation.
    if !start_is_low && !end_is_low {
      return env.create_string(&utf8_result);
    }

    // Slow path: build UTF-16 buffer with lone surrogates at the boundaries.
    let mut utf16_buf: Vec<u16> = Vec::new();

    // Only prepend the start's low surrogate for forward ranges. For reversed ranges
    // without moves the inner slice returns "" and we should return "" unchanged.
    if start_is_low && start_u32 < end_u32 {
      utf16_buf.push(decode_surrogate_pair(source, (start_byte - 4) as usize)[1]);
    }

    utf16_buf.extend(utf8_result.encode_utf16());

    if forward_end_split {
      // Forward range: supplementary char was excluded by stepping back 4 bytes; append its high surrogate.
      utf16_buf.push(decode_surrogate_pair(source, end_byte as usize)[0]);
    } else if end_is_low && !utf8_result.is_empty() {
      // Reversed/moved range: the inner slice included the full supplementary character.
      // Remove the trailing low surrogate to leave only the high surrogate,
      // matching JS String.prototype.slice behavior at surrogate boundaries.
      if let Some(&last) = utf16_buf.last() {
        if (0xDC00..=0xDFFF).contains(&last) {
          utf16_buf.pop();
        }
      }
    }

    env.create_string_utf16(&utf16_buf)
  }

  /// Returns the UTF-16 indices in the original source that `addSourcemapLocation()` registers.
  /// Each index appears once. The indices are in ascending order.
  /// @internal
  #[napi(getter, ts_return_type = "Array<number>")]
  pub fn sourcemap_locations<'env>(&mut self, env: &'env Env) -> napi::Result<Array<'env>> {
    self.ensure_live()?;
    let locations = self.inner.sourcemap_locations();
    let length = u32::try_from(locations.len()).map_err(|_| {
      napi::Error::from_reason("Too many sourcemap locations for a JavaScript array")
    })?;
    let mut array = env.create_array(length)?;
    for (index, &location) in (0..length).zip(locations) {
      array.set(index, location)?;
    }
    Ok(array)
  }

  /// Registers a UTF-16 index in the original source for maps with `hires: false`.
  /// If the index falls within a non-newline character in an unedited piece,
  /// the map includes a segment for that index.
  /// The `offset` option does not change this index.
  #[napi]
  pub fn add_sourcemap_location(&mut self, index: u32) -> napi::Result<()> {
    self.ensure_live()?;
    self.inner.add_sourcemap_location(index);
    Ok(())
  }

  /// Generates a source map for the transformations applied to this MagicString.
  /// Returns a BindingSourceMap object with version, file, sources, sourcesContent, names, mappings.
  #[napi]
  pub fn generate_map(
    &mut self,
    options: Option<BindingSourceMapOptions>,
  ) -> napi::Result<BindingSourceMap> {
    let (source_map, generated_line_count) = self.build_source_map(options)?;

    // The encoder stops at the last token. An empty `mappings` string represents one line.
    let mut tokens = source_map.get_tokens();
    let encoded_line_count = tokens
      .nth(tokens.len().saturating_sub(1))
      .map_or(1, |token| token.get_dst_line() as usize + 1);
    let mut json = source_map.to_json();
    json.mappings.extend(std::iter::repeat_n(';', generated_line_count - encoded_line_count));
    Ok(BindingSourceMap { json })
  }

  /// Generates a decoded source map for the transformations applied to this MagicString.
  /// Returns a BindingDecodedMap object with raw mappings in array form, rather than encoded as a string.
  ///
  /// Useful if you need to manipulate the sourcemap further, but most of the time you will use generateMap instead.
  #[napi]
  pub fn generate_decoded_map(
    &mut self,
    options: Option<BindingSourceMapOptions>,
  ) -> napi::Result<BindingDecodedMap> {
    let (source_map, generated_line_count) = self.build_source_map(options)?;
    let json = source_map.to_json();
    Ok(BindingDecodedMap { inner: source_map, json, generated_line_count })
  }
}

/// Applies `$&`, `$$`, and `$N` substitution patterns in a replacement string,
/// matching the original magic-string `_replaceRegexp` semantics (which differ slightly
/// from strict ECMAScript spec — e.g. `$0` resolves to the full match, all consecutive
/// digits are parsed as one group number, not just 1-2 digits).
///
/// `group_count` is the total number of groups including the full match (i.e. JS `match.length`).
/// `get_group` returns the matched text for group index `n` (0 = full match), or `None`.
fn apply_replacement<'a>(
  replacement: &str,
  matched: &str,
  group_count: usize,
  get_group: impl Fn(usize) -> Option<&'a str>,
) -> String {
  // Fast path: no substitution tokens — return replacement as-is.
  if !replacement.contains('$') {
    return replacement.to_owned();
  }
  let mut result = String::with_capacity(replacement.len());
  let bytes = replacement.as_bytes();
  let len = bytes.len();
  let mut i = 0;
  while i < len {
    if bytes[i] == b'$' && i + 1 < len {
      match bytes[i + 1] {
        b'$' => {
          result.push('$');
          i += 2;
        }
        b'&' => {
          result.push_str(matched);
          i += 2;
        }
        b'0'..=b'9' => {
          // Parse all consecutive digits after $
          let start = i + 1;
          let mut end = start + 1;
          while end < len && bytes[end].is_ascii_digit() {
            end += 1;
          }
          let num: usize = replacement[start..end].parse().unwrap_or(0);
          // Match JS semantics: check if group exists (num < match.length)
          if num < group_count {
            if let Some(text) = get_group(num) {
              result.push_str(text);
            }
            // group matched empty or didn't participate — output nothing
            i = end;
          } else {
            // No such group — keep literal `$N`
            result.push_str(&replacement[i..end]);
            i = end;
          }
        }
        _ => {
          result.push('$');
          i += 1;
        }
      }
    } else {
      // Find the next '$' or end of string; copy the span in one shot.
      // This is correct for multi-byte UTF-8 since we only split on ASCII '$'.
      let span_start = i;
      i += 1;
      while i < len && bytes[i] != b'$' {
        i += 1;
      }
      result.push_str(&replacement[span_start..i]);
    }
  }
  result
}

/// `apply_replacement` adapter for `regex::Captures` (fast path).
fn apply_replacement_regex(
  replacement: &str,
  matched: &str,
  caps: &regex::Captures<'_>,
  group_count: usize,
) -> String {
  apply_replacement(replacement, matched, group_count, |n| caps.get(n).map(|m| m.as_str()))
}

/// `apply_replacement` adapter for an ECMAScript match (slow/fallback path).
fn apply_replacement_ecma(
  replacement: &str,
  matched: &str,
  m: &HybridMatch,
  source: &str,
) -> String {
  let group_count = m.group_count();
  apply_replacement(replacement, matched, group_count, |n| m.group(n).map(|range| &source[range]))
}

#[cfg(test)]
mod tests {
  use std::sync::Arc;

  use super::{MapperInner, ResolvedUtf16, Utf16ToByteMapper};

  /// Reference oracle matching the original eager `Vec` mapping semantics.
  #[expect(clippy::cast_possible_truncation)]
  fn oracle_table(s: &str) -> Vec<ResolvedUtf16> {
    let mut table = Vec::with_capacity(s.len() + 1);
    for (byte_idx, ch) in s.char_indices() {
      table.push(ResolvedUtf16 { byte_offset: byte_idx as u32, is_low_surrogate: false });
      if ch.len_utf16() == 2 {
        table.push(ResolvedUtf16 { byte_offset: (byte_idx + 4) as u32, is_low_surrogate: true });
      }
    }
    table.push(ResolvedUtf16 { byte_offset: s.len() as u32, is_low_surrogate: false });
    table
  }

  #[expect(clippy::cast_possible_truncation)]
  fn oracle_byte_to_utf16(table: &[ResolvedUtf16], byte_offset: u32) -> Option<u32> {
    let mut idx = table.partition_point(|e| e.byte_offset < byte_offset);
    if idx < table.len() && table[idx].is_low_surrogate {
      idx += 1;
    }
    (idx < table.len()).then_some(idx as u32)
  }

  #[expect(clippy::cast_possible_truncation)]
  fn assert_matches_oracle(source: &str) {
    let table = oracle_table(source);
    let utf16_len = (table.len() - 1) as u32;
    let byte_len = source.len() as u32;

    // Exercise uninitialized fast-path (small ASCII prefix + past-EOF OOB) before initializing.
    for i in (0..=utf16_len.min(260)).chain(byte_len..=byte_len + 2) {
      let fresh = Utf16ToByteMapper::new();
      assert_eq!(
        fresh.resolve_utf16(source, i),
        table.get(i as usize).copied(),
        "fresh resolve_utf16({i}) mismatch for {source:?}"
      );
    }
    for b in (0..=byte_len.min(260)).chain(byte_len..=byte_len + 2) {
      let fresh = Utf16ToByteMapper::new();
      assert_eq!(
        fresh.byte_to_utf16(source, b),
        oracle_byte_to_utf16(&table, b),
        "fresh byte_to_utf16({b}) mismatch for {source:?}"
      );
    }

    let mapper = Utf16ToByteMapper::new();
    assert_eq!(mapper.utf16_len(source), i64::from(utf16_len), "utf16_len mismatch for {source:?}");

    for i in 0..=utf16_len + 3 {
      assert_eq!(
        mapper.resolve_utf16(source, i),
        table.get(i as usize).copied(),
        "resolve_utf16({i}) mismatch for {source:?}"
      );
    }
    for b in 0..=byte_len + 3 {
      assert_eq!(
        mapper.byte_to_utf16(source, b),
        oracle_byte_to_utf16(&table, b),
        "byte_to_utf16({b}) mismatch for {source:?}"
      );
    }

    if let Some(MapperInner::NonAscii(checkpoints)) = mapper.inner.get() {
      assert!(checkpoints.len() >= 2);
      assert_eq!(checkpoints[0].utf16, checkpoints[0].byte);
      let last = checkpoints.last().unwrap();
      assert_eq!((last.utf16, last.byte), (utf16_len, byte_len));
      for pair in checkpoints.windows(2) {
        assert!(pair[0].utf16 < pair[1].utf16 && pair[0].byte < pair[1].byte);
        assert!(source.is_char_boundary(pair[0].byte as usize));
        assert!(source.is_char_boundary(pair[1].byte as usize));
        let byte_delta = pair[1].byte - pair[0].byte;
        let utf16_delta = pair[1].utf16 - pair[0].utf16;
        if byte_delta != utf16_delta {
          assert!(
            byte_delta <= MapperInner::BLOCK_BYTES as u32,
            "non-ASCII interval exceeded BLOCK_BYTES: {byte_delta}"
          );
        }
      }
    }
  }

  #[test]
  fn differential_against_oracle() {
    let mut cases: Vec<String> = vec![
      String::new(),
      "a".into(),
      "a".repeat(31),
      "a".repeat(32),
      "a".repeat(33),
      "a".repeat(256),
      "a".repeat(257),
      "é".into(),
      "你".into(),
      "🤷".into(),
      "a🤷b".into(),
      "🤷hello".into(),
      "🤷🌍😀🎉".into(),
      "some 🤷\u{200d}♂\u{fe0f} string".into(),
      "a\u{FFFD}b\u{FFFD}".into(),
      format!("{}©", "x".repeat(300)),
      format!("©{}", "x".repeat(300)),
      "你好世界🌍éàü".repeat(40),
      "🤷".repeat(130),
      "你".repeat(200),
      "é".repeat(300),
      format!("é{}你{}🤷{}é", "a".repeat(600), "b".repeat(1000), "c".repeat(255)),
      format!("🤷{}🤷", "a".repeat(2000)),
    ];

    for run in [1, 31, 32, 33, 64, 128, 252, 253, 254, 255, 256, 257] {
      cases.push(format!(
        "{}é{}你{}🤷{}",
        "a".repeat(run),
        "b".repeat(run),
        "c".repeat(run),
        "d".repeat(run)
      ));
      cases.push(format!("🤷{}é{}你{}", "a".repeat(run), "b".repeat(run), "c".repeat(run)));
    }

    for case in &cases {
      assert_matches_oracle(case);
    }

    // Confirm mid-source ASCII-run compression creates an O(1) interval before EOF.
    let mid_ascii_case = format!("🤷{}🤷", "a".repeat(2000));
    let mid_mapper = Utf16ToByteMapper::new();
    let _ = mid_mapper.utf16_len(&mid_ascii_case);
    let Some(MapperInner::NonAscii(checkpoints)) = mid_mapper.inner.get() else {
      panic!("expected NonAscii mapper");
    };
    #[expect(clippy::cast_possible_truncation)]
    let byte_len = mid_ascii_case.len() as u32;
    assert!(checkpoints.windows(2).any(|w| {
      let d_byte = w[1].byte - w[0].byte;
      d_byte == w[1].utf16 - w[0].utf16 && d_byte >= 256 && w[1].byte < byte_len
    }));
  }

  #[test]
  fn differential_against_oracle_seeded_random() {
    const NON_ASCII_POOL: &[char] = &[
      '\u{0080}',
      'é',
      '©',
      '\u{07FF}',
      '\u{0800}',
      '你',
      '\u{FFFD}',
      '\u{FFFF}',
      '\u{10000}',
      '🤷',
      '\u{10FFFF}',
    ];
    const BOUNDARY_RUNS: &[usize] =
      &[0, 1, 2, 31, 32, 33, 64, 128, 252, 253, 254, 255, 256, 257, 300, 520];

    let mut state = 0x1234_5678_u32;
    let mut next_usize = |upper: usize| -> usize {
      state ^= state << 13;
      state ^= state >> 17;
      state ^= state << 5;
      (state as usize) % upper
    };

    for _ in 0..90 {
      let mut src = String::new();
      let segments = 1 + next_usize(8);
      for _ in 0..segments {
        let run = if next_usize(3) != 0 {
          BOUNDARY_RUNS[next_usize(BOUNDARY_RUNS.len())]
        } else {
          next_usize(320)
        };
        for _ in 0..run {
          src.push('a');
        }
        let count = 1 + next_usize(64);
        for _ in 0..count {
          src.push(NON_ASCII_POOL[next_usize(NON_ASCII_POOL.len())]);
        }
      }
      assert_matches_oracle(&src);
    }
  }

  #[test]
  fn lazy_ascii_prefix_and_arc_sharing_invariants() {
    assert!(std::mem::size_of::<Utf16ToByteMapper>() <= 24);

    // 1. Index 0 and non-negative normalize stay lazy even on non-ASCII sources.
    let mut mapper = Utf16ToByteMapper::new();
    let non_ascii = format!("/* © */ {}", "a".repeat(4096));
    assert!(mapper.inner.get().is_none());
    assert_eq!(mapper.utf16_to_byte(&non_ascii, 0), Some(0));
    assert_eq!(mapper.byte_to_utf16(&non_ascii, 0), Some(0));
    assert_eq!(mapper.normalize_index(&non_ascii, 10), 10);
    assert!(mapper.inner.get().is_none());

    // 2. Small leading ASCII prefix (<= 256 B), exact EOF, and past-EOF OOB stay lazy.
    let prefix = "a".repeat(256);
    let prefixed = format!("{prefix}🤷{}", "b".repeat(4096));
    for k in [0_u32, 1, 48, 255, 256] {
      let m = Utf16ToByteMapper::new();
      assert_eq!(
        m.resolve_utf16(&prefixed, k),
        Some(ResolvedUtf16 { byte_offset: k, is_low_surrogate: false })
      );
      assert_eq!(m.byte_to_utf16(&prefixed, k), Some(k));
      assert!(m.inner.get().is_none(), "offset {k} should stay lazy");
    }
    let exact_eof = Utf16ToByteMapper::new();
    assert_eq!(exact_eof.utf16_to_byte(&prefix, 256), Some(256));
    assert_eq!(exact_eof.utf16_to_byte(&prefix, 257), None);
    assert_eq!(exact_eof.byte_to_utf16(&prefix, 257), None);
    assert!(exact_eof.inner.get().is_none());

    #[expect(clippy::cast_possible_truncation)]
    let past_end = (prefixed.len() + 1) as u32;
    let oob = Utf16ToByteMapper::new();
    assert_eq!(oob.resolve_utf16(&prefixed, past_end), None);
    assert_eq!(oob.byte_to_utf16(&prefixed, past_end), None);
    assert!(oob.inner.get().is_none());

    // 3. Past the 256-byte prefix or past a non-ASCII byte initializes the mapper.
    let beyond = Utf16ToByteMapper::new();
    assert_eq!(
      beyond.resolve_utf16(&prefixed, 257),
      Some(ResolvedUtf16 { byte_offset: 260, is_low_surrogate: true })
    );
    assert!(beyond.inner.get().is_some());

    // 4. Sparse non-ASCII compresses long ASCII runs; clone shares Arc; clear releases it.
    assert_eq!(mapper.utf16_to_byte(&non_ascii, 100), Some(101));
    let Some(MapperInner::NonAscii(arc1)) = mapper.inner.get() else {
      panic!("expected NonAscii mapper");
    };
    assert!(arc1.len() <= 4);

    let cloned = mapper.clone();
    let Some(MapperInner::NonAscii(arc2)) = cloned.inner.get() else {
      panic!("expected cloned NonAscii mapper");
    };
    assert!(Arc::ptr_eq(arc1, arc2));
    assert_eq!(Arc::strong_count(arc1), 2);

    mapper.clear();
    assert!(mapper.inner.get().is_none());
    assert_eq!(Arc::strong_count(arc2), 1);

    // 5. Pure ASCII stays lazy within 256 B and uses zero-heap `Ascii` past it.
    let ascii = "const x = 1;\n".repeat(100);
    let ascii_mapper = Utf16ToByteMapper::new();
    assert_eq!(ascii_mapper.utf16_to_byte(&ascii, 50), Some(50));
    assert!(ascii_mapper.inner.get().is_none());
    assert_eq!(ascii_mapper.utf16_to_byte(&ascii, 500), Some(500));
    assert!(matches!(ascii_mapper.inner.get(), Some(MapperInner::Ascii(_))));
  }
}
