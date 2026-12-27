use crate::chunk::Chunk;

use super::locator::Location;
use oxc_sourcemap::{SourceMap, Token};
use std::borrow::Cow;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Hires {
  #[default]
  False,
  True,
  Boundary,
}

pub struct SourcemapBuilder<'a> {
  hires: Hires,
  generated_code_line: u32,
  /// `generated_code_column` is calculated based on utf-16.
  generated_code_column: u32,
  sourcemap_locations: &'a [u32],
  source_id: u32,
  tokens: Vec<Token>,
}

impl<'a> SourcemapBuilder<'a> {
  pub fn new(hires: Hires, sourcemap_locations: &'a [u32], token_capacity: usize) -> Self {
    Self {
      hires,
      generated_code_line: 0,
      generated_code_column: 0,
      sourcemap_locations,
      source_id: 0,
      tokens: Vec::with_capacity(token_capacity),
    }
  }

  pub fn into_source_map(self, s: (&str, &str), n: Vec<Cow<'static, str>>) -> SourceMap<'static> {
    let own = |v: &str| vec![Some(Cow::Owned(v.to_owned()))];
    SourceMap::new(None, n, None, own(s.0), own(s.1), self.tokens.into_boxed_slice(), None)
  }

  pub fn generated_line_count(&self) -> usize {
    self.generated_code_line as usize + 1
  }

  fn add_token(&mut self, dl: u32, dc: u32, sl: u32, sc: u32, sid: Option<u32>, nid: Option<u32>) {
    self.tokens.push(Token::new(dl, dc, sl, sc, sid, nid));
  }

  pub fn add_chunk(
    &mut self,
    chunk: &Chunk,
    chunk_start_utf16: u32,
    loc: Location,
    source: &str,
    name_id: Option<u32>,
  ) -> Option<(Location, u32)> {
    if let Some(edited_content) = &chunk.edited_content {
      for line in edited_content.split_inclusive('\n') {
        self.add_token(
          self.generated_code_line,
          self.generated_code_column,
          loc.line,
          loc.column,
          Some(self.source_id),
          name_id,
        );
        if line.ends_with('\n') {
          self.bump_line();
        } else {
          self.generated_code_column += simd_utf16_len::utf16_len(line) as u32;
        }
      }
      None
    } else {
      let chunk_content = chunk.span.text(source);
      let (s, u, locs) = (chunk_content, chunk_start_utf16, !self.sourcemap_locations.is_empty());
      Some(match self.hires {
        Hires::False if locs => self.add_original_chunk::<true>(s, u, loc, name_id),
        Hires::False => (self.add_original_chunk_line_starts(s, loc, name_id), u),
        Hires::Boundary if s.is_ascii() => (self.add_ascii_boundary(s.as_bytes(), loc, name_id), u),
        Hires::True if s.is_ascii() => (self.add_ascii_true(s.as_bytes(), loc, name_id), u),
        _ => self.add_original_chunk::<false>(s, u, loc, name_id),
      })
    }
  }

  /// Same as `add_original_chunk::<false>` for [`Hires::False`]: one segment at the start of
  /// each non-empty line. Works a line at a time instead of a char at a time.
  fn add_original_chunk_line_starts(
    &mut self,
    chunk_content: &str,
    mut loc: Location,
    name_id: Option<u32>,
  ) -> Location {
    let (mut gl, mut gc, mut start) = (self.generated_code_line, self.generated_code_column, 0);
    for nl in memchr::memchr_iter(b'\n', chunk_content.as_bytes()) {
      if nl > start {
        self.tokens.push(Token::new(gl, gc, loc.line, loc.column, Some(0), name_id));
      }
      (loc.line, loc.column, gl, gc, start) = (loc.line + 1, 0, gl + 1, 0, nl + 1);
    }
    if start < chunk_content.len() {
      self.tokens.push(Token::new(gl, gc, loc.line, loc.column, Some(0), name_id));
      let tail = simd_utf16_len::utf16_len(&chunk_content[start..]) as u32;
      (loc.column, gc) = (loc.column + tail, gc + tail);
    }
    (self.generated_code_line, self.generated_code_column) = (gl, gc);
    loc
  }

  fn add_ascii_boundary(&mut self, bytes: &[u8], mut loc: Location, nid: Option<u32>) -> Location {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let (mut gl, mut gc, mut i) = (self.generated_code_line, self.generated_code_column, 0);
    while i < bytes.len() {
      if bytes[i] == b'\n' {
        (loc.line, loc.column, gl, gc, i) = (loc.line + 1, 0, gl + 1, 0, i + 1);
      } else {
        self.tokens.push(Token::new(gl, gc, loc.line, loc.column, Some(0), nid));
        let n = bytes[i..].iter().take_while(|&&c| is_word(c)).count().max(1);
        (i, loc.column, gc) = (i + n, loc.column + n as u32, gc + n as u32);
      }
    }
    (self.generated_code_line, self.generated_code_column) = (gl, gc);
    loc
  }

  fn add_ascii_true(&mut self, bytes: &[u8], mut loc: Location, nid: Option<u32>) -> Location {
    let (mut gl, mut gc, mut start, t) =
      (self.generated_code_line, self.generated_code_column, 0, &mut self.tokens);
    for nl in memchr::memchr_iter(b'\n', bytes) {
      let len = (nl - start) as u32;
      t.extend((0..len).map(|k| Token::new(gl, gc + k, loc.line, loc.column + k, Some(0), nid)));
      (loc.line, loc.column, gl, gc, start) = (loc.line + 1, 0, gl + 1, 0, nl + 1);
    }
    let tail = (bytes.len() - start) as u32;
    t.extend((0..tail).map(|k| Token::new(gl, gc + k, loc.line, loc.column + k, Some(0), nid)));
    (loc.column, self.generated_code_line, self.generated_code_column) =
      (loc.column + tail, gl, gc + tail);
    loc
  }

  fn add_original_chunk<const WITH_LOCATIONS: bool>(
    &mut self,
    chunk_content: &str,
    chunk_start_utf16: u32,
    mut loc: Location,
    name_id: Option<u32>,
  ) -> (Location, u32) {
    let mut source_index = chunk_start_utf16;
    let mut locations = if WITH_LOCATIONS {
      let first = self.sourcemap_locations.partition_point(|&index| index < source_index);
      &self.sourcemap_locations[first..]
    } else {
      &[]
    }
    .iter()
    .copied()
    .peekable();
    let mut new_line = true;
    let mut char_in_hires_boundary = false;
    for char in chunk_content.chars() {
      let char_utf16_len = char.len_utf16() as u32;
      match char {
        '\n' => {
          if WITH_LOCATIONS {
            locations.next_if_eq(&source_index);
          }
          loc.bump_line();
          self.bump_line();
          new_line = true;
          // A newline ends the current word.
          char_in_hires_boundary = false;
        }
        _ => {
          if new_line || !matches!(self.hires, Hires::False) {
            if matches!(self.hires, Hires::Boundary) {
              if char.is_alphanumeric() || char == '_' {
                if !char_in_hires_boundary {
                  self.add_token(
                    self.generated_code_line,
                    self.generated_code_column,
                    loc.line,
                    loc.column,
                    Some(self.source_id),
                    name_id,
                  );
                  char_in_hires_boundary = true;
                }
              } else {
                self.add_token(
                  self.generated_code_line,
                  self.generated_code_column,
                  loc.line,
                  loc.column,
                  Some(self.source_id),
                  name_id,
                );
                char_in_hires_boundary = false;
              }
            } else {
              self.add_token(
                self.generated_code_line,
                self.generated_code_column,
                loc.line,
                loc.column,
                Some(self.source_id),
                name_id,
              );
            }
          }
          if WITH_LOCATIONS {
            while let Some(index) = locations.next_if(|&i| i < source_index + char_utf16_len) {
              // The start of this line or chunk already has a segment.
              if !new_line || index != source_index {
                let delta = index - source_index;
                self.add_token(
                  self.generated_code_line,
                  self.generated_code_column + delta,
                  loc.line,
                  loc.column + delta,
                  Some(self.source_id),
                  name_id,
                );
              }
            }
          }
          loc.column += char_utf16_len;
          self.generated_code_column += char_utf16_len;
          new_line = false;
        }
      }
      if WITH_LOCATIONS {
        source_index += char_utf16_len;
      }
    }
    (loc, source_index)
  }

  pub fn advance(&mut self, content: &str) {
    if content.is_empty() {
      return;
    }
    let mut lines = content.split('\n');

    // SAFETY: In any cases, lines would have at least one element.
    // "".split('\n') would create `[""]`.
    // "\n".split('\n') would create `["", ""]`.
    let last_line = unsafe { lines.next_back().unwrap_unchecked() };
    for _ in lines {
      self.bump_line();
    }
    self.generated_code_column += simd_utf16_len::utf16_len(last_line) as u32;
  }

  fn bump_line(&mut self) {
    self.generated_code_line += 1;
    self.generated_code_column = 0;
  }
}
