use std::borrow::Cow;
use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::{
  MagicString,
  source_map::{
    locator::{Location, Locator},
    sourcemap_builder::{Hires, SourcemapBuilder},
  },
};

#[derive(Debug)]
pub struct SourceMapOptions {
  pub include_content: bool,
  pub source: Arc<str>,
  pub hires: Hires,
}

impl Default for SourceMapOptions {
  fn default() -> Self {
    Self { include_content: false, source: "".into(), hires: Hires::default() }
  }
}

impl MagicString<'_> {
  /// Registers a UTF-16 index in the original source for maps with [`Hires::False`].
  /// If the index falls within a non-newline character in an unedited chunk,
  /// the map includes a segment for that index.
  pub fn add_sourcemap_location(&mut self, index: u32) {
    if let Some(&last) = self.sourcemap_locations.last() {
      if last == index {
        return;
      }
      self.sourcemap_locations_sorted &= last < index;
    }
    self.sourcemap_locations.push(index);
  }

  /// Returns the registered UTF-16 indices in the original source.
  /// Each index appears once. The indices are in ascending order.
  pub fn sourcemap_locations(&mut self) -> &[u32] {
    self.sort_sourcemap_locations();
    &self.sourcemap_locations
  }

  fn sort_sourcemap_locations(&mut self) {
    if !self.sourcemap_locations_sorted {
      self.sourcemap_locations.sort_unstable();
      self.sourcemap_locations.dedup();
      self.sourcemap_locations_sorted = true;
    }
  }

  /// Generates a source map.
  /// For [`Hires::False`], this method sorts the registered indices in place if necessary.
  pub fn source_map(&mut self, opts: SourceMapOptions) -> oxc_sourcemap::SourceMap<'static> {
    self.build_source_map(opts).0
  }

  /// Returns the source map and the number of output lines.
  /// The count includes lines with no mapping segments.
  pub fn source_map_with_generated_line_count(
    &mut self,
    opts: SourceMapOptions,
  ) -> (oxc_sourcemap::SourceMap<'static>, usize) {
    let (map, line_count) = self.build_source_map(opts);
    // The global outro adds no mapping segments, so the builder skips it.
    // Count the newlines in the global outro separately.
    let outro_lines = self.outro.iter().map(|frag| frag.matches('\n').count()).sum::<usize>();
    (map, line_count + outro_lines)
  }

  fn build_source_map(
    &mut self,
    opts: SourceMapOptions,
  ) -> (oxc_sourcemap::SourceMap<'static>, usize) {
    if matches!(opts.hires, Hires::False) {
      self.sort_sourcemap_locations();
    }
    let (len, monotonic) = (self.source.len(), self.iter_chunks().is_sorted_by_key(|c| c.start()));
    let cap = match opts.hires {
      Hires::True => len,
      Hires::Boundary => len / 2,
      Hires::False => (len / 32).max(self.chunks.len()) + self.sourcemap_locations.len(),
    };
    let mut source_builder = SourcemapBuilder::new(opts.hires, &self.sourcemap_locations, cap);

    // Seed `names` with every stored range up front, so the array reflects what was replaced
    // rather than whatever chunks happen to line up. A chunk only carries a name when its own
    // span is exactly one of those ranges — a range split across chunks stays in `names` with
    // no mapping pointing at it, which is what magic-string does.
    let names = self
      .stored_names_ordered()
      .into_iter()
      .map(|(name, _)| Cow::Owned(name.to_owned()))
      .collect();

    self.intro.iter().for_each(|frag| {
      source_builder.advance(frag);
    });

    let fallback = (!monotonic).then(|| {
      let map = precompute_utf16_index_map(&self.source, self.iter_chunks().map(|c| c.start()));
      (Locator::new(&self.source), map)
    });
    let need_u16 = matches!(opts.hires, Hires::False) && !self.sourcemap_locations.is_empty();
    let (mut byte_pos, mut u16_pos, mut loc) = (0u32, 0u32, Location { line: 0, column: 0 });

    self.iter_chunks().for_each(|chunk| {
      chunk.intro.iter().for_each(|frag| {
        source_builder.advance(frag);
      });
      let (chunk_loc, chunk_u16) = if let Some((locator, map)) = &fallback {
        let u = map[&chunk.start()];
        (locator.locate(u), u)
      } else {
        if chunk.start() > byte_pos {
          let s = &self.source[byte_pos as usize..chunk.start() as usize];
          if let Some(nl) = memchr::memrchr(b'\n', s.as_bytes()) {
            loc.line += memchr::memchr_iter(b'\n', &s.as_bytes()[..=nl]).count() as u32;
            loc.column = simd_utf16_len::utf16_len(&s[nl + 1..]) as u32;
            u16_pos += if need_u16 { simd_utf16_len::utf16_len(s) as u32 } else { 0 };
          } else {
            let n = simd_utf16_len::utf16_len(s) as u32;
            (loc.column, u16_pos) = (loc.column + n, u16_pos + u32::from(need_u16) * n);
          }
          byte_pos = chunk.start();
        }
        (loc, u16_pos)
      };
      let name_id = (chunk.keep_in_mappings && chunk.is_edited())
        .then(|| self.stored_names.get(chunk.span.text(&self.source)).copied())
        .flatten();

      if let Some((l, u)) =
        source_builder.add_chunk(chunk, chunk_u16, chunk_loc, &self.source, name_id)
      {
        (loc, u16_pos, byte_pos) = (l, u, chunk.end());
      }

      chunk.outro.iter().for_each(|frag| {
        source_builder.advance(frag);
      });
    });

    let generated_line_count = source_builder.generated_line_count();
    let mut source_map = source_builder.into_source_map((&opts.source, &self.source), names);

    if self.ignore_list {
      // The source is always at index 0 for a single MagicString instance.
      source_map.set_ignore_list(vec![0]);
    }

    (source_map, generated_line_count)
  }
}

fn precompute_utf16_index_map(
  source: &str,
  byte_indices: impl Iterator<Item = u32>,
) -> FxHashMap<u32, u32> {
  // Chunk traversal order may not be sorted (e.g. after relocate()), so sort is required.
  let mut byte_indices: Vec<u32> = byte_indices.collect();
  byte_indices.sort_unstable();
  let mut index: u32 = 0;
  let mut index_utf16: u32 = 0;
  let mut map: FxHashMap<u32, u32> =
    FxHashMap::with_capacity_and_hasher(byte_indices.len(), Default::default());
  for &i in &byte_indices {
    index_utf16 += simd_utf16_len::utf16_len(&source[index as usize..i as usize]) as u32;
    index = i;
    map.insert(i, index_utf16);
  }
  map
}
