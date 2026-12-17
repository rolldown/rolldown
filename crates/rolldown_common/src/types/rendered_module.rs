use std::{borrow::Cow, sync::Arc};

use derive_more::derive::Debug;
use oxc_str::CompactStr;

/// Code pieces of a rendered module, decoupled from `SourceMap` ownership so chunk joining can
/// move module sourcemaps without cloning while `RenderedModule` retains cheap access to code.
#[derive(Clone, Default, Debug)]
#[expect(clippy::rc_buffer, reason = "Arc<String> wraps owned codegen String without copying")]
pub enum RenderedModuleCode {
  #[default]
  Empty,
  One(Arc<String>),
  Many(Arc<[Arc<String>]>),
}

impl RenderedModuleCode {
  #[expect(clippy::rc_buffer, reason = "Arc<String> wraps owned codegen String without copying")]
  pub fn from_pieces(mut pieces: Vec<Arc<String>>) -> Self {
    match pieces.len() {
      0 => Self::Empty,
      1 => Self::One(pieces.pop().expect("checked len == 1")),
      _ => Self::Many(Arc::from(pieces.into_boxed_slice())),
    }
  }
}

#[derive(Clone, Default, Debug)]
#[debug("RenderedModule")]
pub struct RenderedModule {
  inner_code: RenderedModuleCode,
  pub rendered_exports: Vec<CompactStr>,
  pub exec_order: u32,
}

impl RenderedModule {
  pub fn new(
    inner_code: RenderedModuleCode,
    rendered_exports: Vec<CompactStr>,
    exec_order: u32,
  ) -> Self {
    Self { inner_code, rendered_exports, exec_order }
  }

  /// Borrowed when the module rendered one piece; several pieces are joined.
  pub fn code(&self) -> Option<Cow<'_, str>> {
    match &self.inner_code {
      RenderedModuleCode::Empty => None,
      RenderedModuleCode::One(code) => Some(Cow::Borrowed(code.as_str())),
      RenderedModuleCode::Many(sources) => {
        let mut code = String::with_capacity(self.rendered_byte_length());
        for (index, source) in sources.iter().enumerate() {
          if index > 0 {
            code.push('\n');
          }
          code.push_str(source);
        }
        Some(Cow::Owned(code))
      }
    }
  }

  pub fn has_code(&self) -> bool {
    !matches!(self.inner_code, RenderedModuleCode::Empty)
  }

  /// Length of the rendered code in UTF-8 bytes, the unit of the package size report.
  /// `rendered_utf16_length` is the unit JavaScript sees as `code.length`.
  pub fn rendered_byte_length(&self) -> usize {
    match &self.inner_code {
      RenderedModuleCode::Empty => 0,
      RenderedModuleCode::One(code) => code.len(),
      RenderedModuleCode::Many(sources) => {
        sources.iter().map(|source| source.len()).sum::<usize>() + sources.len().saturating_sub(1)
      }
    }
  }

  /// Length of the rendered code in UTF-16 code units, which is what JavaScript's `String.prototype.length`
  /// returns for `code`. Computed from the source pieces without joining or copying them.
  pub fn rendered_utf16_length(&self) -> usize {
    match &self.inner_code {
      RenderedModuleCode::Empty => 0,
      RenderedModuleCode::One(code) => simd_utf16_len::utf16_len(code),
      RenderedModuleCode::Many(sources) => {
        sources.iter().map(|source| simd_utf16_len::utf16_len(source)).sum::<usize>()
          + sources.len().saturating_sub(1)
      }
    }
  }
}
