use std::{borrow::Cow, fmt, ops::Range};

use crate::concat_string;

/// Uses `regex` for common JavaScript patterns and falls back to `regress` for
/// features such as backreferences and lookaround assertions.
#[derive(Clone)]
pub struct HybridRegex(HybridRegexInner);

#[derive(Clone)]
enum HybridRegexInner {
  Optimized(regex::Regex),
  /// `sticky` holds the `y` flag, which `regress` ignores. Only `matches` honors it.
  /// `regress::Regex` cannot give back its pattern, so `source` and `flags` keep it.
  Ecma {
    regex: regress::Regex,
    sticky: bool,
    source: Box<str>,
    flags: Box<str>,
  },
}

impl fmt::Debug for HybridRegex {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match &self.0 {
      HybridRegexInner::Optimized(regex) => {
        f.debug_tuple("Optimized").field(&regex.as_str()).finish()
      }
      // `regress::Regex`'s derived formatter walks its compiled instruction program. Apart from
      // producing noisy output, calling it retains every instruction's formatter in release builds.
      HybridRegexInner::Ecma { .. } => f.write_str("Ecma(..)"),
    }
  }
}

/// An iterator over matches from the ECMAScript fallback engine.
#[derive(Debug)]
pub struct HybridMatches<'regex, 'text>(regress::Matches<'regex, 'text>);

/// A match from the ECMAScript fallback engine.
#[derive(Debug, Clone)]
pub struct HybridMatch(regress::Match);

impl Iterator for HybridMatches<'_, '_> {
  type Item = HybridMatch;

  #[inline(never)]
  fn next(&mut self) -> Option<Self::Item> {
    self.0.next().map(HybridMatch)
  }
}

impl HybridMatch {
  pub fn range(&self) -> &Range<usize> {
    &self.0.range
  }

  pub fn group_count(&self) -> usize {
    1 + self.0.captures.len()
  }

  pub fn group(&self, index: usize) -> Option<Range<usize>> {
    self.0.group(index)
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
    Self(HybridRegexInner::Optimized(regex))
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
      && let Some(regex_pattern) = build_regex_crate_pattern(pattern, &engine_flags)
      && let Ok(reg) = regex::Regex::new(&regex_pattern)
    {
      return Ok(Self::from_optimized(reg));
    }
    let regex = regress::Regex::with_flags(pattern, flags)?;
    Ok(Self(HybridRegexInner::Ecma {
      regex,
      sticky: flags.contains('y'),
      source: pattern.into(),
      flags: flags.into(),
    }))
  }

  pub fn as_optimized(&self) -> Option<&regex::Regex> {
    match &self.0 {
      HybridRegexInner::Optimized(regex) => Some(regex),
      HybridRegexInner::Ecma { .. } => None,
    }
  }

  /// Returns matches from the ECMAScript fallback, or `None` when this regex
  /// uses the optimized engine.
  // Keep every call into regress behind an out-of-line boundary. Its public
  // matching entry points are inline and would otherwise copy the executor
  // into each crate using HybridRegex.
  #[inline(never)]
  pub fn find_from<'regex, 'text>(
    &'regex self,
    text: &'text str,
    start: usize,
  ) -> Option<HybridMatches<'regex, 'text>> {
    match &self.0 {
      HybridRegexInner::Optimized(_) => None,
      HybridRegexInner::Ecma { regex, .. } => Some(HybridMatches(regex.find_from(text, start))),
    }
  }

  pub fn regex_pattern(&self) -> Option<&str> {
    match &self.0 {
      HybridRegexInner::Optimized(regex) => Some(regex.as_str()),
      HybridRegexInner::Ecma { .. } => None,
    }
  }

  /// Returns `(pattern, flags)`. The optimized engine keeps its flags inside the
  /// pattern (for example `(?Ri)a`), so its flags part is empty.
  pub fn source_and_flags(&self) -> (&str, &str) {
    match &self.0 {
      HybridRegexInner::Optimized(regex) => (regex.as_str(), ""),
      HybridRegexInner::Ecma { source, flags, .. } => (source, flags),
    }
  }

  pub fn matches(&self, text: &str) -> bool {
    match &self.0 {
      HybridRegexInner::Optimized(regex) => regex.is_match(text),
      HybridRegexInner::Ecma { .. } => self.matches_ecma(text),
    }
  }

  pub fn replace<'a>(&self, haystack: &'a str, replacement: &str) -> Cow<'a, str> {
    match &self.0 {
      HybridRegexInner::Optimized(regex) => regex.replace(haystack, replacement),
      HybridRegexInner::Ecma { .. } => {
        // `regress` uses regex-crate-style replacement tokens, not full
        // `String.prototype.replace` semantics. Numbered captures match JS and
        // are what Vite aliases rely on.
        self.replace_ecma(haystack, replacement)
      }
    }
  }

  pub fn replace_all<'a>(&self, haystack: &'a str, replacement: &str) -> Cow<'a, str> {
    match &self.0 {
      HybridRegexInner::Optimized(regex) => regex.replace_all(haystack, replacement),
      HybridRegexInner::Ecma { .. } => self.replace_all_ecma(haystack, replacement),
    }
  }

  #[inline(never)]
  fn matches_ecma(&self, text: &str) -> bool {
    let HybridRegexInner::Ecma { sticky, .. } = self.0 else { unreachable!() };
    self
      .find_from(text, 0)
      .and_then(|mut matches| matches.next())
      .is_some_and(|m| !sticky || m.range().start == 0)
  }

  #[inline(never)]
  fn replace_ecma<'a>(&self, haystack: &'a str, replacement: &str) -> Cow<'a, str> {
    let HybridRegexInner::Ecma { regex, .. } = &self.0 else { unreachable!() };
    let Some(mut matches) = self.find_from(haystack, 0) else { unreachable!() };
    if matches.next().is_none() {
      return Cow::Borrowed(haystack);
    }
    Cow::Owned(regex.replace(haystack, replacement))
  }

  #[inline(never)]
  fn replace_all_ecma<'a>(&self, haystack: &'a str, replacement: &str) -> Cow<'a, str> {
    let HybridRegexInner::Ecma { regex, .. } = &self.0 else { unreachable!() };
    let Some(mut matches) = self.find_from(haystack, 0) else { unreachable!() };
    if matches.next().is_none() {
      return Cow::Borrowed(haystack);
    }
    Cow::Owned(regex.replace_all(haystack, replacement))
  }

  #[cfg(test)]
  fn uses_ecma(&self) -> bool {
    matches!(self.0, HybridRegexInner::Ecma { .. })
  }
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

/// Builds a `regex`-crate pattern with ECMAScript semantics for CRLF and
/// `\b`/`\B`/`\w`/`\W`/`\d`/`\D`, or returns `None` to fall back to `regress`.
fn build_regex_crate_pattern(pattern: &str, engine_flags: &str) -> Option<String> {
  // ECMAScript regex treats CRLF as a line break like LF
  // (e.g. `/a$/m.test("a\r\n")` and `/a$/m.test("a\n")` both return `true`).
  // Also when `s` flag is not used, `.` does not match CRLF like LF does not.
  if !pattern.contains('\\') {
    return Some(concat_string!("(?R", engine_flags, ")", pattern));
  }

  let has_i = engine_flags.contains('i');
  let has_u = engine_flags.contains('u');
  let iu = has_i && has_u;

  let mut out = String::with_capacity(4 + engine_flags.len() + pattern.len());
  out.push_str("(?R");
  out.push_str(engine_flags);
  out.push(')');

  let bytes = pattern.as_bytes();
  let (mut i, mut last_copied) = (0, 0);

  while i < bytes.len() {
    match bytes[i] {
      b'\\' => {
        let Some(&next) = bytes.get(i + 1) else {
          break;
        };
        let repl = match next {
          b'b' | b'B' if iu || matches!(bytes.get(i + 2), Some(b'?' | b'*' | b'+' | b'{')) => {
            return None;
          }
          b'b' => Some("(?-u:\\b)"),
          b'B' => Some("(?-u:\\B)"),
          b'w' => Some(if has_i && !iu { "(?-i:[0-9A-Za-z_])" } else { "[0-9A-Za-z_]" }),
          b'W' => Some(if has_i && !iu { "(?-i:[^0-9A-Za-z_])" } else { "[^0-9A-Za-z_]" }),
          b'd' => Some("[0-9]"),
          b'D' => Some(if has_i { "(?-i:[^0-9])" } else { "[^0-9]" }),
          _ => None,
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
      // Bail out on inline flag modifiers (e.g. `(?i:...)`, `(?-i:...)`) and lookaheads so
      // `regress` handles them; keep `(?:...)` and `(?<name>...)` on the fast path.
      b'(' if bytes.get(i + 1) == Some(&b'?') && !matches!(bytes.get(i + 2), Some(b':' | b'<')) => {
        return None;
      }
      b'[' => {
        out.push_str(&pattern[last_copied..i]);
        i = rewrite_char_class(pattern, i, has_u, &mut out)?;
        last_copied = i;
      }
      _ => i += 1,
    }
  }

  out.push_str(&pattern[last_copied..]);
  Some(out)
}

fn next_char_end(s: &str, pos: usize) -> usize {
  pos + s[pos..].chars().next().map_or(1, char::len_utf8)
}

fn has_hex_digits(bytes: &[u8], pos: usize, count: usize) -> bool {
  bytes.get(pos..pos + count).is_some_and(|s| s.iter().all(u8::is_ascii_hexdigit))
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

/// Scans one ECMAScript `ClassAtom` inside `[...]`, returning `(shorthand_replacement, next_pos)`,
/// or `None` to fall back to `regress` on syntax that differs from Rust `regex`.
fn scan_class_atom(
  pattern: &str,
  pos: usize,
  has_u: bool,
) -> Option<(Option<&'static str>, usize)> {
  let bytes = pattern.as_bytes();
  match bytes[pos] {
    b'[' => None,
    b'\\' => match *bytes.get(pos + 1)? {
      b'w' => Some((Some("[0-9A-Za-z_]"), pos + 2)),
      b'W' => Some((Some("[^0-9A-Za-z_]"), pos + 2)),
      b'd' => Some((Some("[0-9]"), pos + 2)),
      b'D' => Some((Some("[^0-9]"), pos + 2)),
      b'b' | b'B' | b'c' | b'U' => None,
      b'x' => has_hex_digits(bytes, pos + 2, 2).then_some((None, pos + 4)),
      b'u' => {
        if has_u && let Some(end) = scan_braced(bytes, pos + 2, u8::is_ascii_hexdigit) {
          return Some((None, end));
        }
        has_hex_digits(bytes, pos + 2, 4).then_some((None, pos + 6))
      }
      b'p' | b'P' => {
        if !has_u {
          return None;
        }
        let end = scan_braced(bytes, pos + 2, |&b| {
          b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'=')
        })?;
        Some((None, end))
      }
      _ => Some((None, next_char_end(pattern, pos + 1))),
    },
    _ => Some((None, next_char_end(pattern, pos))),
  }
}

/// Rewrites an ECMAScript character class starting at `class_start` (`'['`) into `out`,
/// returning the byte offset after `']'`, or `None` to fall back to `regress`.
fn rewrite_char_class(
  pattern: &str,
  class_start: usize,
  has_u: bool,
  out: &mut String,
) -> Option<usize> {
  let bytes = pattern.as_bytes();
  let mut pos = class_start + 1;
  out.push('[');
  if bytes.get(pos) == Some(&b'^') {
    out.push('^');
    pos += 1;
  }
  // Unclosed `[` or JS empty (`[]`) / any-char (`[^]`) class.
  if pos >= bytes.len() || bytes[pos] == b']' {
    return None;
  }

  while pos < bytes.len() && bytes[pos] != b']' {
    // Rust `regex` treats `--`, `&&`, and `~~` inside `[...]` as set operators.
    if matches!(bytes[pos], b'&' | b'~' | b'-') && bytes.get(pos + 1) == Some(&bytes[pos]) {
      return None;
    }

    let atom_start = pos;
    let (shorthand, atom_end) = scan_class_atom(pattern, pos, has_u)?;

    if bytes.get(atom_end) == Some(&b'-') && bytes.get(atom_end + 1).is_some_and(|&b| b != b']') {
      if bytes[atom_start] == b'-'
        || bytes[atom_end + 1] == b'-'
        || (matches!(bytes[atom_end + 1], b'&' | b'~')
          && bytes.get(atom_end + 2) == Some(&bytes[atom_end + 1]))
      {
        return None;
      }
      let (rhs_shorthand, rhs_end) = scan_class_atom(pattern, atom_end + 1, has_u)?;
      if shorthand.is_some() || rhs_shorthand.is_some() {
        return None;
      }
      out.push_str(&pattern[atom_start..rhs_end]);
      pos = rhs_end;
    } else {
      match shorthand {
        Some(repl) => out.push_str(repl),
        None => out.push_str(&pattern[atom_start..atom_end]),
      }
      pos = atom_end;
    }
  }

  if pos >= bytes.len() {
    return None;
  }
  out.push(']');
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
      // Named captures and non-capturing groups stay fast; inline modifiers fall back
      (r"(?<id>\b\w+\b)", "", false, &["éfoo!"], &["é!"]),
      (r"(?:a|\b\d+)", "", false, &["é12"], &["١٢"]),
      (r"(?-i:\w+)", "iu", true, &["abc"], &["é", "\u{017f}"]),
      (r"(?i:\w)", "u", true, &["\u{017f}", "\u{212a}"], &["é"]),
    ]);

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
      // Non-`u` `i`: `\w`, `\W`, `\b`, `\D` stay ASCII (no `ſ`/`K` folding)
      (r"\w", "i", false, &["a", "A", "_"], &["é", "\u{017f}", "\u{212a}"]),
      (r"\W", "i", false, &["é", "\u{017f}", "\u{212a}"], &["a", "A", "s", "k"]),
      ("\\b\u{017f}", "i", false, &["a\u{017f}"], &["\u{017f}a"]),
      (r"[\W]", "i", false, &["é"], &["a", "s", "k"]),
      (r"\D", "i", false, &["١", "a"], &["5"]),
      // `u` alone stays ASCII on the fast engine
      (r"\w", "u", false, &["a"], &["é", "\u{017f}", "\u{212a}"]),
      // `iu`: plain patterns, `\d`, `\w`, `\W`, and `[\W]` stay fast; `\b`/`\B` fall back
      ("style", "iu", false, &["STYLE", "\u{017f}tyle"], &[]),
      (r"\d+", "iu", false, &["123"], &["١٢٣"]),
      (r"\w", "iu", false, &["a", "\u{017f}", "\u{212a}"], &["é"]),
      (r"\W", "iu", false, &["é"], &["a", "s", "k", "\u{017f}", "\u{212a}"]),
      (r"[\w]", "iu", false, &["a", "\u{017f}", "\u{212a}"], &["é"]),
      (r"[\W_]", "iu", false, &["_", "é"], &["a", "s", "k", "\u{017f}", "\u{212a}"]),
      (r"^[^\W_]+$", "iu", false, &["desk", "\u{017f}", "\u{212a}"], &["_", "é"]),
      ("\\b\u{017f}", "iu", true, &["\u{017f}a"], &["a\u{017f}"]),
      ("\\b\u{212a}", "iu", true, &["\u{212a}a"], &["a\u{212a}"]),
      ("\\B\u{017f}", "iu", true, &["a\u{017f}"], &[" \u{017f}"]),
      // Unicode `\s` is preserved
      (r"\s", "", false, &["\u{00a0}", "\u{2003}"], &[]),
    ]);

    // Captures & replacements preserve ASCII shorthand semantics.
    let reg = HybridRegex::with_flags(r"\b(\w+)-(\d+)\b", "i").unwrap();
    assert!(!reg.uses_ecma());
    assert_eq!(reg.replace("éfoo-42!", "$2:$1"), "é42:foo!");
    assert_eq!(reg.replace("é-١٢", "$2:$1"), "é-١٢");
  }
}
