use crate::MagicString;

/// Identifies which slice boundary landed strictly inside an edited chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliceAnchorError {
  Start,
  End,
}

impl SliceAnchorError {
  /// Formats the error message using the caller's coordinate system
  /// (UTF-8 byte offset or UTF-16 index).
  pub fn message(self, start: impl std::fmt::Display, end: impl std::fmt::Display) -> String {
    match self {
      Self::Start => format!("Cannot use replaced character {start} as slice start anchor."),
      Self::End => format!("Cannot use replaced character {end} as slice end anchor."),
    }
  }
}

impl std::fmt::Display for SliceAnchorError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Self::Start => f.write_str("Cannot use replaced character as slice start anchor."),
      Self::End => f.write_str("Cannot use replaced character as slice end anchor."),
    }
  }
}

impl std::error::Error for SliceAnchorError {}

impl<'text> MagicString<'text> {
  /// Returns the content of the generated string that corresponds to the original
  /// positions from `start` to `end`.
  ///
  /// If `end` is `None`, it defaults to the original string length. Byte offsets inside a
  /// multi-byte character follow [`Self::slice_bytes`]: they act as interior positions for
  /// chunk checks and widen non-empty ranges to full characters.
  ///
  /// # Errors
  ///
  /// Returns `Err` if `start` or `end` falls strictly inside an edited chunk.
  pub fn slice(&self, start: u32, end: Option<u32>) -> Result<String, String> {
    let end = end.unwrap_or(self.source.len() as u32);
    self.slice_bytes(start, end).map_err(|err| err.message(start, end))
  }

  /// Slices the generated string between two explicit UTF-8 byte offsets in the original
  /// source, returning a typed [`SliceAnchorError`] so callers can format errors in their
  /// own coordinate system (for example, UTF-16 indices).
  ///
  /// `start` and `end` do not need to lie on UTF-8 character boundaries: a byte offset
  /// strictly inside a multi-byte character acts as an interior position for chunk,
  /// intro/outro, and edited-anchor checks, and any non-empty range returns every
  /// character that it touches whole.
  ///
  /// # Errors
  ///
  /// Returns [`SliceAnchorError::Start`] or [`SliceAnchorError::End`] if `start` or `end`
  /// falls strictly inside an edited chunk.
  pub fn slice_bytes(&self, start: u32, end: u32) -> Result<String, SliceAnchorError> {
    // Find start chunk
    let mut chunk_idx = Some(self.first_chunk_idx);
    while let Some(idx) = chunk_idx {
      let chunk = &self.chunks[idx];
      if !(chunk.start() > start || chunk.end() <= start) {
        break;
      }
      // Found end chunk before start
      if chunk.start() < end && chunk.end() >= end {
        return Ok(String::new());
      }
      chunk_idx = chunk.next;
    }

    let Some(start_chunk_idx) = chunk_idx else {
      return Ok(String::new());
    };

    let start_chunk = &self.chunks[start_chunk_idx];
    if start_chunk.edited_content.is_some() && start_chunk.start() != start {
      return Err(SliceAnchorError::Start);
    }

    let mut result = String::new();
    let mut chunk_idx = Some(start_chunk_idx);
    while let Some(idx) = chunk_idx {
      let chunk = &self.chunks[idx];

      // Add intro if this is not the start chunk, or if chunk.start === start
      if idx != start_chunk_idx || chunk.start() == start {
        for intro in chunk.intro.iter() {
          result.push_str(intro.as_ref());
        }
      }

      let contains_end = chunk.start() < end && chunk.end() >= end;
      if contains_end && chunk.edited_content.is_some() && chunk.end() != end {
        return Err(SliceAnchorError::End);
      }

      if let Some(ref edited) = chunk.edited_content {
        // Anchor checks above guarantee edited chunks are never partially sliced.
        result.push_str(edited.as_ref());
      } else {
        let is_start = idx == start_chunk_idx;
        // Compare raw offsets before widening so empty or reversed ranges within a single
        // chunk (including inside the same multi-byte character) return "".
        if !(is_start && contains_end && start >= end) {
          let utf8_start = if is_start {
            self.source.floor_char_boundary(start as usize)
          } else {
            chunk.start() as usize
          };
          let utf8_end = if contains_end {
            self.source.ceil_char_boundary(end as usize)
          } else {
            chunk.end() as usize
          };
          if utf8_start < utf8_end {
            result.push_str(&self.source[utf8_start..utf8_end]);
          }
        }
      }

      // Add outro if this chunk doesn't contain the end, or if chunk.end === end
      if !contains_end || chunk.end() == end {
        for outro in chunk.outro.iter() {
          result.push_str(outro.as_ref());
        }
      }

      if contains_end {
        break;
      }

      chunk_idx = chunk.next;
    }

    Ok(result)
  }
}
