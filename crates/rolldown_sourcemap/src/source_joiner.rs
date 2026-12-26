use std::borrow::Cow;

use oxc_sourcemap::Token;

use crate::{
  SourceMap, empty_sourcemap,
  name_table::{MAX_U32_SLOT_NAMES, NameRemap, NameTable, SlotWord},
  owned,
  source::Source,
};

#[derive(Default)]
pub struct SourceJoiner<'source> {
  inner: Vec<Box<dyn Source + Send + 'source>>,
  prepend_source: Vec<Box<dyn Source + Send + 'source>>,
  pub enable_sourcemap: bool,
  content_len: usize,
  max_names_len: usize,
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
    } else if self.total_names_len <= MAX_U32_SLOT_NAMES {
      self.join_multiple_maps_named::<u32>(sources_len, &mut ret_source)
    } else {
      self.join_multiple_maps_named::<u64>(sources_len, &mut ret_source)
    };
    // Reset every accumulated field, so a reused joiner behaves as a fresh one.
    *self = Self::default();
    (ret_source, Some(out_map))
  }

  // Single-mapped-source zero-copy fast path (e.g. `post_banner_footer` and single-module
  // chunks): move the owned map directly, shift `dst_line` in place if needed, and skip
  // token reallocation and name hashing (single-source maps from oxc codegen or
  // `collapse_sourcemaps_traced` are already deduplicated).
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

  /// Single-pass fast path when none of the joined maps carry `names`: avoids allocating any
  /// staging or deduplication structures.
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
        append_tokens_slice(
          &mut tokens,
          &parts.tokens,
          line_offset,
          source_offset,
          NameRemap::Empty,
          &[],
        );
      } else if let Some(map) = source.sourcemap() {
        #[expect(clippy::cast_possible_truncation)]
        let source_offset = sources.len() as u32;
        sources.extend(map.get_sources().map(|s| s.map(owned)));
        source_contents.extend(map.get_source_contents().map(|c| c.map(owned)));
        source_contents.resize(sources.len(), None);
        append_tokens_iter(
          &mut tokens,
          map.get_tokens(),
          line_offset,
          source_offset,
          NameRemap::Empty,
          &[],
        );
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

  /// Single-pass named join using `NameTable<S>` (compact `u32` slots up to 16.7M names, `u64`
  /// fallback above), bulk-moving disjoint name vectors without map staging or per-map remap
  /// allocations when ids remain contiguous.
  #[inline(never)]
  fn join_multiple_maps_named<S: SlotWord>(
    &mut self,
    sources_len: usize,
    ret_source: &mut String,
  ) -> SourceMap {
    let mut sources: Vec<Option<Cow<'static, str>>> = Vec::with_capacity(self.sources_len);
    let mut source_contents: Vec<Option<Cow<'static, str>>> = Vec::with_capacity(self.sources_len);
    let mut tokens: Vec<Token> = Vec::with_capacity(self.tokens_len);
    // Start compact (at most the largest single map or 64 names) so heavily duplicated chunks
    // stay in a tiny slot table, then adaptively reserve from the observed uniqueness ratio once
    // at least 2 named maps and 64 input names have been seen so disjoint chunks grow once.
    let initial_names_cap = self.max_names_len.max(self.total_names_len.min(64));
    let mut name_table = NameTable::<S>::with_capacity(initial_names_cap);
    let mut name_remap: Vec<u32> = Vec::new();
    let mut seen_named_maps = 0usize;
    let mut seen_input_names = 0usize;
    let mut remaining_input_names = self.total_names_len;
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

        let map_names_len = parts.names.len();
        if map_names_len > 0 {
          name_table.reserve_for_map(
            map_names_len,
            seen_named_maps,
            seen_input_names,
            remaining_input_names,
          );
          seen_named_maps += 1;
          seen_input_names += map_names_len;
          remaining_input_names = remaining_input_names.saturating_sub(map_names_len);
        }
        let remap = name_table.intern_owned_names(parts.names, &mut name_remap);
        append_tokens_slice(
          &mut tokens,
          &parts.tokens,
          line_offset,
          source_offset,
          remap,
          &name_remap,
        );
      } else if let Some(map) = source.sourcemap() {
        #[expect(clippy::cast_possible_truncation)]
        let source_offset = sources.len() as u32;
        sources.extend(map.get_sources().map(|s| s.map(owned)));
        source_contents.extend(map.get_source_contents().map(|c| c.map(owned)));
        source_contents.resize(sources.len(), None);

        let map_names_len = map.get_names().len();
        if map_names_len > 0 {
          name_table.reserve_for_map(
            map_names_len,
            seen_named_maps,
            seen_input_names,
            remaining_input_names,
          );
          seen_named_maps += 1;
          seen_input_names += map_names_len;
          remaining_input_names = remaining_input_names.saturating_sub(map_names_len);
        }
        let remap = name_table.intern_borrowed_names(map.get_names(), &mut name_remap);
        append_tokens_iter(
          &mut tokens,
          map.get_tokens(),
          line_offset,
          source_offset,
          remap,
          &name_remap,
        );
      }
      // The line count only advances the offset for a *following* source, so
      // scan it inside this branch — never for the final source, which can be
      // a whole chunk appended without a pre-computed count.
      if index < sources_len - 1 {
        ret_source.push('\n');
        line_offset += source.lines_count() + 1; // +1 for the newline
      }
    }

    let names = name_table.into_names();
    SourceMap::new(None, names, None, sources, source_contents, tokens.into_boxed_slice(), None)
  }

  fn accumulate_source_size<T: Source + ?Sized>(&mut self, source: &T) {
    self.content_len += source.content().len();
    if let Some(sourcemap) = source.sourcemap() {
      self.accumulate_sourcemap_data_size(sourcemap);
    }
  }

  fn accumulate_sourcemap_data_size(&mut self, hint: &SourceMap) {
    self.enable_sourcemap = true;
    let names_len = hint.get_names().len();
    self.max_names_len = self.max_names_len.max(names_len);
    self.total_names_len += names_len;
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

fn append_tokens_slice(
  out: &mut Vec<Token>,
  input: &[Token],
  line_offset: u32,
  source_offset: u32,
  remap: NameRemap,
  name_remap_storage: &[u32],
) {
  if out.is_empty()
    && line_offset == 0
    && source_offset == 0
    && matches!(remap, NameRemap::Empty | NameRemap::Offset { offset: 0, .. })
  {
    out.extend_from_slice(input);
    return;
  }
  append_tokens_translated(
    out,
    input.iter().copied(),
    line_offset,
    source_offset,
    remap,
    name_remap_storage,
  );
}

fn append_tokens_iter(
  out: &mut Vec<Token>,
  input: impl ExactSizeIterator<Item = Token>,
  line_offset: u32,
  source_offset: u32,
  remap: NameRemap,
  name_remap_storage: &[u32],
) {
  if out.is_empty()
    && line_offset == 0
    && source_offset == 0
    && matches!(remap, NameRemap::Empty | NameRemap::Offset { offset: 0, .. })
  {
    out.extend(input);
    return;
  }
  append_tokens_translated(out, input, line_offset, source_offset, remap, name_remap_storage);
}

fn append_tokens_translated(
  out: &mut Vec<Token>,
  mut input: impl ExactSizeIterator<Item = Token>,
  line_offset: u32,
  source_offset: u32,
  remap: NameRemap,
  name_remap_storage: &[u32],
) {
  out.reserve(input.len());
  match remap {
    NameRemap::Empty => {
      if let Some(first) = input.next() {
        let first = translate_token_nameless(first, line_offset, source_offset);
        if out.last() != Some(&first) {
          out.push(first);
        }
      }
      out.extend(input.map(|token| translate_token_nameless(token, line_offset, source_offset)));
    }
    NameRemap::Offset { offset, count } => {
      if let Some(first) = input.next() {
        let first = translate_token_offset(first, line_offset, source_offset, offset, count);
        if out.last() != Some(&first) {
          out.push(first);
        }
      }
      out.extend(
        input.map(|token| translate_token_offset(token, line_offset, source_offset, offset, count)),
      );
    }
    NameRemap::Table => {
      if let Some(first) = input.next() {
        let first = translate_token_named(first, line_offset, source_offset, name_remap_storage);
        if out.last() != Some(&first) {
          out.push(first);
        }
      }
      out.extend(
        input.map(|token| {
          translate_token_named(token, line_offset, source_offset, name_remap_storage)
        }),
      );
    }
  }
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

#[inline]
fn translate_token_offset(
  token: Token,
  line_offset: u32,
  source_offset: u32,
  name_offset: u32,
  name_count: u32,
) -> Token {
  Token::new(
    token.get_dst_line() + line_offset,
    token.get_dst_col(),
    token.get_src_line(),
    token.get_src_col(),
    token.get_source_id().map(|id| id + source_offset),
    token.get_name_id().filter(|&id| id < name_count).map(|id| id + name_offset),
  )
}

#[inline]
fn translate_token_named(
  token: Token,
  line_offset: u32,
  source_offset: u32,
  name_remap: &[u32],
) -> Token {
  Token::new(
    token.get_dst_line() + line_offset,
    token.get_dst_col(),
    token.get_src_line(),
    token.get_src_col(),
    token.get_source_id().map(|id| id + source_offset),
    token.get_name_id().and_then(|id| name_remap.get(id as usize).copied()),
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
fn test_concat_deduplicates_names_across_owned_borrowed_and_nameless_maps() {
  use std::borrow::Cow;

  use crate::{Source, SourceJoiner, SourceMap, SourceMapSource};
  use oxc_sourcemap::Token;

  fn build_join() -> (String, SourceMap) {
    // Map 0 (owned): two sources, shorter `sourcesContent` (needs padding), names ["a", "b", "a"].
    let map0 = SourceMap::new(
      None,
      vec![Cow::Borrowed("a"), Cow::Borrowed("b"), Cow::Borrowed("a")],
      None,
      vec![Some(Cow::Borrowed("m0.js")), Some(Cow::Borrowed("m0_extra.js"))],
      vec![Some(Cow::Borrowed("m0 content"))],
      vec![
        Token::new(0, 0, 0, 0, Some(0), Some(0)),
        Token::new(0, 2, 0, 2, Some(0), Some(1)),
        Token::new(0, 4, 0, 4, Some(1), Some(2)),
      ]
      .into_boxed_slice(),
      None,
    );

    // Map 1 (borrowed): overlaps "b" and "a", introduces "c".
    let borrowed: Box<dyn Source + Send + Sync> = Box::new(SourceMapSource::new(
      "m1();".to_string(),
      SourceMap::new(
        None,
        vec![Cow::Borrowed("b"), Cow::Borrowed("c"), Cow::Borrowed("a")],
        None,
        vec![Some(Cow::Borrowed("m1.js"))],
        vec![Some(Cow::Borrowed("m1 content"))],
        vec![
          Token::new(0, 0, 0, 0, Some(0), Some(0)),
          Token::new(0, 2, 0, 2, Some(0), Some(1)),
          Token::new(0, 4, 0, 4, Some(0), Some(2)),
        ]
        .into_boxed_slice(),
        None,
      ),
    ));

    // Map 2 (owned, nameless): empty `names`, plus a malformed out-of-range name id that must drop.
    let map2 = SourceMap::new(
      None,
      vec![],
      None,
      vec![Some(Cow::Borrowed("m2.js"))],
      vec![Some(Cow::Borrowed("m2 content"))],
      vec![Token::new(0, 0, 0, 0, Some(0), Some(0))].into_boxed_slice(),
      None,
    );

    // Map 3 (owned): overlaps "c", introduces "d", has an out-of-range name id.
    let map3 = SourceMap::new(
      None,
      vec![Cow::Borrowed("c"), Cow::Borrowed("d")],
      None,
      vec![Some(Cow::Borrowed("m3.js"))],
      vec![Some(Cow::Borrowed("m3 content"))],
      vec![
        Token::new(0, 0, 0, 0, Some(0), Some(0)),
        Token::new(0, 2, 0, 2, Some(0), Some(1)),
        Token::new(0, 4, 0, 4, Some(0), Some(9)),
      ]
      .into_boxed_slice(),
      None,
    );

    let mut joiner = SourceJoiner::default();
    joiner.append_source(SourceMapSource::new("m0();".to_string(), map0));
    joiner.append_source(&borrowed);
    joiner.append_source(SourceMapSource::new("m2();".to_string(), map2));
    joiner.append_source(SourceMapSource::new("m3();".to_string(), map3));
    let (content, map) = joiner.join();
    (content, map.unwrap())
  }

  let (content1, map1) = build_join();
  let (content2, map2) = build_join();
  assert_eq!(content1, "m0();\nm1();\nm2();\nm3();");
  assert_eq!(content1, content2);
  // Deterministic encounter-order output.
  assert_eq!(map1.to_json_string(), map2.to_json_string());
  assert_eq!(map1.get_names().collect::<Vec<_>>(), ["a", "b", "c", "d"]);
  assert_eq!(
    map1.get_sources().collect::<Vec<_>>(),
    [Some("m0.js"), Some("m0_extra.js"), Some("m1.js"), Some("m2.js"), Some("m3.js")]
  );
  // `m0_extra.js` must be padded with `None` so later maps' contents stay aligned.
  assert_eq!(
    map1.get_source_contents().collect::<Vec<_>>(),
    [Some("m0 content"), None, Some("m1 content"), Some("m2 content"), Some("m3 content"),]
  );

  let resolved: Vec<_> = map1
    .get_source_view_tokens()
    .map(|t| (t.get_dst_line(), t.get_dst_col(), t.get_source(), t.get_name()))
    .collect();
  assert_eq!(
    resolved,
    [
      (0, 0, Some("m0.js"), Some("a")),
      (0, 2, Some("m0.js"), Some("b")),
      (0, 4, Some("m0_extra.js"), Some("a")),
      (1, 0, Some("m1.js"), Some("b")),
      (1, 2, Some("m1.js"), Some("c")),
      (1, 4, Some("m1.js"), Some("a")),
      (2, 0, Some("m2.js"), None),
      (3, 0, Some("m3.js"), Some("c")),
      (3, 2, Some("m3.js"), Some("d")),
      (3, 4, Some("m3.js"), None),
    ]
  );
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

#[test]
fn test_concat_boundary_dedup_and_identity_fast_path() {
  use std::borrow::Cow;

  use crate::{SourceJoiner, SourceMap, SourceMapSource};
  use oxc_sourcemap::Token;

  // Map 0 starts at line 0, source 0, identity names ["x"] -> exercises single-memcpy fast path.
  let map0 = SourceMap::new(
    None,
    vec![Cow::Borrowed("x")],
    None,
    vec![Some(Cow::Borrowed("a.js"))],
    vec![Some(Cow::Borrowed("a"))],
    vec![Token::new(0, 0, 0, 0, Some(0), Some(0))].into_boxed_slice(),
    None,
  );
  // Map 1 starts at line 1 with distinct source id (1) -> no dedup; verify token preserved.
  let map1 = SourceMap::new(
    None,
    vec![Cow::Borrowed("x")],
    None,
    vec![Some(Cow::Borrowed("b.js"))],
    vec![Some(Cow::Borrowed("b"))],
    vec![Token::new(0, 0, 0, 0, Some(0), Some(0))].into_boxed_slice(),
    None,
  );
  let mut joiner = SourceJoiner::default();
  joiner.append_source(SourceMapSource::new("a();".to_string(), map0));
  joiner.append_source(SourceMapSource::new("b();".to_string(), map1));
  let (_code, map) = joiner.join();
  let map = map.unwrap();
  assert_eq!(map.get_names().collect::<Vec<_>>(), ["x"]);
  assert_eq!(
    map
      .get_tokens()
      .map(|t| (t.get_dst_line(), t.get_dst_col(), t.get_source_id(), t.get_name_id()))
      .collect::<Vec<_>>(),
    [(0, 0, Some(0), Some(0)), (1, 0, Some(1), Some(0))]
  );

  // Boundary dedup: two identical unmapped tokens at the same generated line/col across maps.
  let unmapped_a = SourceMap::new(
    None,
    vec![],
    None,
    vec![],
    vec![],
    vec![Token::new(1, 0, 0, 0, None, None)].into_boxed_slice(),
    None,
  );
  let unmapped_b = SourceMap::new(
    None,
    vec![],
    None,
    vec![],
    vec![],
    vec![Token::new(0, 0, 0, 0, None, None)].into_boxed_slice(),
    None,
  );
  let mut dedup_joiner = SourceJoiner::default();
  dedup_joiner.append_source(SourceMapSource::new("a".to_string(), unmapped_a));
  dedup_joiner.append_source(SourceMapSource::new("b".to_string(), unmapped_b));
  let (_code, dedup_map) = dedup_joiner.join();
  assert_eq!(dedup_map.unwrap().get_tokens().count(), 1);
}

#[test]
fn test_concat_disjoint_names_offset_fast_path_and_growth() {
  use std::borrow::Cow;

  use crate::{Source, SourceJoiner, SourceMap, SourceMapSource};
  use oxc_sourcemap::Token;

  // 12 maps x 32 disjoint names = 384 names, crossing the adaptive reserve threshold (128) and
  // exercising the contiguous `NameRemap::Offset` translation path + out-of-range guard.
  let mut joiner = SourceJoiner::default();
  for module in 0..12u32 {
    let names: Vec<Cow<'static, str>> =
      (0..32u32).map(|i| Cow::Owned(format!("m{module}_n{i}"))).collect();
    let mut tokens: Vec<Token> =
      (0..32u32).map(|i| Token::new(0, i * 2, 0, i * 2, Some(0), Some(i))).collect();
    // Out-of-range name id on the offset fast path must drop to `None` instead of aliasing.
    tokens.push(Token::new(0, 100, 0, 100, Some(0), Some(32)));
    let map = SourceMap::new(
      None,
      names,
      None,
      vec![Some(Cow::Owned(format!("m{module}.js")))],
      vec![Some(Cow::Owned(format!("code {module}")))],
      tokens.into_boxed_slice(),
      None,
    );
    joiner.append_source(SourceMapSource::new(format!("m{module}();"), map));
  }
  let (_code, map) = joiner.join();
  let map = map.unwrap();
  assert_eq!(map.get_names().len(), 12 * 32);
  for module in 0..12u32 {
    for i in 0..32u32 {
      let token = map.get_source_view_token(module * 33 + i).unwrap();
      assert_eq!(token.get_name(), Some(format!("m{module}_n{i}").as_str()));
    }
    let oor = map.get_source_view_token(module * 33 + 32).unwrap();
    if module == 0 {
      // Module 0 starts at line 0 / source 0 / offset 0 (memcpy fast path).
      assert_eq!(oor.get_name_id(), Some(32));
    } else {
      assert_eq!(oor.get_name_id(), None);
    }
  }

  // Contiguous shared names (second map matches existing `0..3` -> `NameRemap::Offset { offset: 0 }`)
  // followed by a borrowed map that matches index 0 then diverges (`NameRemap::Table` fallback).
  let make_map = |src: &'static str, names: Vec<&'static str>| {
    let tokens: Vec<Token> = names
      .iter()
      .enumerate()
      .map(|(i, _)| {
        #[expect(clippy::cast_possible_truncation)]
        let id = i as u32;
        Token::new(0, id * 2, 0, id * 2, Some(0), Some(id))
      })
      .collect();
    SourceMap::new(
      None,
      names.into_iter().map(Cow::Borrowed).collect(),
      None,
      vec![Some(Cow::Borrowed(src))],
      vec![None],
      tokens.into_boxed_slice(),
      None,
    )
  };
  let m0 = make_map("a.js", vec!["x", "y", "z"]);
  let m1 = make_map("b.js", vec!["x", "y", "z"]);
  let m2_borrowed: Box<dyn Source + Send + Sync> =
    Box::new(SourceMapSource::new("c();".to_string(), make_map("c.js", vec!["x", "w", "y"])));
  let mut shared_joiner = SourceJoiner::default();
  shared_joiner.append_source(SourceMapSource::new("a();".to_string(), m0));
  shared_joiner.append_source(SourceMapSource::new("b();".to_string(), m1));
  shared_joiner.append_source(&m2_borrowed);
  let (_code, shared_map) = shared_joiner.join();
  let shared_map = shared_map.unwrap();
  assert_eq!(shared_map.get_names().collect::<Vec<_>>(), ["x", "y", "z", "w"]);
  assert_eq!(
    shared_map.get_tokens().map(|t| t.get_name_id()).collect::<Vec<_>>(),
    [Some(0), Some(1), Some(2), Some(0), Some(1), Some(2), Some(0), Some(3), Some(1)]
  );

  // Named path with intra-map duplicates (`hit_k > 0`, `hit_id >= base`), interleaved plain
  // sources (`prepend_source`, plain separator, footer), and mixed owned/borrowed maps.
  let dup0 = make_map("d0.js", vec!["x", "x"]);
  let dup1 = make_map("d1.js", vec!["a", "b", "a", "c"]);
  let dup2_borrowed: Box<dyn Source + Send + Sync> =
    Box::new(SourceMapSource::new("d2();".to_string(), make_map("d2.js", vec!["b", "c", "x"])));
  let mut mixed_joiner = SourceJoiner::default();
  mixed_joiner.prepend_source("// banner".to_string());
  mixed_joiner.append_source(SourceMapSource::new("d0();".to_string(), dup0));
  mixed_joiner.append_source("// middle".to_string());
  mixed_joiner.append_source(SourceMapSource::new("d1();".to_string(), dup1));
  mixed_joiner.append_source(&dup2_borrowed);
  mixed_joiner.append_source("// footer".to_string());
  let (mixed_code, mixed_map) = mixed_joiner.join();
  let mixed_map = mixed_map.unwrap();
  assert_eq!(mixed_code, "// banner\nd0();\n// middle\nd1();\nd2();\n// footer");
  assert_eq!(mixed_map.get_names().collect::<Vec<_>>(), ["x", "a", "b", "c"]);
  assert_eq!(
    mixed_map
      .get_tokens()
      .map(|t| (t.get_dst_line(), t.get_source_id(), t.get_name_id()))
      .collect::<Vec<_>>(),
    [
      (1, Some(0), Some(0)),
      (1, Some(0), Some(0)),
      (3, Some(1), Some(1)),
      (3, Some(1), Some(2)),
      (3, Some(1), Some(1)),
      (3, Some(1), Some(3)),
      (4, Some(2), Some(2)),
      (4, Some(2), Some(3)),
      (4, Some(2), Some(0)),
    ]
  );

  // Exercise the `u64` fallback `NameTable<u64>` and `hash_name` across short and long lengths.
  let lengths = [0usize, 1, 2, 3, 4, 7, 8, 15, 16, 17, 32, 48];
  let sample_names: Vec<Cow<'static, str>> =
    lengths.iter().map(|&len| Cow::Owned("a".repeat(len))).collect();
  let mut table_u64 = NameTable::<u64>::with_capacity(4);
  let mut remaps = Vec::new();
  table_u64.reserve_for_map(sample_names.len(), 0, 0, sample_names.len() * 2);
  let first = table_u64.intern_owned_names(sample_names.clone(), &mut remaps);
  assert!(matches!(first, NameRemap::Offset { offset: 0, count: 12 }));
  table_u64.reserve_for_map(sample_names.len(), 1, sample_names.len(), sample_names.len());
  let second = table_u64.intern_owned_names(sample_names.clone(), &mut remaps);
  assert!(matches!(second, NameRemap::Offset { offset: 0, count: 12 }));
  assert_eq!(remaps, [] as [u32; 0]);
  assert_eq!(table_u64.into_names(), sample_names);
}
