use std::borrow::Cow;

use oxc_sourcemap::{ConcatSourceMapBuilder, Token};

use crate::{SourceMap, empty_sourcemap, owned, source::Source};

#[derive(Default)]
pub struct SourceJoiner<'source> {
  inner: Vec<Box<dyn Source + Send + 'source>>,
  prepend_source: Vec<Box<dyn Source + Send + 'source>>,
  pub enable_sourcemap: bool,
  content_len: usize,
  total_names_len: usize,
  sources_len: usize,
  tokens_len: usize,
  mapped_sources_len: usize,
}

impl<'source> SourceJoiner<'source> {
  pub fn with_capacity(capacity: usize) -> Self {
    Self { inner: Vec::with_capacity(capacity), ..Self::default() }
  }

  pub fn append_source<T: Source + Send + 'source>(&mut self, source: T) {
    self.accumulate_source_size(&source);
    self.inner.push(Box::new(source));
  }

  pub fn append_source_dyn(&mut self, source: Box<dyn Source + Send + 'source>) {
    self.accumulate_source_size(source.as_ref());
    self.inner.push(source);
  }

  pub fn prepend_source<T: Source + Send + 'source>(&mut self, source: T) {
    self.accumulate_source_size(&source);
    self.prepend_source.push(Box::new(source));
  }

  pub fn join(&mut self) -> (String, Option<SourceMap>) {
    let sources_len = self.prepend_source.len() + self.inner.len();
    // Content bytes plus one byte per source, covering every newline separator.
    let mut ret_source = String::with_capacity(self.content_len + sources_len);
    if !self.enable_sourcemap || self.mapped_sources_len == 0 {
      // Without any mapped sources there is no line offset to maintain. Avoid scanning
      // every source for newlines on this common path.
      for (index, source) in self.prepend_source.drain(..).chain(self.inner.drain(..)).enumerate() {
        ret_source.push_str(source.content());
        if index < sources_len - 1 {
          ret_source.push('\n');
        }
      }
      let out_map = self.enable_sourcemap.then(empty_sourcemap);
      // Reset every accumulated field, so a reused joiner behaves as a fresh one.
      *self = Self::default();
      return (ret_source, out_map);
    }

    let out_map = if self.mapped_sources_len == 1 {
      self.join_single_map(sources_len, &mut ret_source)
    } else if self.total_names_len == 0 {
      self.join_multiple_maps_nameless(sources_len, &mut ret_source)
    } else {
      self.join_multiple_maps_named(sources_len, &mut ret_source)
    };
    // Reset every accumulated field, so a reused joiner behaves as a fresh one.
    *self = Self::default();
    (ret_source, Some(out_map))
  }

  // Single-mapped-source zero-copy fast path (e.g. `post_banner_footer` and single-module
  // chunks): move the owned map directly, shift `dst_line` in place if needed, and skip
  // token reallocation.
  #[inline(never)]
  fn join_single_map(&mut self, sources_len: usize, ret_source: &mut String) -> SourceMap {
    let mut line_offset = 0u32;
    let mut out_map = None;
    for (index, source) in self.prepend_source.iter_mut().chain(self.inner.iter_mut()).enumerate() {
      ret_source.push_str(source.content());
      if out_map.is_none() {
        if let Some(map) = source.take_sourcemap() {
          out_map = Some(shift_single_owned_map(map, line_offset));
        } else if let Some(map) = source.sourcemap() {
          out_map = Some(shift_single_borrowed_map(map, line_offset));
        }
      }
      if index < sources_len - 1 {
        ret_source.push('\n');
        // Once the only mapped source has been consumed, later plain footers never advance
        // any mapped source's line offset.
        if out_map.is_none() {
          line_offset += source.lines_count() + 1; // +1 for the newline
        }
      }
    }
    out_map.unwrap_or_else(empty_sourcemap)
  }

  /// Single-pass fast path when none of the joined maps carry `names`: avoids allocating
  /// `ConcatSourceMapBuilder` token chunks or name buffers.
  #[inline(never)]
  fn join_multiple_maps_nameless(
    &mut self,
    sources_len: usize,
    ret_source: &mut String,
  ) -> SourceMap {
    let mut sources: Vec<Option<Cow<'static, str>>> = Vec::with_capacity(self.sources_len);
    let mut source_contents: Vec<Option<Cow<'static, str>>> = Vec::with_capacity(self.sources_len);
    let mut tokens: Vec<Token> = Vec::with_capacity(self.tokens_len);

    let mut line_offset = 0u32;
    for (index, source) in self.prepend_source.iter_mut().chain(self.inner.iter_mut()).enumerate() {
      ret_source.push_str(source.content());
      if let Some(map) = source.take_sourcemap() {
        #[expect(clippy::cast_possible_truncation)]
        let source_offset = sources.len() as u32;
        let parts = map.into_parts();
        sources.extend(parts.sources);
        source_contents.extend(parts.source_contents);
        source_contents.resize(sources.len(), None);
        append_nameless_tokens_slice(&mut tokens, &parts.tokens, line_offset, source_offset);
      } else if let Some(map) = source.sourcemap() {
        #[expect(clippy::cast_possible_truncation)]
        let source_offset = sources.len() as u32;
        sources.extend(map.get_sources().map(|s| s.map(owned)));
        source_contents.extend(map.get_source_contents().map(|c| c.map(owned)));
        source_contents.resize(sources.len(), None);
        append_nameless_tokens_iter(&mut tokens, map.get_tokens(), line_offset, source_offset);
      }
      // The line count only advances the offset for a *following* source, so
      // scan it inside this branch — never for the final source, which can be
      // a whole chunk appended without a pre-computed count.
      if index < sources_len - 1 {
        ret_source.push('\n');
        line_offset += source.lines_count() + 1; // +1 for the newline
      }
    }

    SourceMap::new(
      None,
      Vec::new(),
      None,
      sources,
      source_contents,
      tokens.into_boxed_slice(),
      None,
    )
  }

  #[inline(never)]
  fn join_multiple_maps_named(&mut self, sources_len: usize, ret_source: &mut String) -> SourceMap {
    let mut sourcemap_builder = ConcatSourceMapBuilder::with_capacity(
      self.total_names_len,
      self.sources_len,
      self.tokens_len,
      self.mapped_sources_len,
    );
    let mut line_offset = 0;
    // Move exclusively owned maps into the builder. A caller may still pass
    // a shared source by reference; keep borrowing that map so its mappings
    // are preserved, then copy only its borrowed strings when detaching.
    for (index, source) in self.prepend_source.iter_mut().chain(self.inner.iter_mut()).enumerate() {
      ret_source.push_str(source.content());
      if let Some(map) = source.take_sourcemap() {
        sourcemap_builder.add_sourcemap_owned(map, line_offset);
      } else if let Some(map) = source.sourcemap() {
        sourcemap_builder.add_sourcemap(map, line_offset);
      }
      // The line count only advances the offset for a *following* source, so
      // scan it inside this branch — never for the final source, which can be
      // a whole chunk appended without a pre-computed count.
      if index < sources_len - 1 {
        ret_source.push('\n');
        line_offset += source.lines_count() + 1; // +1 for the newline
      }
    }
    sourcemap_builder.into_owned_sourcemap().into_inner()
  }

  fn accumulate_source_size<T: Source + ?Sized>(&mut self, source: &T) {
    self.content_len += source.content().len();
    if let Some(sourcemap) = source.sourcemap() {
      self.accumulate_sourcemap_data_size(sourcemap);
    }
  }

  fn accumulate_sourcemap_data_size(&mut self, hint: &SourceMap) {
    self.enable_sourcemap = true;
    self.total_names_len += hint.get_names().len();
    self.sources_len += hint.get_sources().len();
    self.tokens_len += hint.get_tokens().len();
    self.mapped_sources_len += 1;
  }
}

#[inline]
fn shift_token_line(token: Token, line_offset: u32) -> Token {
  Token::new(
    token.get_dst_line() + line_offset,
    token.get_dst_col(),
    token.get_src_line(),
    token.get_src_col(),
    token.get_source_id(),
    token.get_name_id(),
  )
}

fn shift_single_owned_map(map: SourceMap, line_offset: u32) -> SourceMap {
  let mut parts = map.into_parts();
  parts.source_contents.resize(parts.sources.len(), None);
  if line_offset > 0 {
    for token in &mut parts.tokens {
      *token = shift_token_line(*token, line_offset);
    }
  }
  SourceMap::new(None, parts.names, None, parts.sources, parts.source_contents, parts.tokens, None)
}

fn shift_single_borrowed_map(map: &SourceMap, line_offset: u32) -> SourceMap {
  let sources: Vec<Option<Cow<'static, str>>> =
    map.get_sources().map(|source| source.map(owned)).collect();
  let mut source_contents: Vec<Option<Cow<'static, str>>> = Vec::with_capacity(sources.len());
  source_contents.extend(map.get_source_contents().map(|content| content.map(owned)));
  source_contents.resize(sources.len(), None);
  let names: Vec<Cow<'static, str>> = map.get_names().map(owned).collect();
  let tokens: Box<[Token]> = if line_offset == 0 {
    map.get_tokens().collect()
  } else {
    map.get_tokens().map(|token| shift_token_line(token, line_offset)).collect()
  };
  SourceMap::new(None, names, None, sources, source_contents, tokens, None)
}

fn append_nameless_tokens_slice(
  out: &mut Vec<Token>,
  input: &[Token],
  line_offset: u32,
  source_offset: u32,
) {
  if out.is_empty() && line_offset == 0 && source_offset == 0 {
    out.extend_from_slice(input);
    return;
  }
  append_nameless_tokens_iter(out, input.iter().copied(), line_offset, source_offset);
}

fn append_nameless_tokens_iter(
  out: &mut Vec<Token>,
  mut input: impl ExactSizeIterator<Item = Token>,
  line_offset: u32,
  source_offset: u32,
) {
  if out.is_empty() && line_offset == 0 && source_offset == 0 {
    out.extend(input);
    return;
  }
  out.reserve(input.len());
  if let Some(first) = input.next() {
    let first = translate_token_nameless(first, line_offset, source_offset);
    if out.last() != Some(&first) {
      out.push(first);
    }
  }
  out.extend(input.map(|token| translate_token_nameless(token, line_offset, source_offset)));
}

#[inline]
fn translate_token_nameless(token: Token, line_offset: u32, source_offset: u32) -> Token {
  Token::new(
    token.get_dst_line() + line_offset,
    token.get_dst_col(),
    token.get_src_line(),
    token.get_src_col(),
    token.get_source_id().map(|id| id + source_offset),
    None,
  )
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
fn test_concat_mixed_owned_and_borrowed_sourcemaps() {
  use std::borrow::Cow;

  use crate::{Source, SourceJoiner, SourceMap, SourceMapSource};
  use oxc_sourcemap::Token;

  fn map(filename: &str, source_content: &str) -> SourceMap {
    SourceMap::new(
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
fn test_join_empty_and_mixed_sources() {
  use std::borrow::Cow;

  use crate::{SourceJoiner, SourceMap, SourceMapSource};
  use oxc_sourcemap::Token;

  let mut empty = SourceJoiner::default();
  let (content, map) = empty.join();
  assert_eq!(content, "");
  assert!(map.is_none());

  let mut single = SourceJoiner::default();
  single.append_source("only();".to_string());
  let (content, map) = single.join();
  assert_eq!(content, "only();");
  assert!(map.is_none());

  let mut joiner = SourceJoiner::default();
  joiner.prepend_source("// banner".to_string());
  joiner.append_source("plain();".to_string());
  joiner.append_source_dyn(Box::new(SourceMapSource::new(
    "mapped();".to_string(),
    SourceMap::new(
      None,
      vec![],
      None,
      vec![Some(Cow::Owned("mapped.js".to_string()))],
      vec![Some(Cow::Owned("mapped source".to_string()))],
      vec![Token::new(0, 0, 0, 0, Some(0), None)].into_boxed_slice(),
      None,
    ),
  )));

  let (content, map) = joiner.join();
  assert_eq!(content, "// banner\nplain();\nmapped();");
  let map = map.expect("the mapped source should produce a sourcemap");
  assert_eq!(map.get_sources().collect::<Vec<_>>(), [Some("mapped.js")]);
  assert_eq!(map.get_token(0).map(|token| token.get_dst_line()), Some(2));
  assert_eq!(map.get_token(0).and_then(|token| token.get_source_id()), Some(0));
  // `join` drains its sources, so a reused joiner starts empty again.
  let (content, map) = joiner.join();
  assert_eq!(content, "");
  assert!(map.is_none());
}

#[test]
fn test_single_mapped_source_fast_path_with_line_offset_and_padding() {
  use std::borrow::Cow;

  use crate::{Source, SourceJoiner, SourceMap, SourceMapSource};
  use oxc_sourcemap::Token;

  let make_single = || {
    SourceMap::new(
      Some(Cow::Borrowed("orig.js")),
      vec![Cow::Borrowed("foo"), Cow::Borrowed("bar")],
      Some(Cow::Borrowed("src/")),
      vec![Some(Cow::Borrowed("a.js")), Some(Cow::Borrowed("b.js"))],
      vec![Some(Cow::Borrowed("content a"))],
      vec![Token::new(0, 0, 0, 0, Some(0), Some(0)), Token::new(1, 4, 2, 3, Some(1), Some(1))]
        .into_boxed_slice(),
      None,
    )
  };

  // Owned single mapped source with multi-line banner (`line_offset == 2`) and plain footer.
  let mut owned_joiner = SourceJoiner::default();
  owned_joiner.prepend_source("// line 0\n// line 1".to_string());
  owned_joiner.append_source(SourceMapSource::new("a();\nb();".to_string(), make_single()));
  owned_joiner.append_source("// footer".to_string());
  let (owned_code, owned_map) = owned_joiner.join();
  let owned_map = owned_map.unwrap();

  // Borrowed single mapped source must match the owned fast path identically.
  let borrowed: Box<dyn Source + Send + Sync> =
    Box::new(SourceMapSource::new("a();\nb();".to_string(), make_single()));
  let mut borrowed_joiner = SourceJoiner::default();
  borrowed_joiner.prepend_source("// line 0\n// line 1".to_string());
  borrowed_joiner.append_source(&borrowed);
  borrowed_joiner.append_source("// footer".to_string());
  let (borrowed_code, borrowed_map) = borrowed_joiner.join();
  let borrowed_map = borrowed_map.unwrap();

  assert_eq!(owned_code, "// line 0\n// line 1\na();\nb();\n// footer");
  assert_eq!(owned_code, borrowed_code);
  assert_eq!(owned_map.to_json_string(), borrowed_map.to_json_string());
  assert_eq!(owned_map.get_names().collect::<Vec<_>>(), ["foo", "bar"]);
  assert_eq!(owned_map.get_source_contents().collect::<Vec<_>>(), [Some("content a"), None]);
  assert_eq!(
    owned_map
      .get_tokens()
      .map(|t| (t.get_dst_line(), t.get_dst_col(), t.get_source_id(), t.get_name_id()))
      .collect::<Vec<_>>(),
    [(2, 0, Some(0), Some(0)), (3, 4, Some(1), Some(1))]
  );
}
