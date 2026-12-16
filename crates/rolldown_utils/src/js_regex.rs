use std::{borrow::Cow, fmt, ops::Range, sync::OnceLock};

use crate::concat_string;

/// Uses `regex` for common JavaScript patterns and falls back to `regress` for
/// features such as backreferences and lookaround assertions.
#[derive(Clone)]
pub struct HybridRegex(HybridRegexInner);

struct LazyEcma {
  source: Box<str>,
  flags: Box<str>,
  regex: OnceLock<Option<regress::Regex>>,
}

impl Clone for LazyEcma {
  fn clone(&self) -> Self {
    let regex = OnceLock::new();
    if let Some(compiled) = self.regex.get() {
      let _ = regex.set(compiled.clone());
    }
    Self { source: self.source.clone(), flags: self.flags.clone(), regex }
  }
}

impl LazyEcma {
  #[cold]
  #[inline(never)]
  fn get(&self) -> Option<&regress::Regex> {
    self.regex.get_or_init(|| regress::Regex::with_flags(&self.source, &*self.flags).ok()).as_ref()
  }
}

#[derive(Clone)]
enum IuBoundary {
  /// Not an `iu` `\b`/`\B` pattern.
  None,
  /// Pure `iu` `\b`/`\B` pattern. Runs on `regex` directly when the input has
  /// no `ſ`/`K`, and normalizes `ſ`/`K` to `s`/`k` with offset mapping
  /// otherwise.
  Normalize,
  /// Mixed-scope `iu` `\b`/`\B` pattern that also has a case-sensitive atom
  /// sensitive to `s`/`ſ` or `k`/`K` (e.g. `/(?-i:s)\b/iu`). Runs on `regex`
  /// when the input has no `ſ`/`K` and falls back lazily to `regress` only when
  /// `ſ` or `K` is present.
  EcmaOnNonAscii(Box<LazyEcma>),
}

#[derive(Clone)]
enum HybridRegexInner {
  Optimized {
    regex: regex::Regex,
    /// Tracks `\b`/`\B` under `iu` (rewritten to `(?-u:\b)`/`(?-u:\B)`). On
    /// inputs containing `ſ` (`U+017F`) or `K` (`U+212A`), matching normalizes
    /// `ſ`/`K` to `s`/`k` and maps byte offsets back so execution stays
    /// linear-time on `regex`.
    iu_boundary: IuBoundary,
  },
  /// `sticky` holds the `y` flag, which `regress` ignores. Honored by `matches`,
  /// `try_replace`, and `replace`.
  /// `regress::Regex` cannot give back its pattern, so `source` and `flags` keep it.
  Ecma { regex: regress::Regex, sticky: bool, source: Box<str>, flags: Box<str> },
}

enum TextEngine<'a> {
  Optimized(&'a regex::Regex),
  Mapped(&'a regex::Regex),
  Ecma { regex: &'a regress::Regex, sticky: bool },
}

impl fmt::Debug for HybridRegex {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match &self.0 {
      HybridRegexInner::Optimized { regex, .. } => {
        f.debug_tuple("Optimized").field(&regex.as_str()).finish()
      }
      // `regress::Regex`'s derived formatter walks its compiled instruction program. Apart from
      // producing noisy output, calling it retains every instruction's formatter in release builds.
      HybridRegexInner::Ecma { .. } => f.write_str("Ecma(..)"),
    }
  }
}

/// An iterator over matches returned by [`HybridRegex::find_from`].
#[derive(Debug)]
pub struct HybridMatches<'regex, 'text>(HybridMatchesInner<'regex, 'text>);

#[derive(Debug)]
enum HybridMatchesInner<'regex, 'text> {
  Ecma(regress::Matches<'regex, 'text>),
  Mapped {
    regex: &'regex regex::Regex,
    mapped: String,
    offsets: Vec<(usize, usize)>,
    locs: regex::CaptureLocations,
    pos: usize,
    last_match_end: Option<usize>,
  },
}

/// A match returned by [`HybridMatches`].
#[derive(Debug, Clone)]
pub struct HybridMatch(HybridMatchInner);

#[derive(Debug, Clone)]
enum HybridMatchInner {
  Ecma(regress::Match),
  Mapped { range: Range<usize>, captures: Vec<Option<Range<usize>>> },
}

impl Iterator for HybridMatches<'_, '_> {
  type Item = HybridMatch;

  #[inline(never)]
  fn next(&mut self) -> Option<Self::Item> {
    match &mut self.0 {
      HybridMatchesInner::Ecma(matches) => {
        matches.next().map(|m| HybridMatch(HybridMatchInner::Ecma(m)))
      }
      HybridMatchesInner::Mapped { regex, mapped, offsets, locs, pos, last_match_end } => loop {
        if *pos > mapped.len() {
          return None;
        }
        let m = regex.captures_read_at(locs, mapped, *pos)?;
        let (m_start, m_end) = (m.start(), m.end());
        if m_start == m_end && *last_match_end == Some(m_end) {
          *pos =
            if m_end >= mapped.len() { mapped.len() + 1 } else { next_char_end(mapped, m_end) };
          continue;
        }
        *last_match_end = Some(m_end);
        *pos = m_end;
        let range = map_offset(m_start, offsets)..map_offset(m_end, offsets);
        let captures = (1..locs.len())
          .map(|i| locs.get(i).map(|(s, e)| map_offset(s, offsets)..map_offset(e, offsets)))
          .collect();
        return Some(HybridMatch(HybridMatchInner::Mapped { range, captures }));
      },
    }
  }
}

impl HybridMatch {
  pub fn range(&self) -> &Range<usize> {
    match &self.0 {
      HybridMatchInner::Ecma(m) => &m.range,
      HybridMatchInner::Mapped { range, .. } => range,
    }
  }

  pub fn group_count(&self) -> usize {
    match &self.0 {
      HybridMatchInner::Ecma(m) => 1 + m.captures.len(),
      HybridMatchInner::Mapped { captures, .. } => 1 + captures.len(),
    }
  }

  pub fn group(&self, index: usize) -> Option<Range<usize>> {
    match &self.0 {
      HybridMatchInner::Ecma(m) => m.group(index),
      HybridMatchInner::Mapped { range, captures } => {
        if index == 0 {
          Some(range.clone())
        } else {
          captures.get(index - 1).cloned().flatten()
        }
      }
    }
  }
}

// Convenience conversion for tests.
impl From<&str> for HybridRegex {
  fn from(pattern: &str) -> Self {
    HybridRegex::new(pattern).unwrap_or_else(|err| {
      panic!("failed to create HybridRegex from {pattern}, error details: {err}")
    })
  }
}
impl HybridRegex {
  /// Compiles a raw pattern string using the `regex` crate first and falling back
  /// to `regress` on error (preserving Rust `regex` syntax such as `(?i)` for
  /// string-valued options like `codeSplitting.groups[].test`).
  ///
  /// For JavaScript `RegExp` inputs, use [`Self::with_flags`].
  #[inline(never)]
  pub fn new(pattern: &str) -> anyhow::Result<Self> {
    let regex_pattern = concat_string!("(?R)", pattern);
    match regex::Regex::new(&regex_pattern).map(Self::from_optimized) {
      Ok(reg) => Ok(reg),
      Err(_) => Self::new_ecma(pattern),
    }
  }

  pub fn from_optimized(regex: regex::Regex) -> Self {
    Self(HybridRegexInner::Optimized { regex, iu_boundary: IuBoundary::None })
  }

  #[inline(never)]
  pub fn new_ecma(pattern: &str) -> anyhow::Result<Self> {
    let regex = regress::Regex::new(pattern)?;
    Ok(Self(HybridRegexInner::Ecma {
      regex,
      sticky: false,
      source: pattern.into(),
      flags: "".into(),
    }))
  }

  #[inline(never)]
  pub fn with_flags(pattern: &str, flags: &str) -> anyhow::Result<Self> {
    // `g` and `d` do not change what `matches` / `replace` / `replace_all` return
    // (`regress` ignores them too), but they make `regex::Regex::new` fail. Drop
    // them so that patterns such as Vite's `/…/dg` code filters use the `regex`
    // crate. `y`, `v` and unknown flags stay on `regress`.
    if let Some(engine_flags) = flags_for_regex_crate(flags)
      && let Some((regex_pattern, iu_boundary)) = build_regex_crate_pattern(pattern, &engine_flags)
      && let Ok(regex) = regex::Regex::new(&regex_pattern)
    {
      return Ok(Self(HybridRegexInner::Optimized { regex, iu_boundary }));
    }
    let regex = regress::Regex::with_flags(pattern, flags)?;
    Ok(Self(HybridRegexInner::Ecma {
      regex,
      sticky: flags.contains('y'),
      source: pattern.into(),
      flags: flags.into(),
    }))
  }

  /// Returns the first non-sticky match starting at byte `0`.
  pub fn find_first(&self, text: &str) -> Option<HybridMatch> {
    match self.engine_for(text) {
      TextEngine::Optimized(regex) => capture_first_raw(regex, text),
      TextEngine::Mapped(regex) => capture_first_mapped(regex, text),
      TextEngine::Ecma { regex, .. } => Self::find_first_ecma(regex, text),
    }
  }

  /// Returns the optimized `regex::Regex` when it can match `text` directly, or
  /// `None` when the caller must use [`Self::find_from`] (for `Ecma`, or when
  /// an `iu` `\b`/`\B` pattern runs on text containing `ſ` or `K`).
  pub fn as_optimized_for(&self, text: &str) -> Option<&regex::Regex> {
    match self.engine_for(text) {
      TextEngine::Optimized(regex) => Some(regex),
      TextEngine::Mapped(_) | TextEngine::Ecma { .. } => None,
    }
  }

  /// Returns matches when [`Self::as_optimized_for`] returns `None` (either the
  /// normalized `regex` path for `iu` `\b`/`\B` on `ſ`/`K` text or `regress`),
  /// or `None` when the optimized engine can run directly on `text`.
  // Keep every call into regress behind an out-of-line boundary. Its public
  // matching entry points are inline and would otherwise copy the executor
  // into each crate using HybridRegex.
  #[inline(never)]
  pub fn find_from<'regex, 'text>(
    &'regex self,
    text: &'text str,
    start: usize,
  ) -> Option<HybridMatches<'regex, 'text>> {
    match self.engine_for(text) {
      TextEngine::Optimized(_) => None,
      TextEngine::Mapped(regex) => Some(HybridMatches(Self::find_from_mapped(regex, text, start))),
      TextEngine::Ecma { regex, .. } => {
        Some(HybridMatches(HybridMatchesInner::Ecma(regex.find_from(text, start))))
      }
    }
  }

  pub fn regex_pattern(&self) -> Option<&str> {
    match &self.0 {
      HybridRegexInner::Optimized { regex, .. } => Some(regex.as_str()),
      HybridRegexInner::Ecma { .. } => None,
    }
  }

  /// Returns `(pattern, flags)`. The optimized engine keeps its flags inside the
  /// pattern (for example `(?Ri)a`), so its flags part is empty.
  pub fn source_and_flags(&self) -> (&str, &str) {
    match &self.0 {
      HybridRegexInner::Optimized { regex, .. } => (regex.as_str(), ""),
      HybridRegexInner::Ecma { source, flags, .. } => (source, flags),
    }
  }

  pub fn matches(&self, text: &str) -> bool {
    match self.engine_for(text) {
      TextEngine::Optimized(regex) => regex.is_match(text),
      TextEngine::Mapped(regex) => Self::matches_mapped(regex, text),
      TextEngine::Ecma { regex, sticky } => Self::matches_ecma(regex, sticky, text),
    }
  }

  /// Replaces the first match of `self` in `haystack` with `replacement`,
  /// returning `Some` when the pattern matched (even if the rewritten string
  /// equals `haystack`) and `None` when it did not match.
  pub fn try_replace<'a>(&self, haystack: &'a str, replacement: &str) -> Option<Cow<'a, str>> {
    match self.engine_for(haystack) {
      TextEngine::Optimized(regex) => Self::try_replace_regex(regex, haystack, replacement),
      TextEngine::Mapped(regex) => Self::try_replace_mapped(regex, haystack, replacement, false),
      // `regress` uses regex-crate-style replacement tokens, not full
      // `String.prototype.replace` semantics. Numbered captures match JS and
      // are what Vite aliases rely on.
      TextEngine::Ecma { regex, sticky } => {
        Self::try_replace_ecma(regex, sticky, haystack, replacement)
      }
    }
  }

  pub fn replace<'a>(&self, haystack: &'a str, replacement: &str) -> Cow<'a, str> {
    self.try_replace(haystack, replacement).unwrap_or(Cow::Borrowed(haystack))
  }

  pub fn replace_all<'a>(&self, haystack: &'a str, replacement: &str) -> Cow<'a, str> {
    match self.engine_for(haystack) {
      TextEngine::Optimized(regex) => regex.replace_all(haystack, replacement),
      TextEngine::Mapped(regex) => Self::try_replace_mapped(regex, haystack, replacement, true)
        .unwrap_or(Cow::Borrowed(haystack)),
      TextEngine::Ecma { regex, .. } => Self::replace_all_ecma(regex, haystack, replacement),
    }
  }

  fn engine_for(&self, text: &str) -> TextEngine<'_> {
    match &self.0 {
      HybridRegexInner::Ecma { regex, sticky, .. } => TextEngine::Ecma { regex, sticky: *sticky },
      HybridRegexInner::Optimized { regex, iu_boundary: IuBoundary::None } => {
        TextEngine::Optimized(regex)
      }
      HybridRegexInner::Optimized { regex, iu_boundary: IuBoundary::EcmaOnNonAscii(lazy) } => {
        if contains_iu_word_non_ascii(text)
          && let Some(ecma) = lazy.get()
        {
          TextEngine::Ecma { regex: ecma, sticky: false }
        } else {
          TextEngine::Optimized(regex)
        }
      }
      HybridRegexInner::Optimized { regex, iu_boundary: IuBoundary::Normalize } => {
        if contains_iu_word_non_ascii(text) {
          TextEngine::Mapped(regex)
        } else {
          TextEngine::Optimized(regex)
        }
      }
    }
  }

  fn try_replace_regex<'a>(
    regex: &regex::Regex,
    haystack: &'a str,
    replacement: &str,
  ) -> Option<Cow<'a, str>> {
    if replacement.contains('$') {
      let caps = regex.captures(haystack)?;
      let m = caps.get(0).unwrap();
      let mut out = String::with_capacity(haystack.len());
      out.push_str(&haystack[..m.start()]);
      caps.expand(replacement, &mut out);
      out.push_str(&haystack[m.end()..]);
      Some(Cow::Owned(out))
    } else {
      let m = regex.find(haystack)?;
      let mut out = String::with_capacity(haystack.len() - m.len() + replacement.len());
      out.push_str(&haystack[..m.start()]);
      out.push_str(replacement);
      out.push_str(&haystack[m.end()..]);
      Some(Cow::Owned(out))
    }
  }

  #[cold]
  #[inline(never)]
  fn matches_mapped(regex: &regex::Regex, text: &str) -> bool {
    let mapped = normalize_iu_word_chars(text, None);
    regex.is_match(&mapped)
  }

  #[cold]
  #[inline(never)]
  fn find_from_mapped<'regex, 'text>(
    regex: &'regex regex::Regex,
    text: &str,
    start: usize,
  ) -> HybridMatchesInner<'regex, 'text> {
    let mut offsets = Vec::new();
    let mapped = normalize_iu_word_chars(text, Some(&mut offsets));
    let pos = if start > text.len() {
      mapped.len() + 1
    } else {
      assert!(text.is_char_boundary(start), "byte index {start} is not a char boundary");
      let idx = offsets.partition_point(|&(mapped_end, extra)| mapped_end + extra <= start);
      start - if idx == 0 { 0 } else { offsets[idx - 1].1 }
    };
    HybridMatchesInner::Mapped {
      regex,
      mapped,
      offsets,
      locs: regex.capture_locations(),
      pos,
      last_match_end: None,
    }
  }

  #[cold]
  #[inline(never)]
  fn try_replace_mapped<'a>(
    regex: &regex::Regex,
    haystack: &'a str,
    replacement: &str,
    all: bool,
  ) -> Option<Cow<'a, str>> {
    let mut offsets = Vec::new();
    let mapped = normalize_iu_word_chars(haystack, Some(&mut offsets));
    let mut out: Option<String> = None;
    let mut last_orig = 0;

    if replacement.contains('$') {
      for caps in regex.captures_iter(&mapped) {
        let m = caps.get(0).unwrap();
        let buf = out.get_or_insert_with(|| String::with_capacity(haystack.len()));
        let orig_start = map_offset(m.start(), &offsets);
        let orig_end = map_offset(m.end(), &offsets);
        buf.push_str(&haystack[last_orig..orig_start]);
        expand_replacement(
          replacement,
          |idx| {
            caps
              .get(idx)
              .map(|c| &haystack[map_offset(c.start(), &offsets)..map_offset(c.end(), &offsets)])
          },
          |name| {
            caps
              .name(name)
              .map(|c| &haystack[map_offset(c.start(), &offsets)..map_offset(c.end(), &offsets)])
          },
          buf,
        );
        last_orig = orig_end;
        if !all {
          break;
        }
      }
    } else {
      for m in regex.find_iter(&mapped) {
        let buf = out.get_or_insert_with(|| String::with_capacity(haystack.len()));
        let orig_start = map_offset(m.start(), &offsets);
        let orig_end = map_offset(m.end(), &offsets);
        buf.push_str(&haystack[last_orig..orig_start]);
        buf.push_str(replacement);
        last_orig = orig_end;
        if !all {
          break;
        }
      }
    }

    out.map(|mut buf| {
      buf.push_str(&haystack[last_orig..]);
      Cow::Owned(buf)
    })
  }

  #[inline(never)]
  fn find_first_ecma(regex: &regress::Regex, text: &str) -> Option<HybridMatch> {
    regex.find_from(text, 0).next().map(|m| HybridMatch(HybridMatchInner::Ecma(m)))
  }

  #[inline(never)]
  fn matches_ecma(regex: &regress::Regex, sticky: bool, text: &str) -> bool {
    regex.find_from(text, 0).next().is_some_and(|m| !sticky || m.range.start == 0)
  }

  #[inline(never)]
  fn try_replace_ecma<'a>(
    regex: &regress::Regex,
    sticky: bool,
    haystack: &'a str,
    replacement: &str,
  ) -> Option<Cow<'a, str>> {
    let m = regex.find_from(haystack, 0).next()?;
    if sticky && m.range.start != 0 {
      return None;
    }
    Some(Cow::Owned(regex.replace(haystack, replacement)))
  }

  #[inline(never)]
  fn replace_all_ecma<'a>(
    regex: &regress::Regex,
    haystack: &'a str,
    replacement: &str,
  ) -> Cow<'a, str> {
    if regex.find_from(haystack, 0).next().is_none() {
      return Cow::Borrowed(haystack);
    }
    Cow::Owned(regex.replace_all(haystack, replacement))
  }

  #[cfg(test)]
  fn uses_ecma(&self) -> bool {
    matches!(self.0, HybridRegexInner::Ecma { .. })
  }

  #[cfg(test)]
  fn uses_iu_boundary(&self) -> bool {
    !matches!(
      self.0,
      HybridRegexInner::Optimized { iu_boundary: IuBoundary::None, .. }
        | HybridRegexInner::Ecma { .. }
    )
  }

  #[cfg(test)]
  fn lazy_ecma_compiled(&self) -> bool {
    match &self.0 {
      HybridRegexInner::Optimized { iu_boundary: IuBoundary::EcmaOnNonAscii(lazy), .. } => {
        lazy.regex.get().is_some()
      }
      _ => false,
    }
  }
}

const LONG_S: &[u8] = "\u{017F}".as_bytes();
const KELVIN: &[u8] = "\u{212A}".as_bytes();

/// Returns `true` if `text` contains `ſ` (`U+017F`, UTF-8 `[0xC5, 0xBF]`) or
/// `K` (`U+212A`, UTF-8 `[0xE2, 0x84, 0xAA]`), the only non-ASCII characters
/// where ECMAScript `iu` `\b`/`\B` differs from ASCII `(?-u:\b)`/`(?-u:\B)`.
fn contains_iu_word_non_ascii(text: &str) -> bool {
  let bytes = text.as_bytes();
  memchr::memmem::find(bytes, LONG_S).is_some() || memchr::memmem::find(bytes, KELVIN).is_some()
}

/// Replaces every `ſ` (`U+017F`) with `s` and `K` (`U+212A`) with `k`.
/// When `offsets` is `Some`, appends `(mapped_end, cum_extra)` entries that map
/// UTF-8 byte offsets in the returned string back to `text`.
fn normalize_iu_word_chars(text: &str, mut offsets: Option<&mut Vec<(usize, usize)>>) -> String {
  let bytes = text.as_bytes();
  let mut mapped = String::with_capacity(text.len());
  let mut pos = 0;
  let mut cum_extra = 0;
  let s_finder = memchr::memmem::Finder::new(LONG_S);
  let k_finder = memchr::memmem::Finder::new(KELVIN);
  let mut next_s = s_finder.find(bytes);
  let mut next_k = k_finder.find(bytes);

  while let Some((hit, is_s)) = match (next_s, next_k) {
    (Some(s), Some(k)) => Some(if s < k { (s, true) } else { (k, false) }),
    (Some(s), None) => Some((s, true)),
    (None, Some(k)) => Some((k, false)),
    (None, None) => None,
  } {
    mapped.push_str(&text[pos..hit]);
    let (repl, needle_len) = if is_s { ('s', LONG_S.len()) } else { ('k', KELVIN.len()) };
    mapped.push(repl);
    if let Some(offsets) = offsets.as_deref_mut() {
      cum_extra += needle_len - 1;
      offsets.push((mapped.len(), cum_extra));
    }
    pos = hit + needle_len;
    if is_s {
      next_s = s_finder.find(&bytes[pos..]).map(|rel| pos + rel);
    } else {
      next_k = k_finder.find(&bytes[pos..]).map(|rel| pos + rel);
    }
  }
  mapped.push_str(&text[pos..]);
  mapped
}

fn map_offset(mapped_pos: usize, offsets: &[(usize, usize)]) -> usize {
  let idx = offsets.partition_point(|&(mapped_end, _)| mapped_end <= mapped_pos);
  mapped_pos + if idx == 0 { 0 } else { offsets[idx - 1].1 }
}

fn capture_first_raw(regex: &regex::Regex, text: &str) -> Option<HybridMatch> {
  if regex.captures_len() == 1 {
    let m = regex.find(text)?;
    return Some(HybridMatch(HybridMatchInner::Mapped {
      range: m.start()..m.end(),
      captures: Vec::new(),
    }));
  }
  let mut locs = regex.capture_locations();
  let m = regex.captures_read(&mut locs, text)?;
  let range = m.start()..m.end();
  let captures = (1..locs.len()).map(|i| locs.get(i).map(|(s, e)| s..e)).collect();
  Some(HybridMatch(HybridMatchInner::Mapped { range, captures }))
}

#[cold]
#[inline(never)]
fn capture_first_mapped(regex: &regex::Regex, text: &str) -> Option<HybridMatch> {
  let mut offsets = Vec::new();
  let mapped = normalize_iu_word_chars(text, Some(&mut offsets));
  if regex.captures_len() == 1 {
    let m = regex.find(&mapped)?;
    let range = map_offset(m.start(), &offsets)..map_offset(m.end(), &offsets);
    return Some(HybridMatch(HybridMatchInner::Mapped { range, captures: Vec::new() }));
  }
  let mut locs = regex.capture_locations();
  let m = regex.captures_read(&mut locs, &mapped)?;
  let range = map_offset(m.start(), &offsets)..map_offset(m.end(), &offsets);
  let captures = (1..locs.len())
    .map(|i| locs.get(i).map(|(s, e)| map_offset(s, &offsets)..map_offset(e, &offsets)))
    .collect();
  Some(HybridMatch(HybridMatchInner::Mapped { range, captures }))
}

/// Expands `regex`-style replacement tokens (`$$`, `$0`, `$1`, `$name`, `${...}`)
/// using slices of the original haystack so `ſ`/`K` are preserved verbatim.
fn expand_replacement<'a>(
  mut replacement: &str,
  get_group: impl Fn(usize) -> Option<&'a str>,
  get_name: impl Fn(&str) -> Option<&'a str>,
  out: &mut String,
) {
  let push_token = |token: &str, out: &mut String| {
    let matched = match token.parse::<usize>() {
      Ok(idx) => get_group(idx),
      Err(_) => get_name(token),
    };
    if let Some(s) = matched {
      out.push_str(s);
    }
  };
  while let Some(dollar) = replacement.find('$') {
    out.push_str(&replacement[..dollar]);
    replacement = &replacement[dollar..];
    let bytes = replacement.as_bytes();
    if bytes.get(1) == Some(&b'$') {
      out.push('$');
      replacement = &replacement[2..];
    } else if bytes.get(1) == Some(&b'{')
      && let Some(end) = replacement[2..].find('}')
    {
      push_token(&replacement[2..2 + end], out);
      replacement = &replacement[3 + end..];
    } else {
      let end = bytes.get(1..).map_or(0, |rest| {
        rest.iter().take_while(|&&b| b.is_ascii_alphanumeric() || b == b'_').count()
      });
      if end > 0 {
        push_token(&replacement[1..=end], out);
        replacement = &replacement[1 + end..];
      } else {
        out.push('$');
        replacement = &replacement[1..];
      }
    }
  }
  out.push_str(replacement);
}

/// Flags to hand to the `regex` crate, or `None` when the ECMAScript engine
/// is required. See [`HybridRegex::with_flags`].
fn flags_for_regex_crate(flags: &str) -> Option<String> {
  let mut out = String::with_capacity(flags.len());
  for c in flags.chars() {
    match c {
      'g' | 'd' => {}
      'i' | 'm' | 's' | 'u' => out.push(c),
      _ => return None,
    }
  }
  Some(out)
}

/// Builds `(regex_crate_pattern, iu_boundary)` with ECMAScript semantics
/// for CRLF and `\b`/`\B`/`\w`/`\W`/`\d`/`\D`, or returns `None` to fall back
/// to `regress`.
fn build_regex_crate_pattern(pattern: &str, engine_flags: &str) -> Option<(String, IuBoundary)> {
  // ECMAScript regex treats CRLF as a line break like LF
  // (e.g. `/a$/m.test("a\r\n")` and `/a$/m.test("a\n")` both return `true`).
  // Also when `s` flag is not used, `.` does not match CRLF like LF does not.
  if !pattern.contains('\\') {
    return Some((concat_string!("(?R", engine_flags, ")", pattern), IuBoundary::None));
  }

  let has_u = engine_flags.contains('u');
  let mut cur_i = engine_flags.contains('i');
  let mut i_stack: Vec<bool> = Vec::new();

  let mut out = String::with_capacity(4 + engine_flags.len() + pattern.len());
  out.push_str("(?R");
  out.push_str(engine_flags);
  out.push(')');

  let bytes = pattern.as_bytes();
  let (mut i, mut last_copied, mut has_iu_boundary, mut has_sk_sensitive_nocase) =
    (0, 0, false, false);

  while i < bytes.len() {
    match bytes[i] {
      b'\\' => {
        let Some(&next) = bytes.get(i + 1) else {
          break;
        };
        let cur_iu = cur_i && has_u;
        let nocase_u = has_u && !cur_i;
        let repl = match next {
          b'b' | b'B' if matches!(bytes.get(i + 2), Some(b'?' | b'*' | b'+' | b'{')) => {
            return None;
          }
          b'b' => {
            has_iu_boundary |= cur_iu;
            has_sk_sensitive_nocase |= nocase_u;
            Some("(?-u:\\b)")
          }
          b'B' => {
            has_iu_boundary |= cur_iu;
            has_sk_sensitive_nocase |= nocase_u;
            Some("(?-u:\\B)")
          }
          b'w' => {
            has_sk_sensitive_nocase |= nocase_u;
            Some(if cur_i && !cur_iu { "(?-i:[0-9A-Za-z_])" } else { "[0-9A-Za-z_]" })
          }
          b'W' => {
            has_sk_sensitive_nocase |= nocase_u;
            Some(if cur_i && !cur_iu { "(?-i:[^0-9A-Za-z_])" } else { "[^0-9A-Za-z_]" })
          }
          b'd' => Some("[0-9]"),
          b'D' => Some(if cur_i { "(?-i:[^0-9])" } else { "[^0-9]" }),
          b's' | b'S' | b'n' | b'r' | b't' | b'f' | b'v' => None,
          c if c.is_ascii() && !c.is_ascii_alphanumeric() => None,
          _ => {
            has_sk_sensitive_nocase |= nocase_u;
            None
          }
        };
        if let Some(repl) = repl {
          out.push_str(&pattern[last_copied..i]);
          out.push_str(repl);
          i += 2;
          last_copied = i;
        } else {
          i = next_char_end(pattern, i + 1);
        }
      }
      b'(' => {
        i_stack.push(cur_i);
        if bytes.get(i + 1) == Some(&b'?') {
          match bytes.get(i + 2) {
            Some(b':' | b'<') => i += 3,
            _ => {
              let (next_i, colon_end) = parse_inline_modifiers(bytes, i + 2, cur_i)?;
              cur_i = next_i;
              i = colon_end;
            }
          }
        } else {
          i += 1;
        }
      }
      b')' => {
        if let Some(prev_i) = i_stack.pop() {
          cur_i = prev_i;
        }
        i += 1;
      }
      b'[' => {
        has_sk_sensitive_nocase |= has_u && !cur_i;
        out.push_str(&pattern[last_copied..i]);
        i = rewrite_char_class(pattern, i, cur_i, has_u, &mut out)?;
        last_copied = i;
      }
      _ => {
        if has_u
          && !cur_i
          && (matches!(bytes[i], b's' | b'k')
            || (bytes[i] >= 0x80 && pattern[i..].starts_with(['\u{017f}', '\u{212a}'])))
        {
          has_sk_sensitive_nocase = true;
        }
        i = next_char_end(pattern, i);
      }
    }
  }

  out.push_str(&pattern[last_copied..]);
  let iu_boundary = if !has_iu_boundary {
    IuBoundary::None
  } else if has_sk_sensitive_nocase {
    IuBoundary::EcmaOnNonAscii(Box::new(LazyEcma {
      source: pattern.into(),
      flags: engine_flags.into(),
      regex: OnceLock::new(),
    }))
  } else {
    IuBoundary::Normalize
  };
  Some((out, iu_boundary))
}

/// Parses a JS inline modifier group header (`(?ims-ims:`), returning
/// `(new_i, after_colon)`, or `None` for lookaheads, standalone flags, or
/// invalid/duplicate modifiers.
fn parse_inline_modifiers(bytes: &[u8], mut pos: usize, mut cur_i: bool) -> Option<(bool, usize)> {
  let mut neg = false;
  let mut seen = 0u8;
  while pos < bytes.len() {
    match bytes[pos] {
      b':' => return (seen != 0).then_some((cur_i, pos + 1)),
      b'-' if !neg => neg = true,
      b'i' | b'm' | b's' => {
        let bit = match bytes[pos] {
          b'i' => 1,
          b'm' => 2,
          _ => 4,
        };
        if seen & bit != 0 {
          return None;
        }
        seen |= bit;
        if bit == 1 {
          cur_i = !neg;
        }
      }
      _ => return None,
    }
    pos += 1;
  }
  None
}

fn next_char_end(s: &str, pos: usize) -> usize {
  pos + s[pos..].chars().next().map_or(1, char::len_utf8)
}

fn parse_hex_byte(bytes: &[u8], pos: usize) -> Option<u8> {
  let pair = bytes.get(pos..pos + 2)?;
  pair
    .iter()
    .all(u8::is_ascii_hexdigit)
    .then(|| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
}

fn scan_braced(bytes: &[u8], pos: usize, pred: fn(&u8) -> bool) -> Option<usize> {
  if bytes.get(pos) != Some(&b'{') {
    return None;
  }
  let mut j = pos + 1;
  while j < bytes.len() && pred(&bytes[j]) {
    j += 1;
  }
  (j > pos + 1 && bytes.get(j) == Some(&b'}')).then_some(j + 1)
}

#[derive(Clone, Copy)]
enum ClassAtom {
  Word,
  NonWord,
  Digit,
  NonDigit,
  Space,
  NonSpace,
  Ascii(u8),
  NonAscii,
}

impl ClassAtom {
  fn shorthand_replacement(self) -> Option<&'static str> {
    match self {
      Self::Word => Some("[0-9A-Za-z_]"),
      Self::NonWord => Some("[^0-9A-Za-z_]"),
      Self::Digit => Some("[0-9]"),
      Self::NonDigit => Some("[^0-9]"),
      _ => None,
    }
  }
}

/// Scans one ECMAScript `ClassAtom` inside `[...]`, returning `(atom, next_pos)`,
/// or `None` to fall back to `regress` on syntax that differs from Rust `regex`.
fn scan_class_atom(pattern: &str, pos: usize, has_u: bool) -> Option<(ClassAtom, usize)> {
  let bytes = pattern.as_bytes();
  match bytes[pos] {
    b'[' => None,
    b'\\' => match *bytes.get(pos + 1)? {
      b'w' => Some((ClassAtom::Word, pos + 2)),
      b'W' => Some((ClassAtom::NonWord, pos + 2)),
      b'd' => Some((ClassAtom::Digit, pos + 2)),
      b'D' => Some((ClassAtom::NonDigit, pos + 2)),
      b's' => Some((ClassAtom::Space, pos + 2)),
      b'S' => Some((ClassAtom::NonSpace, pos + 2)),
      b'n' => Some((ClassAtom::Ascii(b'\n'), pos + 2)),
      b'r' => Some((ClassAtom::Ascii(b'\r'), pos + 2)),
      b't' => Some((ClassAtom::Ascii(b'\t'), pos + 2)),
      b'f' => Some((ClassAtom::Ascii(0x0c), pos + 2)),
      b'v' => Some((ClassAtom::Ascii(0x0b), pos + 2)),
      b'b' | b'B' | b'c' | b'U' => None,
      b'x' => {
        let val = parse_hex_byte(bytes, pos + 2)?;
        Some((if val.is_ascii() { ClassAtom::Ascii(val) } else { ClassAtom::NonAscii }, pos + 4))
      }
      b'u' => {
        if let Some(end) = scan_braced(bytes, pos + 2, u8::is_ascii_hexdigit) {
          let val = u32::from_str_radix(&pattern[pos + 3..end - 1], 16).ok()?;
          let atom = u8::try_from(val)
            .ok()
            .filter(u8::is_ascii)
            .map_or(ClassAtom::NonAscii, ClassAtom::Ascii);
          return Some((atom, end));
        }
        let hi = parse_hex_byte(bytes, pos + 2)?;
        let lo = parse_hex_byte(bytes, pos + 4)?;
        let atom =
          if hi == 0 && lo.is_ascii() { ClassAtom::Ascii(lo) } else { ClassAtom::NonAscii };
        Some((atom, pos + 6))
      }
      b'p' | b'P' => {
        if !has_u {
          return None;
        }
        let end = scan_braced(bytes, pos + 2, |&b| {
          b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'=')
        })?;
        Some((ClassAtom::NonAscii, end))
      }
      c if c.is_ascii() && !c.is_ascii_alphanumeric() => Some((ClassAtom::Ascii(c), pos + 2)),
      c if c.is_ascii() => None,
      _ => Some((ClassAtom::NonAscii, next_char_end(pattern, pos + 1))),
    },
    b if b.is_ascii() => Some((ClassAtom::Ascii(b), pos + 1)),
    _ => Some((ClassAtom::NonAscii, next_char_end(pattern, pos))),
  }
}

fn push_wrapped_class_item(raw: &str, out: &mut String) {
  out.push('[');
  if raw.starts_with('^') {
    out.push('\\');
  }
  out.push_str(raw);
  out.push(']');
}

/// Rewrites a character class under non-`u` `i` that mixes `\w` with non-ASCII items
/// or `\W` with ASCII letters so `\w`/`\W` do not fold `ſ`/`K` via outer `(?i)`.
fn rewrite_non_u_i_mixed_class(
  pattern: &str,
  body_start: usize,
  body_end: usize,
  negated: bool,
  has_word: bool,
  out: &mut String,
) -> Option<()> {
  let bytes = pattern.as_bytes();
  let mut pos = body_start;

  if negated {
    // Negated class with `\W` and ASCII letters: `\W` already excludes all non-ASCII
    // characters, so only `[0-9A-Za-z_]` minus ASCII-folded exclusions can match.
    out.push_str("(?i-u:[0-9A-Za-z_--[");
    while pos < body_end {
      let atom_start = pos;
      let (atom, atom_end) = scan_class_atom(pattern, pos, false)?;
      if atom_end < body_end && bytes[atom_end] == b'-' && atom_end + 1 < body_end {
        let (rhs, rhs_end) = scan_class_atom(pattern, atom_end + 1, false)?;
        match (atom, rhs) {
          (ClassAtom::Ascii(_), ClassAtom::Ascii(_)) => {
            push_wrapped_class_item(&pattern[atom_start..rhs_end], out);
          }
          (ClassAtom::Ascii(_), ClassAtom::NonAscii) => {
            out.push('[');
            if pattern[atom_start..atom_end].starts_with('^') {
              out.push('\\');
            }
            out.push_str(&pattern[atom_start..atom_end]);
            out.push_str("-\\x7F]");
          }
          // Non-ASCII ranges may be reversed (e.g. `[\u0100-\u00ff]`); let `regress` validate.
          _ => return None,
        }
        pos = rhs_end;
      } else {
        match atom {
          ClassAtom::NonWord | ClassAtom::Space | ClassAtom::NonAscii => {}
          ClassAtom::Digit => out.push_str("[0-9]"),
          ClassAtom::NonDigit => out.push_str("[A-Za-z_]"),
          ClassAtom::NonSpace | ClassAtom::Word => out.push_str("[0-9A-Za-z_]"),
          ClassAtom::Ascii(_) => push_wrapped_class_item(&pattern[atom_start..atom_end], out),
        }
        pos = atom_end;
      }
    }
    out.push_str("]])");
    return Some(());
  }

  // Positive class mixing `\w` with non-ASCII items, or `\W` with ASCII letters:
  // keep ASCII-closed items inside `(?-i:[...])` and fold remaining items under outer `(?i)`.
  let mut nocase = String::from(if has_word { "[0-9A-Za-z_]" } else { "[^0-9A-Za-z_]" });
  let mut icase = String::new();
  while pos < body_end {
    let atom_start = pos;
    let (atom, atom_end) = scan_class_atom(pattern, pos, false)?;
    if atom_end < body_end && bytes[atom_end] == b'-' && atom_end + 1 < body_end {
      let (rhs, rhs_end) = scan_class_atom(pattern, atom_end + 1, false)?;
      if has_word {
        match (atom, rhs) {
          (ClassAtom::Ascii(_), ClassAtom::Ascii(_)) => {
            push_wrapped_class_item(&pattern[atom_start..rhs_end], &mut nocase);
          }
          (ClassAtom::Ascii(_), ClassAtom::NonAscii) => {
            nocase.push('[');
            if pattern[atom_start..atom_end].starts_with('^') {
              nocase.push('\\');
            }
            nocase.push_str(&pattern[atom_start..atom_end]);
            nocase.push_str("-\\x7F]");
            icase.push_str("[\\u{80}-");
            icase.push_str(&pattern[atom_end + 1..rhs_end]);
            icase.push(']');
          }
          _ => push_wrapped_class_item(&pattern[atom_start..rhs_end], &mut icase),
        }
      } else {
        push_wrapped_class_item(&pattern[atom_start..rhs_end], &mut icase);
      }
      pos = rhs_end;
    } else {
      match atom {
        ClassAtom::Word | ClassAtom::NonWord => {}
        ClassAtom::Digit => nocase.push_str("[0-9]"),
        ClassAtom::NonDigit => nocase.push_str("[^0-9]"),
        ClassAtom::Space => nocase.push_str("\\s"),
        ClassAtom::NonSpace => nocase.push_str("\\S"),
        ClassAtom::Ascii(b) if has_word || !b.is_ascii_alphabetic() => {
          push_wrapped_class_item(&pattern[atom_start..atom_end], &mut nocase);
        }
        ClassAtom::Ascii(_) | ClassAtom::NonAscii => {
          push_wrapped_class_item(&pattern[atom_start..atom_end], &mut icase);
        }
      }
      pos = atom_end;
    }
  }

  out.push_str("(?:(?-i:[");
  out.push_str(&nocase);
  out.push_str("])|[");
  out.push_str(&icase);
  out.push_str("])");
  Some(())
}

/// Rewrites an ECMAScript character class starting at `class_start` (`'['`) into `out`,
/// returning the byte offset after `']'`, or `None` to fall back to `regress`.
fn rewrite_char_class(
  pattern: &str,
  class_start: usize,
  has_i: bool,
  has_u: bool,
  out: &mut String,
) -> Option<usize> {
  let bytes = pattern.as_bytes();
  let mut pos = class_start + 1;
  let out_class_start = out.len();
  out.push('[');
  let negated = bytes.get(pos) == Some(&b'^');
  if negated {
    out.push('^');
    pos += 1;
  }
  // Unclosed `[` or JS empty (`[]`) / any-char (`[^]`) class.
  if pos >= bytes.len() || bytes[pos] == b']' {
    return None;
  }

  let body_start = pos;
  let (mut has_word, mut has_non_word, mut has_ascii_letter, mut has_non_ascii) =
    (false, false, false, false);

  while pos < bytes.len() && bytes[pos] != b']' {
    // Rust `regex` treats `--`, `&&`, and `~~` inside `[...]` as set operators.
    if matches!(bytes[pos], b'&' | b'~' | b'-') && bytes.get(pos + 1) == Some(&bytes[pos]) {
      return None;
    }

    let atom_start = pos;
    let (atom, atom_end) = scan_class_atom(pattern, pos, has_u)?;

    if bytes.get(atom_end) == Some(&b'-') && bytes.get(atom_end + 1).is_some_and(|&b| b != b']') {
      if bytes[atom_start] == b'-'
        || bytes[atom_end + 1] == b'-'
        || (matches!(bytes[atom_end + 1], b'&' | b'~')
          && bytes.get(atom_end + 2) == Some(&bytes[atom_end + 1]))
      {
        return None;
      }
      let (rhs, rhs_end) = scan_class_atom(pattern, atom_end + 1, has_u)?;
      if atom.shorthand_replacement().is_some() || rhs.shorthand_replacement().is_some() {
        return None;
      }
      match (atom, rhs) {
        (ClassAtom::Ascii(lo), ClassAtom::Ascii(hi)) => {
          has_ascii_letter |= (lo <= b'Z' && hi >= b'A') || (lo <= b'z' && hi >= b'a');
        }
        (ClassAtom::Ascii(lo), ClassAtom::NonAscii) => {
          has_non_ascii = true;
          has_ascii_letter |= lo <= b'z';
        }
        _ => {
          has_non_ascii = true;
          has_ascii_letter = true;
        }
      }
      out.push_str(&pattern[atom_start..rhs_end]);
      pos = rhs_end;
    } else {
      match atom.shorthand_replacement() {
        Some(repl) => {
          has_word |= matches!(atom, ClassAtom::Word);
          has_non_word |= matches!(atom, ClassAtom::NonWord);
          out.push_str(repl);
        }
        None => {
          match atom {
            ClassAtom::Ascii(b) => has_ascii_letter |= b.is_ascii_alphabetic(),
            ClassAtom::NonAscii => has_non_ascii = true,
            _ => {}
          }
          out.push_str(&pattern[atom_start..atom_end]);
        }
      }
      pos = atom_end;
    }
  }

  if pos >= bytes.len() {
    return None;
  }
  out.push(']');

  // Under non-`u` `i`, `\w`/`\W` must stay strictly ASCII (no `ſ`/`K` folding).
  if has_i && !has_u && (has_word || has_non_word) {
    if (has_word && (has_non_word || !has_non_ascii)) || (has_non_word && !has_ascii_letter) {
      out.insert_str(out_class_start, "(?-i:");
      out.push(')');
    } else if !(negated && has_word) {
      out.truncate(out_class_start);
      rewrite_non_u_i_mixed_class(pattern, body_start, pos, negated, has_word, out)?;
    }
  }

  Some(pos + 1)
}

#[cfg(test)]
mod test {
  use crate::js_regex::HybridRegex;

  #[test]
  fn with_flags() {
    let reg = HybridRegex::with_flags("a", "i").unwrap();
    assert!(reg.matches("A"));

    let reg = HybridRegex::new("a").unwrap();
    assert!(!reg.matches("A"));
  }

  #[test]
  fn sticky_matches_only_at_start() {
    let reg = HybridRegex::with_flags("external-", "y").unwrap();
    assert!(reg.uses_ecma());
    assert!(reg.matches("external-first"));
    assert!(!reg.matches("prefix-external-fourth"));
    assert_eq!(reg.try_replace("external-first", "ok").as_deref(), Some("okfirst"));
    assert_eq!(reg.try_replace("prefix-external-fourth", "ok"), None);
  }

  #[test]
  fn regress_replace_all() {
    let reg = HybridRegex::new(r"\d+(?!\d)").unwrap();
    assert!(reg.uses_ecma());
    assert_eq!(reg.replace_all("111aa111", "1"), "1aa1");
  }

  #[test]
  fn ecma_replace_expands_replacement_tokens() {
    let reg = HybridRegex::new(r"^@app(?!/(?:excluded))(/.*)?$").unwrap();
    assert!(reg.uses_ecma());
    assert_eq!(reg.replace("@app/utils", "/abs/src/app$1"), "/abs/src/app/utils");

    let reg = HybridRegex::new(r"(foo)(?!bar)").unwrap();
    assert!(reg.uses_ecma());
    assert_eq!(reg.replace("foo baz", "$0:$$:$1:$2"), "foo:$:foo: baz");
  }

  #[test]
  fn ecma_replace_all_expands_replacement_tokens() {
    let reg = HybridRegex::new(r"(\d+)(?=px)").unwrap();
    assert!(reg.uses_ecma());
    assert_eq!(reg.replace_all("10px 20px", "$1rem"), "10rempx 20rempx");
  }

  #[test]
  fn source_and_flags_tell_flags_apart() {
    let plain = HybridRegex::with_flags("a", "").unwrap();
    let insensitive = HybridRegex::with_flags("a", "i").unwrap();
    assert_ne!(plain.source_and_flags(), insensitive.source_and_flags());

    let ecma = HybridRegex::with_flags("a(?=b)", "i").unwrap();
    assert!(ecma.uses_ecma());
    assert_eq!(ecma.source_and_flags(), ("a(?=b)", "i"));
    let ecma_global = HybridRegex::with_flags("a(?=b)", "ig").unwrap();
    assert_ne!(ecma.source_and_flags(), ecma_global.source_and_flags());
  }

  #[test]
  fn js_regex_compat_dot() {
    let dot_reg = HybridRegex::new(".").unwrap();
    assert!(!dot_reg.matches("\n"));
    assert!(!dot_reg.matches("\r\n"));
    // assert!(!dot_reg.matches("\u{2028}")); // FIXME: LINE SEPARATOR should not match
    // assert!(!dot_reg.matches("\u{2029}")); // FIXME: PARAGRAPH SEPARATOR should not match
    let dots_reg = HybridRegex::with_flags(".", "s").unwrap();
    assert!(dots_reg.matches("\n"));
    assert!(dots_reg.matches("\r\n"));
    assert!(dots_reg.matches("\u{2028}"));
    assert!(dots_reg.matches("\u{2029}"));
  }

  #[test]
  fn js_regex_compat_multiline() {
    let reg = HybridRegex::with_flags("a$", "m").unwrap();
    assert!(reg.matches("a\n"));
    assert!(reg.matches("a\r\n"));
  }

  #[test]
  fn global_and_has_indices_flags_use_the_fast_engine() {
    // Vite's build-import-analysis / worker filters are `/…/dg`. `g` and `d`
    // must not push an otherwise-supported pattern onto `regress`.
    let reg = HybridRegex::with_flags("import\\.meta\\.url", "dg").unwrap();
    assert!(!reg.uses_ecma());
    assert!(reg.matches("new URL('./x', import.meta.url)"));
    assert!(!reg.matches("no meta url here"));

    // `i` still applies when combined with the irrelevant flags.
    let reg = HybridRegex::with_flags("abc", "gid").unwrap();
    assert!(!reg.uses_ecma());
    assert!(reg.matches("ABC"));
  }

  #[test]
  fn vite_import_meta_url_code_filters_use_the_fast_engine() {
    // Exact patterns from Vite's `assetImportMetaUrlRE` / `workerImportMetaUrlRE`.
    let asset = HybridRegex::with_flags(
      "\\bnew\\s+URL\\s*\\(\\s*('[^']+'|\"[^\"]+\"|`[^`]+`)\\s*,\\s*import\\.meta\\.url\\s*(?:,\\s*)?\\)",
      "dg",
    )
    .unwrap();
    assert!(!asset.uses_ecma());
    assert!(asset.regex_pattern().unwrap().contains("(?-u:\\b)"));
    assert!(asset.matches("const u = new URL('./a.png', import.meta.url)"));
    assert!(asset.matches("new URL(`./a.png`, import.meta.url)"));
    assert!(asset.matches("énew URL('./a.png', import.meta.url)"));
    assert!(!asset.matches("const u = new URL('./a.png', other.url)"));
    assert!(!asset.matches("function newURL() { return import.meta.url }"));

    let worker = HybridRegex::with_flags(
      "\\bnew\\s+(?:Worker|SharedWorker)\\s*\\(\\s*(new\\s+URL\\s*\\(\\s*('[^']+'|\"[^\"]+\"|`[^`]+`)\\s*,\\s*import\\.meta\\.url\\s*(?:,\\s*)?\\))",
      "dg",
    )
    .unwrap();
    assert!(!worker.uses_ecma());
    assert!(worker.matches("new Worker(new URL('./w.js', import.meta.url))"));
    assert!(worker.matches("new SharedWorker(new URL('./w.js', import.meta.url))"));
    assert!(!worker.matches("new Worker('./w.js')"));
  }

  #[test]
  fn sticky_and_unicode_sets_still_use_ecma() {
    assert!(HybridRegex::with_flags("a", "y").unwrap().uses_ecma());
    assert!(HybridRegex::with_flags("a", "dy").unwrap().uses_ecma());
    assert!(HybridRegex::with_flags("[\\p{ASCII}]", "v").unwrap().uses_ecma());
  }

  type RegexCase<'a> = (&'a str, &'a str, bool, &'a [&'a str], &'a [&'a str]);

  fn check_cases(cases: &[RegexCase<'_>]) {
    for &(pat, flags, expect_ecma, yes, no) in cases {
      let reg = HybridRegex::with_flags(pat, flags).unwrap();
      assert_eq!(reg.uses_ecma(), expect_ecma, "/{pat}/{flags} engine mismatch");
      for s in yes {
        assert!(reg.matches(s), "/{pat}/{flags} should match {s:?}");
      }
      for s in no {
        assert!(!reg.matches(s), "/{pat}/{flags} should not match {s:?}");
      }
    }
  }

  #[test]
  fn js_ascii_shorthands_and_char_classes() {
    check_cases(&[
      // Direct reproductions from #12240 and negated/boundary forms
      (r"\d{3}", "", false, &["123"], &["١٢٣"]),
      (r"\D", "", false, &["١"], &["5"]),
      (r"\wa", "", false, &["aa", "_a", "0a"], &["éa"]),
      (r"\W", "", false, &["é"], &["a", "_"]),
      (r"\bé", "", false, &["aé"], &["éa"]),
      (r"é\b", "", false, &["éa"], &["é "]),
      (r"\bnew\s+URL", "", false, &["énew URL"], &["anew URL"]),
      (r"\Bé", "", false, &["éa"], &["aé"]),
      // Inside character classes (including non-range dashes)
      (r"[\d]", "", false, &["5"], &["١"]),
      (r"[^\d]", "", false, &["١"], &["5"]),
      (r"[\D]", "", false, &["١"], &["5"]),
      (r"[^\D]", "", false, &["5"], &["١"]),
      (r"[a\D]", "", false, &["a", "١"], &["5"]),
      (r"[\w]", "", false, &["a"], &["é"]),
      (r"[^\w]", "", false, &["é"], &["a"]),
      (r"[\W]", "", false, &["é"], &["a"]),
      (r"[^\W]", "", false, &["a"], &["é"]),
      (r"[a\W]", "", false, &["a", "é"], &["b"]),
      (r"[\w\W]", "", false, &["\n", "é", "a"], &[]),
      (r"[\w-]", "", false, &["-", "_"], &["`", "é"]),
      (r"[-\w]", "", false, &["-", "_"], &["`", "é"]),
      (r"[a-z-\w]", "", false, &["-", "_"], &["`", "é"]),
      (r"[\w\-a]", "", false, &["-", "_"], &["`", "é"]),
      (r"[\d\s]", "", false, &["5", "\u{00a0}"], &["١"]),
      // Escaped backslashes, brackets, and JS-specific class fallbacks
      (r"\\b", "", false, &[r"\b"], &["b"]),
      (r"\\\b", "", false, &[r"\a"], &[r"\ ", r"\é"]),
      (r"\[\d\]", "", false, &["[5]"], &["[١]"]),
      (r"[\\b]", "", false, &[r"\", "b"], &["\x08"]),
      (r"[\]\w]", "", false, &["]", "a"], &["é"]),
      (r"[\b]", "", true, &["\x08"], &["b", "a"]),
      (r"[\B]", "", true, &["B"], &[]),
      (r"[]\d]", "", true, &[], &["5"]),
      (r"[^]\w]", "", true, &["!a]"], &["!é]"]),
      (r"[a[\w]]", "", true, &["[]", "a]"], &["a"]),
      (r"[!--\w]", "", true, &["#", "a"], &["é"]),
      (r"[\w&&a]", "", true, &["&", "b"], &["é"]),
      (r"[\p{]}]", "", true, &["p}]", "{}]"], &["p]"]),
      // Quantified `\b` stays on `regress` instead of becoming `(?-u:\b)+`
      (r"\b+", "", true, &["a"], &[" "]),
      // Named captures, non-capturing groups, JS inline modifiers, and `[\u{...}]` stay fast
      (r"(?<id>\b\w+\b)", "", false, &["éfoo!"], &["é!"]),
      (r"(?:a|\b\d+)", "", false, &["é12"], &["١٢"]),
      (r"(?-i:\w+)", "iu", false, &["abc", "ABC"], &["é", "\u{017f}", "\u{212a}"]),
      (r"(?i:\w)", "u", false, &["a", "\u{017f}", "\u{212a}"], &["é"]),
      (r"(?i:[\w])", "", false, &["a", "A"], &["\u{017f}", "\u{212a}", "é"]),
      (r"(?i:[\W])", "", false, &["\u{017f}", "\u{212a}", "é"], &["a", "s", "k"]),
      (r"(?-i:[\w])", "iu", false, &["a", "A"], &["\u{017f}", "\u{212a}", "é"]),
      (r"(?-i:[\W])", "iu", false, &["\u{017f}", "\u{212a}", "é"], &["a", "s", "k"]),
      ("(?-i:\\b\u{017f})", "iu", false, &["a\u{017f}"], &["\u{017f}a"]),
      ("(?i:\\b\u{017f})", "u", false, &["\u{017f}a"], &["a\u{017f}"]),
      (r"\b(?:(?:a*){2})+(?-i:x)", "i", false, &["ax"], &["a", "aX"]),
      (r"\b(?:(?:a*){2})+[\u{41}]", "", false, &["aA"], &["a"]),
      (
        r"\b[^\W_]+(?-i:x)?\b",
        "iu",
        false,
        &["desk", "desx", "desX", "\u{017f}x", "de\u{017f}\u{212a}"],
        &["_", "é"],
      ),
    ]);

    // Invalid or duplicate inline modifiers still error via `regress`.
    HybridRegex::with_flags(r"(?-:\w)", "").unwrap_err();
    HybridRegex::with_flags(r"(?i-i:\w)", "").unwrap_err();
    HybridRegex::with_flags(r"(?ii:\w)", "").unwrap_err();

    // Pathological backtracking with inline modifiers or `[\u{...}]` stays linear-time on `regex`.
    let long_a = "a".repeat(24);
    for (pat, flags) in [(r"\b(?:(?:a*){2})+(?-i:x)", "i"), (r"\b(?:(?:a*){2})+[\u{41}]", "")] {
      let reg = HybridRegex::with_flags(pat, flags).unwrap();
      assert!(!reg.uses_ecma());
      assert!(!reg.matches(&long_a));
    }

    // Zero-width `\B` on multi-byte UTF-8 matches only at char boundaries.
    let non_b = HybridRegex::with_flags(r"\B", "").unwrap();
    assert!(!non_b.uses_ecma());
    assert_eq!(non_b.replace_all("é", "|"), "|é|");
    assert_eq!(non_b.replace_all("aé", "|"), "aé|");

    // Range dashes touching shorthands fall back: literal `-` without `u`, error with `u`.
    for (pat, yes, no) in [
      (r"[\w-a]", "-", "`"),
      (r"[!-\w]", "-", "#"),
      (r"[\d-a]", "-", ":"),
      (r"[--\w]", "-", "`"),
      (r"[\w--]", "-", "`"),
    ] {
      check_cases(&[(pat, "", true, &[yes], &[no, "é"])]);
      HybridRegex::with_flags(pat, "u").unwrap_err();
    }
    HybridRegex::with_flags(r"[\B]", "u").unwrap_err();
    HybridRegex::with_flags(r"[a--\w]", "").unwrap_err();

    // Raw string patterns via `HybridRegex::new` keep the existing Rust `regex`
    // path (e.g. `(?i)dep\.mjs$` in string-valued `codeSplitting.groups[].test`).
    let raw = HybridRegex::new(r"(?i)dep\.mjs$").unwrap();
    assert!(!raw.uses_ecma());
    assert!(raw.matches("Dep.mjs"));
    assert!(!raw.matches("dep_mjs"));
  }

  #[test]
  fn flags_and_iu_word_boundaries() {
    check_cases(&[
      // Non-`u` `i`: `\w`, `\W`, `\b`, `\D` and `[\w]`/`[\W]` stay ASCII (no `ſ`/`K` folding)
      (r"\w", "i", false, &["a", "A", "_"], &["é", "\u{017f}", "\u{212a}"]),
      (r"\W", "i", false, &["é", "\u{017f}", "\u{212a}"], &["a", "A", "s", "k"]),
      ("\\b\u{017f}", "i", false, &["a\u{017f}"], &["\u{017f}a"]),
      (r"[\w]", "i", false, &["a", "A", "_"], &["é", "\u{017f}", "\u{212a}"]),
      (r"[\w-]+", "i", false, &["foo-bar", "-"], &["é", "\u{017f}", "\u{212a}"]),
      (r"[\W]", "i", false, &["é", "\u{017f}", "\u{212a}"], &["a", "s", "k", "_"]),
      (r"[^\w]", "i", false, &["é", "\u{017f}", "\u{212a}"], &["a", "s", "k", "_"]),
      (r"[^\W]", "i", false, &["a", "A", "s", "k", "_"], &["é", "\u{017f}", "\u{212a}"]),
      (r"[\W_]", "i", false, &["_", "é", "\u{017f}", "\u{212a}"], &["a", "s", "k"]),
      (r"[^\W_]", "i", false, &["a", "s", "k"], &["_", "é", "\u{017f}", "\u{212a}"]),
      (r"[é\w]", "i", false, &["é", "É", "a", "s"], &["\u{017f}", "\u{212a}", "à"]),
      (r"[és\w]", "i", false, &["é", "É", "s", "S"], &["\u{017f}", "\u{212a}", "à"]),
      (r"[a\W]", "i", false, &["a", "A", "é", "\u{017f}", "\u{212a}"], &["b", "s", "k", "_"]),
      (r"[s\W]", "i", false, &["s", "S", "é", "\u{017f}", "\u{212a}"], &["a", "k", "_"]),
      (r"[^a\w]", "i", false, &["é", "\u{017f}", "\u{212a}"], &["a", "A", "s", "k"]),
      (r"[^a\W]", "i", false, &["b", "B", "s", "k", "_"], &["a", "A", "é", "\u{017f}", "\u{212a}"]),
      (r"[^s\W]", "i", false, &["a", "A", "k", "_"], &["s", "S", "é", "\u{017f}", "\u{212a}"]),
      (
        r"[^a-m\W]",
        "i",
        false,
        &["n", "Z", "s", "0", "_"],
        &["a", "M", "k", "é", "\u{017f}", "\u{212a}"],
      ),
      (r"[^é\W]", "i", false, &["a", "s", "k", "_"], &["é", "É", "\u{017f}", "\u{212a}"]),
      (r"[a-é\w]", "i", false, &["a", "A", "é", "É", "s"], &["\u{017f}", "\u{212a}", "ÿ"]),
      (r"[\w\W]", "i", false, &["a", "é", "\u{017f}", "\n"], &[]),
      (r"[^\w\W]", "i", false, &[], &["a", "é", "\u{017f}", "\n"]),
      (r"\D", "i", false, &["١", "a"], &["5"]),
      // `u` alone stays ASCII on the fast engine
      (r"\w", "u", false, &["a"], &["é", "\u{017f}", "\u{212a}"]),
      // `iu`: plain patterns, `\d`, `\w`, `\W`, `[\W]`, and `\b`/`\B` stay on `regex`
      ("style", "iu", false, &["STYLE", "\u{017f}tyle"], &[]),
      (r"\d+", "iu", false, &["123"], &["١٢٣"]),
      (r"\w", "iu", false, &["a", "\u{017f}", "\u{212a}"], &["é"]),
      (r"\W", "iu", false, &["é"], &["a", "s", "k", "\u{017f}", "\u{212a}"]),
      (r"[\w]", "iu", false, &["a", "\u{017f}", "\u{212a}"], &["é"]),
      (r"[\W_]", "iu", false, &["_", "é"], &["a", "s", "k", "\u{017f}", "\u{212a}"]),
      (r"^[^\W_]+$", "iu", false, &["desk", "\u{017f}", "\u{212a}"], &["_", "é"]),
      ("\\b\u{017f}", "iu", false, &["\u{017f}a"], &["a\u{017f}"]),
      ("\\b\u{212a}", "iu", false, &["\u{212a}a"], &["a\u{212a}"]),
      ("\\B\u{017f}", "iu", false, &["a\u{017f}"], &[" \u{017f}"]),
      (r"foo\b", "iu", false, &["foo "], &["foo\u{017f}", "foo\u{212a}"]),
      (r"\bfoo", "iu", false, &[" foo"], &["\u{017f}foo", "\u{212a}foo"]),
      // Unicode `\s` is preserved
      (r"\s", "", false, &["\u{00a0}", "\u{2003}"], &[]),
    ]);

    // Captures & replacements preserve ASCII shorthand semantics.
    let reg = HybridRegex::with_flags(r"\b(\w+)-(\d+)\b", "i").unwrap();
    assert!(!reg.uses_ecma());
    assert_eq!(reg.replace("éfoo-42!", "$2:$1"), "é42:foo!");
    assert_eq!(reg.replace("é-١٢", "$2:$1"), "é-١٢");

    // Reversed ranges inside non-`u` `i` shorthand classes still error.
    HybridRegex::with_flags(r"[\w\Wz-a]", "i").unwrap_err();
    HybridRegex::with_flags(r"[^a\W\u0100-\u00ff]", "i").unwrap_err();
  }

  #[test]
  fn iu_boundary_normalization_stays_linear_and_preserves_chars() {
    // Nested quantifier with `iu` `\b` must stay on linear-time `regex` even on `ſ`/`K` inputs.
    let pathological = HybridRegex::with_flags(r"\b(?:(?:a*){2})+x", "iu").unwrap();
    assert!(!pathological.uses_ecma());
    assert!(pathological.uses_iu_boundary());
    assert!(pathological.as_optimized_for("abx").is_some());
    assert!(!pathological.matches("abx"));
    assert!(pathological.matches("ax"));

    let long_s = format!("{}\u{017f}", "a".repeat(24));
    let kelvin = format!("{}\u{212a}", "a".repeat(24));
    assert!(pathological.as_optimized_for(&long_s).is_none());
    assert!(pathological.as_optimized_for(&kelvin).is_none());
    assert!(!pathological.matches(&long_s));
    assert!(!pathological.matches(&kelvin));
    assert_eq!(pathological.replace(&long_s, "!"), long_s);
    assert_eq!(pathological.replace_all(&kelvin, "!"), kelvin);
    assert!(pathological.find_from(&long_s, 0).unwrap().next().is_none());

    // `replace`, `replace_all`, and `find_from` preserve original `ſ`/`K` slices and captures.
    let words = HybridRegex::with_flags(r"\b(?<word>\w+)\b", "iu").unwrap();
    assert!(words.uses_iu_boundary());
    let sample = " \u{017f}tyle \u{212a}elvin ";
    assert_eq!(
      words.replace(sample, "[$0|${1}|$word|${word}|$$|${}|$!|${unclosed]"),
      " [\u{017f}tyle|\u{017f}tyle|\u{017f}tyle|\u{017f}tyle|$||$!|${unclosed] \u{212a}elvin "
    );
    assert_eq!(words.replace_all(sample, "<$1>"), " <\u{017f}tyle> <\u{212a}elvin> ");
    assert_eq!(words.replace_all(sample, "X"), " X X ");

    let first = words.find_first(sample).unwrap();
    assert_eq!(&sample[first.range().clone()], "\u{017f}tyle");
    assert_eq!(&sample[first.group(1).unwrap()], "\u{017f}tyle");
    assert_eq!(words.try_replace(" \u{017f} ", "\u{017f}").as_deref(), Some(" \u{017f} "));
    assert_eq!(words.try_replace(" \u{017f} ", "$1").as_deref(), Some(" \u{017f} "));
    assert_eq!(pathological.try_replace(&long_s, "!"), None);

    let found: Vec<_> = words.find_from(sample, 0).unwrap().collect();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].group_count(), 2);
    assert_eq!(&sample[found[0].range().clone()], "\u{017f}tyle");
    assert_eq!(&sample[found[0].group(1).unwrap()], "\u{017f}tyle");
    assert_eq!(found[0].group(2), None);
    assert_eq!(&sample[found[1].range().clone()], "\u{212a}elvin");
    assert_eq!(&sample[found[1].group(1).unwrap()], "\u{212a}elvin");

    // Zero-width boundaries and non-zero `find_from` start offsets.
    let word_b = HybridRegex::with_flags(r"\b", "iu").unwrap();
    let non_b = HybridRegex::with_flags(r"\B", "iu").unwrap();
    let alt_b = HybridRegex::with_flags(r"a|\b", "iu").unwrap();
    assert_eq!(word_b.find_first("\u{017f} ").unwrap().range(), &(0..0));
    assert_eq!(non_b.find_first("\u{017f} ").unwrap().range(), &(3..3));
    assert_eq!(word_b.replace_all("\u{017f}a", "|"), "|\u{017f}a|");
    assert_eq!(non_b.replace_all("\u{017f}a", "|"), "\u{017f}|a");
    assert_eq!(alt_b.replace_all("a\u{017f}", "|"), "|\u{017f}|");

    let starts: Vec<_> =
      word_b.find_from("\u{017f}a", 0).unwrap().map(|m| m.range().clone()).collect();
    assert_eq!(starts, [0..0, 3..3]);
    let mut at_end = word_b.find_from("\u{017f}a", "\u{017f}a".len()).unwrap();
    assert_eq!(at_end.next().map(|m| m.range().clone()), Some(3..3));
    assert!(at_end.next().is_none());
    assert!(word_b.find_from("\u{017f}a", 99).unwrap().next().is_none());

    // Non-zero `start` preserves preceding `ſ` boundary context instead of slicing at `start`.
    let mid_text = "\u{017f}\u{212a} \u{212a}a";
    let mid_hits: Vec<_> = words
      .find_from(mid_text, "\u{017f}".len())
      .unwrap()
      .map(|m| &mid_text[m.range().clone()])
      .collect();
    assert_eq!(mid_hits, ["\u{212a}a"]);

    let alt_s = HybridRegex::with_flags("\\b(?:const \\b\u{017f}|const)\\b", "iu").unwrap();
    let alt_input = "const \u{017f} ";
    assert_eq!(&alt_input[alt_s.find_first(alt_input).unwrap().range().clone()], "const \u{017f}");
    assert_eq!(alt_s.replace(alt_input, "[$0]"), "[const \u{017f}] ");

    // Escaped `\\b` under `iu` does not enable boundary normalization.
    let escaped = HybridRegex::with_flags(r"\\b", "iu").unwrap();
    assert!(!escaped.uses_ecma());
    assert!(!escaped.uses_iu_boundary());
    assert!(escaped.as_optimized_for("\u{017f}").is_some());

    // Mixed-scope `iu` `\b` with `(?-i:x)` (insensitive to `s`/`ſ`/`k`/`K`) stays normalized on `regex`.
    let mixed_x = HybridRegex::with_flags(r"\b[^\W_]+(?-i:x)?\b", "iu").unwrap();
    assert!(!mixed_x.uses_ecma());
    assert!(mixed_x.uses_iu_boundary());
    assert!(mixed_x.matches("desk"));
    assert!(mixed_x.matches("de\u{017f}\u{212a}x"));
    assert_eq!(mixed_x.replace(" \u{017f}x ", "[$0]"), " [\u{017f}x] ");
    let mixed_x_bt = HybridRegex::with_flags(r"\b(?:(?:a*){2})+(?-i:x)\b", "iu").unwrap();
    assert!(!mixed_x_bt.uses_ecma());
    assert!(!mixed_x_bt.matches(&long_s));

    // Mixed-scope `iu` `\b` with a `s`/`ſ`-sensitive case-sensitive atom stays on `regex` for
    // ASCII inputs and falls back lazily to `regress` only on inputs containing `ſ`/`K`.
    let mixed_s = HybridRegex::with_flags(r"(?-i:s)\b", "iu").unwrap();
    assert!(!mixed_s.uses_ecma());
    assert!(mixed_s.uses_iu_boundary());
    assert!(mixed_s.as_optimized_for("s ").is_some());
    assert!(mixed_s.matches("s "));
    assert!(!mixed_s.matches("S "));
    assert_eq!(mixed_s.find_first("s ").unwrap().range(), &(0..1));
    assert_eq!(mixed_s.replace("s ", "X"), "X ");
    assert!(!mixed_s.lazy_ecma_compiled());
    assert!(mixed_s.as_optimized_for("s\u{017f}").is_none());
    assert!(mixed_s.lazy_ecma_compiled());
    assert!(!mixed_s.matches("\u{017f} "));
    assert!(!mixed_s.matches("s\u{017f}"));
    assert!(mixed_s.find_first("s\u{017f}").is_none());
    assert_eq!(mixed_s.replace("s\u{017f}", "X"), "s\u{017f}");
    assert_eq!(mixed_s.replace_all("s s\u{017f}", "X"), "X s\u{017f}");

    let mixed_s_class = HybridRegex::with_flags(r"\b[^\W_]+(?-i:s)?\b", "iu").unwrap();
    assert!(!mixed_s_class.uses_ecma());
    assert!(mixed_s_class.matches("desk"));
    let mixed_s_bt = HybridRegex::with_flags(r"\b(?:(?:a*){2})+(?-i:s)\b", "iu").unwrap();
    assert!(!mixed_s_bt.matches(&"a".repeat(24)));

    // Successful `find_first` / `try_replace` through lazy `regress` fallback, including
    // `regress` replacement-token behavior when `ſ` is present.
    let mixed_kw = HybridRegex::with_flags(r"\b(?<kw>(?-i:const))\b", "iu").unwrap();
    assert_eq!(mixed_kw.replace("const x = 1;", "[$kw]"), "[const] x = 1;");
    assert!(!mixed_kw.lazy_ecma_compiled());
    let mixed_with_s = "/* \u{017f} */ const x = 1;";
    assert_eq!(&mixed_with_s[mixed_kw.find_first(mixed_with_s).unwrap().range().clone()], "const");
    assert!(mixed_kw.lazy_ecma_compiled());
    assert_eq!(
      mixed_kw.try_replace(mixed_with_s, "let").as_deref(),
      Some("/* \u{017f} */ let x = 1;")
    );
    assert_eq!(mixed_kw.replace(mixed_with_s, "[$kw]"), "/* \u{017f} */ [$kw] x = 1;");

    // `u` pattern with `(?i:\b)` and outer case-sensitive `s` uses lazy fallback on `ſ`.
    let mixed_u = HybridRegex::with_flags(r"s(?i:\b)", "u").unwrap();
    assert!(!mixed_u.uses_ecma());
    assert!(mixed_u.matches("s "));
    assert!(!mixed_u.lazy_ecma_compiled());
    assert!(!mixed_u.matches("\u{017f} "));
    assert!(mixed_u.lazy_ecma_compiled());
    assert!(!mixed_u.matches("s\u{017f}"));

    // `try_replace` reports whether a replacement matched from a single pass:
    // a missing match returns `None`, while a valid no-op match still returns `Some`.
    let alias_re = HybridRegex::with_flags(r"^\bde[^\W_]{2}(?-i:s)?\b", "iu").unwrap();
    assert_eq!(
      alias_re.try_replace("desk-\u{017f}.mjs", "X").is_some(),
      alias_re.find_first("desk-\u{017f}.mjs").is_some()
    );
    assert_eq!(alias_re.try_replace("desk.mjs", "X").as_deref(), Some("X.mjs"));
    assert_eq!(alias_re.try_replace("desk.mjs", "desk").as_deref(), Some("desk.mjs"));

    let plain_noop = HybridRegex::with_flags(r"^(foo)$", "").unwrap();
    assert_eq!(plain_noop.try_replace("foo", "foo").as_deref(), Some("foo"));
    assert_eq!(plain_noop.try_replace("foo", "$1").as_deref(), Some("foo"));
    assert_eq!(plain_noop.try_replace("bar", "foo"), None);
  }
}
