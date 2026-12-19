//! Relocates paths rooted under `cwd` into a `cwd`-independent portable form for the persistent
//! scan cache.

use std::{
  borrow::Cow,
  path::{Path, PathBuf},
};

/// A string classified relative to `cwd` for portable hashing and serialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortablePath<'a> {
  /// Not under `cwd` (or relocation is disabled).
  Raw(&'a str),
  /// Under `real_cwd` (or `cwd` when not symlinked), using native separators.
  /// `suffix` is empty or begins with a path separator.
  CwdNative(&'a str),
  /// Forward-slash form of [`Self::CwdNative`] (on platforms with `\` native separators).
  CwdSlash(&'a str),
  /// Under the logical `cwd` when `real_cwd` differs (for example macOS `/var` -> `/private/var`).
  LogicalNative(&'a str),
  /// Forward-slash form of [`Self::LogicalNative`].
  LogicalSlash(&'a str),
}

/// Relocates paths inside `cwd` (and its canonicalized real path when `cwd` traverses a symlink)
/// so persistent scan cache keys, dependency lists, and saved results stay valid when a project is
/// moved or built from another worktree or CI checkout path.
///
/// Paths outside `cwd` stay raw. When `cwd` has no parent (such as `/`, `C:\`, or an empty path),
/// relocation is disabled so filesystem roots are never stripped.
#[derive(Debug, Clone)]
pub struct CachePathRelocator {
  logical_native: Option<String>,
  logical_slash: Option<String>,
  real_native: Option<String>,
  real_slash: Option<String>,
}

impl CachePathRelocator {
  pub fn new(cwd: &Path) -> Self {
    let logical_native = normalize_cwd_prefix(cwd);
    let logical_slash = logical_native.as_deref().and_then(to_slash_variant);
    let real_native = logical_native.as_deref().and_then(|logical| {
      let canonical = canonicalize_dir(cwd)?;
      let trimmed = normalize_cwd_prefix(&canonical)?;
      (trimmed != logical).then_some(trimmed)
    });
    let real_slash = real_native.as_deref().and_then(to_slash_variant);
    Self { logical_native, logical_slash, real_native, real_slash }
  }

  /// Whether relocation is active (false when `cwd` is empty or a filesystem root).
  pub fn is_enabled(&self) -> bool {
    self.logical_native.is_some()
  }

  /// Splits `value` into a portable representation relative to `cwd`.
  pub fn split<'a>(&self, value: &'a str) -> PortablePath<'a> {
    if let (Some(real), Some(logical)) =
      (self.real_native.as_deref(), self.logical_native.as_deref())
    {
      let match_real = || {
        if let Some(rest) = strip_prefix_with_boundary(value, real) {
          return Some(PortablePath::CwdNative(rest));
        }
        if let Some(real_slash) = self.real_slash.as_deref()
          && let Some(rest) = strip_prefix_with_boundary(value, real_slash)
        {
          return Some(PortablePath::CwdSlash(rest));
        }
        None
      };
      let match_logical = || {
        if let Some(rest) = strip_prefix_with_boundary(value, logical) {
          return Some(PortablePath::LogicalNative(rest));
        }
        if let Some(logical_slash) = self.logical_slash.as_deref()
          && let Some(rest) = strip_prefix_with_boundary(value, logical_slash)
        {
          return Some(PortablePath::LogicalSlash(rest));
        }
        None
      };
      // Check the longer prefix first when one is a prefix of the other (e.g. symlink inside real).
      if logical.len() > real.len() {
        if let Some(p) = match_logical().or_else(match_real) {
          return p;
        }
      } else if let Some(p) = match_real().or_else(match_logical) {
        return p;
      }
      return PortablePath::Raw(value);
    }

    if let Some(logical) = self.logical_native.as_deref() {
      if let Some(rest) = strip_prefix_with_boundary(value, logical) {
        return PortablePath::CwdNative(rest);
      }
      if let Some(logical_slash) = self.logical_slash.as_deref()
        && let Some(rest) = strip_prefix_with_boundary(value, logical_slash)
      {
        return PortablePath::CwdSlash(rest);
      }
    }

    PortablePath::Raw(value)
  }

  /// Restores a [`PortablePath`] back into a path rooted at this relocator's `cwd`.
  pub fn join<'a>(&self, portable: PortablePath<'a>) -> Cow<'a, str> {
    let (prefix, suffix) = match portable {
      PortablePath::Raw(raw) => return Cow::Borrowed(raw),
      PortablePath::CwdNative(suffix) => {
        (self.real_native.as_deref().or(self.logical_native.as_deref()), suffix)
      }
      PortablePath::CwdSlash(suffix) => (
        self
          .real_slash
          .as_deref()
          .or(self.logical_slash.as_deref())
          .or(self.real_native.as_deref())
          .or(self.logical_native.as_deref()),
        suffix,
      ),
      PortablePath::LogicalNative(suffix) => (self.logical_native.as_deref(), suffix),
      PortablePath::LogicalSlash(suffix) => {
        (self.logical_slash.as_deref().or(self.logical_native.as_deref()), suffix)
      }
    };
    match prefix {
      Some(prefix) => {
        let mut out = String::with_capacity(prefix.len() + suffix.len());
        out.push_str(prefix);
        out.push_str(suffix);
        Cow::Owned(out)
      }
      None => Cow::Borrowed(suffix),
    }
  }

  /// Encodes `value` into a bijective portable string suitable for storage in string-typed fields
  /// such as `CacheStore` dependency lists or sourcemap entries.
  pub fn to_portable_str<'a>(&self, value: &'a str) -> Cow<'a, str> {
    match self.split(value) {
      PortablePath::CwdNative(suffix) => Cow::Owned(format!("\0n{suffix}")),
      PortablePath::CwdSlash(suffix) => Cow::Owned(format!("\0s{suffix}")),
      PortablePath::LogicalNative(suffix) => Cow::Owned(format!("\0l{suffix}")),
      PortablePath::LogicalSlash(suffix) => Cow::Owned(format!("\0f{suffix}")),
      PortablePath::Raw(raw) if raw.starts_with('\0') => Cow::Owned(format!("\0r{raw}")),
      PortablePath::Raw(raw) => Cow::Borrowed(raw),
    }
  }

  /// Inverse of [`Self::to_portable_str`], restoring a stored portable string for this `cwd`.
  pub fn from_portable_str<'a>(&self, value: &'a str) -> Cow<'a, str> {
    if let Some(suffix) = value.strip_prefix("\0n") {
      return self.join(PortablePath::CwdNative(suffix));
    }
    if let Some(suffix) = value.strip_prefix("\0s") {
      return self.join(PortablePath::CwdSlash(suffix));
    }
    if let Some(suffix) = value.strip_prefix("\0l") {
      return self.join(PortablePath::LogicalNative(suffix));
    }
    if let Some(suffix) = value.strip_prefix("\0f") {
      return self.join(PortablePath::LogicalSlash(suffix));
    }
    if let Some(raw) = value.strip_prefix("\0r") {
      return Cow::Borrowed(raw);
    }
    Cow::Borrowed(value)
  }

  /// Feeds `value` in its portable form into `update` so equivalent paths across different `cwd`s
  /// produce identical digests without colliding with raw paths outside `cwd` or collapsing
  /// distinct logical and physical paths under a symlinked `cwd`.
  pub fn hash_path_str(&self, value: &str, mut update: impl FnMut(&[u8])) {
    match self.split(value) {
      PortablePath::Raw(raw) => {
        update(&[0]);
        hash_len_prefixed(&mut update, raw.as_bytes());
      }
      PortablePath::CwdNative(suffix) => {
        update(&[1]);
        hash_len_prefixed(&mut update, suffix.as_bytes());
      }
      PortablePath::CwdSlash(suffix) => {
        update(&[2]);
        hash_len_prefixed(&mut update, suffix.as_bytes());
      }
      PortablePath::LogicalNative(suffix) => {
        update(&[3]);
        hash_len_prefixed(&mut update, suffix.as_bytes());
      }
      PortablePath::LogicalSlash(suffix) => {
        update(&[4]);
        hash_len_prefixed(&mut update, suffix.as_bytes());
      }
    }
  }

  /// True when `value` is an absolute filesystem path that falls outside `cwd`.
  pub fn is_outside_cwd_abs(&self, value: &str) -> bool {
    self.is_enabled()
      && Path::new(value).is_absolute()
      && matches!(self.split(value), PortablePath::Raw(_))
  }

  /// All distinct `cwd` prefix forms (logical, canonicalized, and forward-slash variants) tracked
  /// by this relocator.
  pub fn all_prefixes(&self) -> Vec<&str> {
    [
      self.logical_native.as_deref(),
      self.logical_slash.as_deref(),
      self.real_native.as_deref(),
      self.real_slash.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect()
  }
}

fn hash_len_prefixed(update: &mut impl FnMut(&[u8]), bytes: &[u8]) {
  update(&(bytes.len() as u64).to_le_bytes());
  update(bytes);
}

fn normalize_cwd_prefix(cwd: &Path) -> Option<String> {
  cwd.parent()?;
  let raw = cwd.to_str()?;
  let trimmed = raw.trim_end_matches(['/', '\\']);
  if trimmed.is_empty() || Path::new(trimmed).parent().is_none() {
    return None;
  }
  Some(trimmed.to_owned())
}

fn to_slash_variant(native: &str) -> Option<String> {
  native.contains('\\').then(|| native.replace('\\', "/"))
}

fn strip_prefix_with_boundary<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
  let rest = value.strip_prefix(prefix)?;
  if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') { Some(rest) } else { None }
}

fn canonicalize_dir(path: &Path) -> Option<PathBuf> {
  let canonical = std::fs::canonicalize(path).ok()?;
  #[cfg(windows)]
  {
    let s = canonical.to_str()?;
    if let Some(rest) = s.strip_prefix(r"\\?\")
      && !rest.starts_with("UNC\\")
    {
      return Some(PathBuf::from(rest));
    }
  }
  Some(canonical)
}

#[cfg(test)]
mod tests {
  use std::path::Path;

  use xxhash_rust::xxh3::Xxh3;

  use super::{CachePathRelocator, PortablePath};

  #[test]
  fn root_and_empty_cwd_disable_relocation() {
    assert!(!CachePathRelocator::new(Path::new("")).is_enabled());
    assert!(!CachePathRelocator::new(Path::new("/")).is_enabled());
  }

  #[test]
  fn respects_directory_boundaries() {
    let a = CachePathRelocator::new(Path::new("/tmp/worktree-a"));
    let b = CachePathRelocator::new(Path::new("/tmp/worktree-b"));

    assert_eq!(a.split("/tmp/worktree-a"), PortablePath::CwdNative(""));
    assert_eq!(a.split("/tmp/worktree-a/src/a.js"), PortablePath::CwdNative("/src/a.js"));
    assert_eq!(a.split("/tmp/worktree-a/src/a.js?raw"), PortablePath::CwdNative("/src/a.js?raw"));
    // Sibling prefix must NOT match.
    assert_eq!(
      a.split("/tmp/worktree-ab/src/a.js"),
      PortablePath::Raw("/tmp/worktree-ab/src/a.js")
    );
    assert_eq!(a.split("/other/file.js"), PortablePath::Raw("/other/file.js"));

    let portable = a.to_portable_str("/tmp/worktree-a/src/a.js");
    assert_eq!(b.from_portable_str(&portable), "/tmp/worktree-b/src/a.js");
  }

  #[test]
  fn bijective_round_trip_including_nul_prefix() {
    let r = CachePathRelocator::new(Path::new("/tmp/proj"));
    for input in [
      "",
      "/tmp/proj",
      "/tmp/proj/src/a.js",
      "/tmp/proj2/src/a.js",
      "/other/file.js",
      "\0virtual:module",
      "\0n/tricky",
    ] {
      let encoded = r.to_portable_str(input);
      assert_eq!(r.from_portable_str(&encoded), input);
    }
  }

  #[test]
  fn equivalent_paths_across_cwds_hash_identically() {
    let a = CachePathRelocator::new(Path::new("/tmp/worktree-a"));
    let b = CachePathRelocator::new(Path::new("/tmp/worktree-b/nested"));

    let digest = |r: &CachePathRelocator, s: &str| {
      let mut h = Xxh3::new();
      r.hash_path_str(s, |bytes| h.update(bytes));
      h.digest128()
    };

    assert_eq!(
      digest(&a, "/tmp/worktree-a/src/main.js"),
      digest(&b, "/tmp/worktree-b/nested/src/main.js")
    );
    // Cwd-relative path never collides with a raw string of the same suffix.
    assert_ne!(digest(&a, "/tmp/worktree-a/src/main.js"), digest(&a, "/src/main.js"));
  }

  #[cfg(unix)]
  #[test]
  fn symlinked_cwd_hashes_logical_and_physical_paths_distinctly() {
    let tmp =
      std::env::temp_dir().join(format!("rolldown-relocator-symlink-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let real = tmp.join("real");
    let link = tmp.join("link");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let relocator = CachePathRelocator::new(&link);
    let real_canon = std::fs::canonicalize(&real).unwrap();
    let logical_file = format!("{}/a.js", link.display());
    let physical_file = format!("{}/a.js", real_canon.display());

    let digest = |s: &str| {
      let mut h = Xxh3::new();
      relocator.hash_path_str(s, |bytes| h.update(bytes));
      h.digest128()
    };

    assert_ne!(digest(&logical_file), digest(&physical_file));
    let _ = std::fs::remove_dir_all(&tmp);
  }
}
