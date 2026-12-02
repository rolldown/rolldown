use oxc_sourcemap::{ConcatSourceMapBuilder, Token};

use crate::SourceMap;
use crate::source::Source;

/// What `SourceJoiner` puts between a source and the previous one.
///
/// A source is separated from the previous one by a newline unless both were appended under the
/// same non-default separator (see [`SourceJoiner::set_separator`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Separator {
  /// A newline.
  #[default]
  Newline,
  /// Nothing: the source continues the line of the previous one. Used for code fragments printed
  /// without whitespace, so the joined fragments read like one printed program.
  None,
  /// A newline only if the previous source does not end with one.
  LineBreak,
}

impl Separator {
  fn needs_newline(self, joined: &str, next: &str) -> bool {
    match self {
      Self::Newline => true,
      // A printer puts a leading comment that was on its own line on a new line, and a fragment
      // printed on its own starts where the joined program had a line break. Annotation comments
      // are printed inline.
      Self::None => starts_with_own_line_comment(next),
      Self::LineBreak => !joined.ends_with('\n'),
    }
  }
}

/// Whether `code` starts with a comment other than a `@__PURE__`/`@__NO_SIDE_EFFECTS__`
/// annotation.
fn starts_with_own_line_comment(code: &str) -> bool {
  if code.starts_with("//") {
    return true;
  }
  let Some(rest) = code.strip_prefix("/*") else {
    return false;
  };
  let body = rest.split_once("*/").map_or(rest, |(body, _)| body).trim();
  !matches!(body, "@__PURE__" | "#__PURE__" | "@__NO_SIDE_EFFECTS__" | "#__NO_SIDE_EFFECTS__")
}

#[derive(Default)]
pub struct SourceJoiner<'source> {
  inner: Vec<Box<dyn Source + Send + 'source>>,
  /// The separator each source of `inner` was appended under.
  separators: Vec<Separator>,
  separator: Separator,
  prepend_source: Vec<Box<dyn Source + Send + 'source>>,
  pub enable_sourcemap: bool,
  names_len: usize,
  sources_len: usize,
  tokens_len: usize,
  token_chunks_len: usize,
}

impl<'source> SourceJoiner<'source> {
  /// Sets the separator for the sources appended from now on. It applies between two sources
  /// appended under the same separator; a source after one appended under another separator is
  /// still put on a new line.
  pub fn set_separator(&mut self, separator: Separator) {
    self.separator = separator;
  }

  pub fn append_source<T: Source + Send + 'source>(&mut self, source: T) {
    if let Some(sourcemap) = source.sourcemap() {
      self.accumulate_sourcemap_data_size(sourcemap);
    }
    self.inner.push(Box::new(source));
    self.separators.push(self.separator);
  }

  pub fn append_source_dyn(&mut self, source: Box<dyn Source + Send + 'source>) {
    if let Some(sourcemap) = source.sourcemap() {
      self.accumulate_sourcemap_data_size(sourcemap);
    }
    self.inner.push(source);
    self.separators.push(self.separator);
  }

  pub fn prepend_source<T: Source + Send + 'source>(&mut self, source: T) {
    if let Some(sourcemap) = source.sourcemap() {
      self.accumulate_sourcemap_data_size(sourcemap);
    }
    self.prepend_source.push(Box::new(source));
  }

  /// The separator between the source at `index` (in join order) and the previous one.
  fn separator_before(&self, index: usize) -> Separator {
    let separator_of = |index: usize| {
      index
        .checked_sub(self.prepend_source.len())
        .map_or(Separator::Newline, |i| self.separators[i])
    };
    let separator = separator_of(index);
    if separator == separator_of(index - 1) { separator } else { Separator::Newline }
  }

  pub fn join(&mut self) -> (String, Option<SourceMap>) {
    let sources_len = self.prepend_source.len() + self.inner.len();

    let size_hint_of_ret_source = self
      .prepend_source
      .iter()
      .chain(self.inner.iter())
      .map(|source| source.content().len())
      .sum::<usize>()
      + sources_len;
    let mut ret_source = String::with_capacity(size_hint_of_ret_source);

    let sourcemap_builder = self.enable_sourcemap.then(|| {
      ConcatSourceMapBuilder::with_capacity(
        self.names_len,
        self.sources_len,
        self.tokens_len,
        self.token_chunks_len,
      )
    });
    if let Some(mut sourcemap_builder) = sourcemap_builder {
      let separators =
        (1..sources_len).map(|index| self.separator_before(index)).collect::<Vec<_>>();
      let mut line_offset = 0;
      // The UTF-16 column at the end of `ret_source[..column_at]`, advanced lazily: only a source
      // that continues the previous line needs it.
      let (mut column, mut column_at) = (0, 0);
      // Maps added to the builder so far; each adds one token chunk.
      let mut maps_len = 0;
      let mut shifts = Vec::new();
      // Move exclusively owned maps into the builder. A caller may still pass
      // a shared source by reference; keep borrowing that map so its mappings
      // are preserved, then copy only its borrowed strings when detaching.
      for (index, source) in self.prepend_source.iter_mut().chain(self.inner.iter_mut()).enumerate()
      {
        let column_offset =
          if index > 0 && !separators[index - 1].needs_newline(&ret_source, source.content()) {
            column = advance_column(column, &ret_source[column_at..]);
            column_at = ret_source.len();
            column
          } else {
            if index > 0 {
              ret_source.push('\n');
              line_offset += 1;
            }
            0
          };
        ret_source.push_str(source.content());
        let added_tokens = if let Some(map) = source.take_sourcemap() {
          let tokens = map.get_tokens().len();
          sourcemap_builder.add_sourcemap_owned(map, line_offset);
          Some(tokens)
        } else if let Some(map) = source.sourcemap() {
          sourcemap_builder.add_sourcemap(map, line_offset);
          Some(map.get_tokens().len())
        } else {
          None
        };
        if let Some(tokens) = added_tokens {
          if column_offset > 0 {
            shifts.push(ColumnShift {
              map: maps_len,
              line: line_offset,
              column: column_offset,
              tokens,
            });
          }
          maps_len += 1;
        }
        // The line count only advances the offset for a *following* source, so
        // scan it inside this branch — never for the final source, which can be
        // a whole chunk appended without a pre-computed count.
        if index < sources_len - 1 {
          line_offset += source.lines_count();
        }
      }
      let map = sourcemap_builder.into_owned_sourcemap().into_inner();
      let map = if shifts.is_empty() { map } else { shift_columns(map, &shifts) };
      (ret_source, Some(map))
    } else {
      // Without a sourcemap there is no line offset to maintain. Avoid scanning
      // every source for newlines on this common path.
      for index in 0..sources_len {
        let source = if index < self.prepend_source.len() {
          &self.prepend_source[index]
        } else {
          &self.inner[index - self.prepend_source.len()]
        };
        if index > 0 && self.separator_before(index).needs_newline(&ret_source, source.content()) {
          ret_source.push('\n');
        }
        ret_source.push_str(source.content());
      }
      (ret_source, None)
    }
  }

  fn accumulate_sourcemap_data_size(&mut self, hint: &SourceMap) {
    self.enable_sourcemap = true;
    self.names_len += hint.get_names().count();
    self.sources_len += hint.get_sources().count();
    self.tokens_len += hint.get_tokens().count();
    self.token_chunks_len += 1;
  }
}

/// The UTF-16 column (the sourcemap column unit) after appending `text` at `column`.
fn advance_column(column: u32, text: &str) -> u32 {
  let (column, line) = match memchr::memrchr(b'\n', text.as_bytes()) {
    Some(pos) => (0, &text[pos + 1..]),
    None => (column, text),
  };
  #[expect(clippy::cast_possible_truncation)]
  let width = if line.is_ascii() { line.len() } else { line.encode_utf16().count() } as u32;
  column + width
}

/// A source that continues the line of the previous one: the tokens of its map (the `map`th
/// added to the concat builder) on its first generated line move right by `column`.
struct ColumnShift {
  map: usize,
  line: u32,
  column: u32,
  /// Tokens of the source's map; the builder drops the first when it repeats the previous one.
  tokens: usize,
}

/// Applies `shifts` in place to a map joined by `ConcatSourceMapBuilder`, whose token chunks
/// give the tokens of each added map, then recomputes the chunks' generated baselines.
fn shift_columns(map: SourceMap, shifts: &[ColumnShift]) -> SourceMap {
  let mut parts = map.into_parts();
  let mut chunks = parts.token_chunks.take().expect("concatenated maps have token chunks");
  // The builder drops a map's first token when it equals the previous token. Shifted, it no
  // longer does, so it is put back (rare: it needs an identical mapping at the same position).
  let restored = shifts
    .iter()
    .filter(|shift| {
      let chunk = &chunks[shift.map];
      ((chunk.end - chunk.start) as usize) < shift.tokens
    })
    .map(|shift| shift.map)
    .collect::<Vec<_>>();
  if !restored.is_empty() {
    let mut tokens = Vec::with_capacity(parts.tokens.len() + restored.len());
    let mut restored = restored.into_iter().peekable();
    let mut copied = 0;
    for (index, chunk) in chunks.iter_mut().enumerate() {
      let (start, end) = (chunk.start as usize, chunk.end as usize);
      tokens.extend_from_slice(&parts.tokens[copied..start]);
      let new_start = tokens.len();
      if restored.next_if_eq(&index).is_some() {
        tokens.push(parts.tokens[start - 1]);
      }
      tokens.extend_from_slice(&parts.tokens[start..end]);
      copied = end;
      #[expect(clippy::cast_possible_truncation)]
      {
        (chunk.start, chunk.end) = (new_start as u32, tokens.len() as u32);
      }
    }
    tokens.extend_from_slice(&parts.tokens[copied..]);
    parts.tokens = tokens.into_boxed_slice();
  }
  for shift in shifts {
    let chunk = &chunks[shift.map];
    let tokens = &mut parts.tokens[chunk.start as usize..chunk.end as usize];
    for token in tokens.iter_mut().take_while(|token| token.get_dst_line() == shift.line) {
      *token = Token::new(
        shift.line,
        token.get_dst_col() + shift.column,
        token.get_src_line(),
        token.get_src_col(),
        token.get_source_id(),
        token.get_name_id(),
      );
    }
  }
  for chunk in &mut chunks {
    if let Some(previous) = (chunk.start as usize).checked_sub(1).map(|index| parts.tokens[index]) {
      chunk.prev_dst_line = previous.get_dst_line();
      chunk.prev_dst_col = previous.get_dst_col();
    }
  }
  parts.token_chunks = Some(chunks);
  SourceMap::from_parts(parts)
}

#[test]
fn test_concat_sourcemaps() {
  use crate::{SourceJoiner, SourceMapSource};
  use oxc::{
    allocator::Allocator,
    codegen::{Codegen, CodegenOptions, CodegenReturn, CommentOptions},
    parser::Parser,
    span::SourceType,
  };
  use oxc_sourcemap::SourcemapVisualizer;

  let mut source_joiner = SourceJoiner::default();
  source_joiner.append_source("\nconsole.log()".to_string());
  source_joiner.prepend_source("// banner".to_string());

  let filename = "foo.js".to_string();
  let allocator = Allocator::default();
  let source_text = "const foo = 1; console.log(foo);\n".to_string();
  let source_type = SourceType::from_path(&filename).unwrap();
  let ret1 = Parser::new(&allocator, &source_text, source_type).parse();

  let CodegenReturn { map, code, .. } = Codegen::new()
    .with_options(CodegenOptions {
      comments: CommentOptions { normal: false, ..CommentOptions::default() },
      source_map_path: Some(filename.into()),
      ..CodegenOptions::default()
    })
    .build(&ret1.program);
  source_joiner.append_source(SourceMapSource::new(code, map.unwrap().into_owned()));

  let (content, map) = source_joiner.join();

  assert_eq!(
    &content,
    r"// banner

console.log()
const foo = 1;
console.log(foo);
"
  );
  assert_eq!(
    SourcemapVisualizer::new(&content, &map.unwrap()).get_text(),
    r#"- foo.js
(0:0) "const " --> (3:0) "const "
(0:6) "foo = " --> (3:6) "foo = "
(0:12) "1; " --> (3:12) "1;\n"
(0:15) "console." --> (4:0) "console."
(0:23) "log(" --> (4:8) "log("
(0:27) "foo" --> (4:12) "foo"
(0:30) ");\n" --> (4:15) ");\n"
"#
  );
}

#[test]
fn test_concat_serialization_after_unmapped_boundaries() {
  use oxc_sourcemap::{SourceMapParts, Token};

  use crate::SourceMapSource;

  for (end_unmapped, glue_count) in [(false, 0), (true, 0), (false, 2), (true, 2)] {
    let map = |tokens: Vec<Token>| {
      SourceMap::from(SourceMapParts {
        sources: vec![Some("shared.js".into())],
        source_contents: vec![Some("\n\n   first\n     second\n     third".into())],
        names: vec!["unused".into(), "first".into()],
        tokens: tokens.into_boxed_slice(),
        ..Default::default()
      })
    };
    let mut first =
      vec![Token::new(0, 0, 2, 3, Some(0), Some(1)), Token::new(0, 4, 3, 5, Some(0), None)];
    if end_unmapped {
      first.push(Token::new(0, 8, 0, 0, None, None));
    }
    let mut joiner = SourceJoiner::default();
    joiner.append_source(SourceMapSource::new("first();".to_string(), map(first)));
    // Consecutive entirely unmapped fragments must carry the last mapped coordinates and name.
    for _ in 0..glue_count {
      joiner.append_source(SourceMapSource::new(
        "glue();".to_string(),
        map(vec![Token::new(0, 0, 0, 0, None, None)]),
      ));
    }
    joiner.append_source(SourceMapSource::new(
      "last();".to_string(),
      map(vec![Token::new(0, 0, 2, 3, Some(0), Some(1)), Token::new(0, 4, 4, 5, Some(0), None)]),
    ));
    let (_, map) = joiner.join();
    let map = map.unwrap();
    let json = map.to_json_string();
    let decoded = oxc_sourcemap::SourceMap::from_json_string(&json).unwrap();
    let coordinates = |token: Token| {
      (
        token.get_dst_line(),
        token.get_dst_col(),
        token.get_source_id().map(|source| (source, token.get_src_line(), token.get_src_col())),
        token.get_name_id(),
      )
    };
    assert_eq!(
      decoded.get_tokens().map(coordinates).collect::<Vec<_>>(),
      map.get_tokens().map(coordinates).collect::<Vec<_>>(),
      "serialization must preserve mapped coordinates ({end_unmapped}, {glue_count})"
    );
    assert_eq!(decoded.get_sources().collect::<Vec<_>>(), map.get_sources().collect::<Vec<_>>());
    assert_eq!(decoded.get_names().collect::<Vec<_>>(), map.get_names().collect::<Vec<_>>());
  }
}

#[test]
fn test_concat_mixed_owned_and_borrowed_sourcemaps() {
  use std::borrow::Cow;

  use crate::{Source, SourceJoiner, SourceMap, SourceMapSource};
  use oxc_sourcemap::Token;

  fn map(filename: &str, source_content: &str) -> SourceMap {
    oxc_sourcemap::SourceMap::new(
      None,
      vec![],
      None,
      vec![Some(Cow::Owned(filename.to_string()))],
      vec![Some(Cow::Owned(source_content.to_string()))],
      vec![Token::new(0, 0, 0, 0, Some(0), None)].into_boxed_slice(),
      None,
    )
  }

  // Callers may still pass a shared source that cannot yield ownership of its map.
  let borrowed_source: Box<dyn Source + Send + Sync> = Box::new(SourceMapSource::new(
    "borrowed();".to_string(),
    map("borrowed.js", "borrowed source"),
  ));

  let mut joiner = SourceJoiner::default();
  joiner.append_source(&borrowed_source);
  joiner
    .append_source(SourceMapSource::new("owned();".to_string(), map("owned.js", "owned source")));

  let (content, map) = joiner.join();
  let map = map.expect("both input sourcemaps should be preserved");

  assert_eq!(content, "borrowed();\nowned();");
  assert_eq!(map.get_sources().collect::<Vec<_>>(), [Some("borrowed.js"), Some("owned.js")]);
  assert_eq!(map.get_source_content(0), Some("borrowed source"));
  assert_eq!(map.get_source_content(1), Some("owned source"));
  assert_eq!(map.get_token(0).and_then(|token| token.get_source_id()), Some(0));
  assert_eq!(map.get_token(1).map(|token| token.get_dst_line()), Some(1));
  assert_eq!(map.get_token(1).and_then(|token| token.get_source_id()), Some(1));
}

#[test]
fn test_separators() {
  use std::borrow::Cow;

  use oxc_sourcemap::Token;

  use crate::{Separator, Source, SourceMapSource};

  fn map_of(tokens: Vec<Token>) -> SourceMap {
    SourceMap::new(
      None,
      vec![],
      None,
      vec![Some(Cow::Owned("a.js".to_string()))],
      vec![Some(Cow::Owned("source".to_string()))],
      tokens.into_boxed_slice(),
      None,
    )
  }
  let positions = |map: &SourceMap| {
    map.get_tokens().map(|token| (token.get_dst_line(), token.get_dst_col())).collect::<Vec<_>>()
  };

  // Shared sources keep their own map; the joined map gets a shifted copy.
  let borrowed: Box<dyn Source + Send + Sync> = Box::new(SourceMapSource::new(
    "b();c()".to_string(),
    map_of(vec![Token::new(0, 0, 0, 0, Some(0), None), Token::new(0, 4, 0, 1, Some(0), None)]),
  ));
  let mut joiner = SourceJoiner::default();
  joiner.append_source("/* banner */".to_string());
  joiner.set_separator(Separator::None);
  // A non-ASCII string: sourcemap columns count UTF-16 code units, not bytes.
  joiner.append_source(SourceMapSource::new(
    "x=\"\u{e9}\u{1f600}\";".to_string(),
    map_of(vec![Token::new(0, 0, 0, 0, Some(0), None)]),
  ));
  joiner.append_source(&borrowed);
  joiner.append_source(SourceMapSource::new(
    "d()\n;e();".to_string(),
    map_of(vec![Token::new(0, 0, 0, 0, Some(0), None), Token::new(1, 1, 0, 1, Some(0), None)]),
  ));
  joiner.append_source(SourceMapSource::new(
    "f();".to_string(),
    map_of(vec![Token::new(0, 0, 0, 0, Some(0), None)]),
  ));
  joiner.set_separator(Separator::Newline);
  joiner.append_source("/* footer */".to_string());
  let (content, map) = joiner.join();
  assert_eq!(content, "/* banner */\nx=\"\u{e9}\u{1f600}\";b();c()d()\n;e();f();\n/* footer */");
  assert_eq!(positions(&map.unwrap()), [(1, 0), (1, 8), (1, 12), (1, 15), (2, 1), (2, 5)]);
  assert_eq!(positions(borrowed.sourcemap().unwrap()), [(0, 0), (0, 4)]);

  // Line-break separated code fragments start on a new line without a blank line.
  let mut joiner = SourceJoiner::default();
  joiner.set_separator(Separator::LineBreak);
  joiner.append_source("// a\n".to_string());
  joiner.append_source("// b".to_string());
  joiner.append_source(SourceMapSource::new(
    "c();\n".to_string(),
    map_of(vec![Token::new(0, 0, 0, 0, Some(0), None)]),
  ));
  joiner.append_source("d();\n".to_string());
  let (content, map) = joiner.join();
  assert_eq!(content, "// a\n// b\nc();\nd();\n");
  assert_eq!(positions(&map.unwrap()), [(2, 0)]);

  // Without sourcemaps the same separators apply.
  let mut joiner = SourceJoiner::default();
  joiner.append_source("#!/usr/bin/env node".to_string());
  joiner.set_separator(Separator::None);
  joiner.append_source("a();".to_string());
  joiner.append_source("b();".to_string());
  assert_eq!(joiner.join().0, "#!/usr/bin/env node\na();b();");

  // A fragment that starts with a comment other than an annotation starts a new line, as a
  // printer puts a leading comment there; an annotation continues the line.
  let mut joiner = SourceJoiner { enable_sourcemap: true, ..Default::default() };
  joiner.set_separator(Separator::None);
  joiner.append_source("a();".to_string());
  joiner.append_source(SourceMapSource::new(
    "/*! @license x */\nb();".to_string(),
    map_of(vec![Token::new(1, 0, 0, 0, Some(0), None)]),
  ));
  joiner.append_source("/* @__PURE__ */ c();".to_string());
  joiner.append_source("//! y\nd();".to_string());
  let (content, map) = joiner.join();
  assert_eq!(content, "a();\n/*! @license x */\nb();/* @__PURE__ */ c();\n//! y\nd();");
  assert_eq!(positions(&map.unwrap()), [(2, 0)]);
  let mut joiner = SourceJoiner::default();
  joiner.set_separator(Separator::None);
  joiner.append_source("a();".to_string());
  joiner.append_source("/*! @license x */\nb();".to_string());
  assert_eq!(joiner.join().0, "a();\n/*! @license x */\nb();");
}

#[test]
fn test_separator_none_keeps_a_repeated_boundary_token() {
  use std::borrow::Cow;

  use oxc_sourcemap::Token;

  use crate::{Separator, SourceMapSource};

  let map = |tokens: Vec<Token>| {
    SourceMap::new(
      None,
      vec![],
      None,
      vec![Some(Cow::Owned("a.js".to_string()))],
      vec![Some(Cow::Owned("source".to_string()))],
      tokens.into_boxed_slice(),
      None,
    )
  };
  let mut joiner = SourceJoiner::default();
  joiner.set_separator(Separator::None);
  // Unmapped segments at the start of both sources are equal before the shift.
  joiner.append_source(SourceMapSource::new("ab;".to_string(), map(vec![Token::unmapped(0, 0)])));
  joiner.append_source(SourceMapSource::new(
    "c;".to_string(),
    map(vec![Token::unmapped(0, 0), Token::new(0, 1, 0, 2, Some(0), None)]),
  ));
  joiner.append_source(SourceMapSource::new(
    "d;".to_string(),
    map(vec![Token::new(0, 0, 0, 4, Some(0), None)]),
  ));
  let (content, map) = joiner.join();
  assert_eq!(content, "ab;c;d;");
  let map = map.unwrap();
  assert_eq!(
    map.get_tokens().map(|token| (token.get_dst_col(), token.get_source_id())).collect::<Vec<_>>(),
    [(0, None), (3, None), (4, Some(1)), (5, Some(2))]
  );
  let json = map.to_json_string();
  let decoded = oxc_sourcemap::SourceMap::from_json_string(&json).unwrap();
  assert_eq!(
    decoded
      .get_tokens()
      .map(|token| (token.get_dst_col(), token.get_src_col()))
      .collect::<Vec<_>>(),
    map.get_tokens().map(|token| (token.get_dst_col(), token.get_src_col())).collect::<Vec<_>>()
  );
}
