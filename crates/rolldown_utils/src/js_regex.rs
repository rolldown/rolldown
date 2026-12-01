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
  #[inline(never)]
  pub fn new(pattern: &str) -> anyhow::Result<Self> {
    let regex_pattern = Self::get_regex_pattern(pattern, "");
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
    if let Some(engine_flags) = flags_for_regex_crate(flags) {
      let regex_pattern = Self::get_regex_pattern(pattern, &engine_flags);
      if let Ok(reg) = regex::Regex::new(&regex_pattern) {
        return Ok(Self::from_optimized(reg));
      }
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

  /// Literals one of which starts every match, or `None` when they cannot be listed (the
  /// ECMAScript fallback, a match that can be empty, or too many alternatives). Used to prove
  /// that a pattern cannot match text before the text exists.
  pub fn prefix_literals(&self) -> Option<Vec<Vec<u8>>> {
    use regex_syntax::hir::literal::{ExtractKind, Extractor};
    let HybridRegexInner::Optimized(regex) = &self.0 else { return None };
    let hir = regex_syntax::ParserBuilder::new().build().parse(regex.as_str()).ok()?;
    let mut extractor = Extractor::new();
    extractor.kind(ExtractKind::Prefix).limit_total(64);
    let seq = extractor.extract(&hir);
    let literals = seq.literals()?;
    (!literals.is_empty() && literals.iter().all(|literal| !literal.as_bytes().is_empty()))
      .then(|| literals.iter().map(|literal| literal.as_bytes().to_vec()).collect())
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

  fn get_regex_pattern(pattern: &str, flags: &str) -> String {
    // ECMAScript regex treats CRLF as a line break like LF
    // (e.g. `/a$/m.test("a\r\n")` and `/a$/m.test("a\n")` both returns `true`)
    // Also when `s` flag is not used, `.` does not match CRLF like LF does not.
    concat_string!("(?R", flags, ")", pattern)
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
    assert!(asset.matches("const u = new URL('./a.png', import.meta.url)"));
    assert!(asset.matches("new URL(`./a.png`, import.meta.url)"));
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
}
