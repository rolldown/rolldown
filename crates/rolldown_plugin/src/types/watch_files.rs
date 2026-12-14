use std::{
  path::Path,
  sync::{Mutex, PoisonError},
};

use arcstr::ArcStr;
use rolldown_fs::{OsFileSystem, OxcResolverFileSystem as _};
use rolldown_utils::{
  dashmap::FxDashSet,
  rayon::{IntoParallelIterator, ParallelIterator},
};

/// The files a build watches, which `watch()`, the dev engine and `bundle.watchFiles` read.
///
/// The file of a module whose code a `load` hook returned is watched only if the path is a file.
/// That check runs when the files are read, so a build whose watch files nothing reads makes no
/// file system call for it.
/// See internal-docs/watch-mode/implementation.md.
#[derive(Debug)]
pub struct WatchFiles {
  files: FxDashSet<ArcStr>,
  /// Paths added by `insert_if_file` that `files` has not checked yet.
  unchecked: Mutex<Vec<ArcStr>>,
  fs: OsFileSystem,
}

impl Default for WatchFiles {
  fn default() -> Self {
    Self::new(OsFileSystem::new(false))
  }
}

impl WatchFiles {
  pub fn new(fs: OsFileSystem) -> Self {
    Self { files: FxDashSet::default(), unchecked: Mutex::default(), fs }
  }

  pub fn insert(&self, path: ArcStr) {
    self.files.insert(path);
  }

  /// Watches the path if it is a file when the watch files are read.
  pub fn insert_if_file(&self, path: ArcStr) {
    self.unchecked.lock().unwrap_or_else(PoisonError::into_inner).push(path);
  }

  /// Whether the path is watched. A path that `insert_if_file` added counts only after `files`
  /// checked it.
  pub fn contains(&self, path: &str) -> bool {
    self.files.contains(path)
  }

  pub fn is_empty(&self) -> bool {
    self.files.is_empty()
      && self.unchecked.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
  }

  pub fn clear(&self) {
    self.files.clear();
    self.unchecked.lock().unwrap_or_else(PoisonError::into_inner).clear();
  }

  /// The watched files, after checking the paths added by `insert_if_file`.
  pub fn files(&self) -> Vec<ArcStr> {
    // Held until the files are collected, so a concurrent read waits for the check.
    let mut unchecked = self.unchecked.lock().unwrap_or_else(PoisonError::into_inner);
    // In parallel, as the module tasks did when they checked during the scan: one thread checking
    // thousands of paths made a watch rebuild slower.
    std::mem::take(&mut *unchecked).into_par_iter().for_each(|path| {
      if !self.files.contains(&path)
        && matches!(self.fs.metadata(Path::new(path.as_str())), Ok(m) if m.is_file())
      {
        self.files.insert(path);
      }
    });
    self.files.iter().map(|file| file.clone()).collect()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn checks_unchecked_paths_when_read() {
    let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let missing = concat!(env!("CARGO_MANIFEST_DIR"), "/no-such-file.js");
    let dir = env!("CARGO_MANIFEST_DIR");
    let watch_files = WatchFiles::default();
    watch_files.insert("/kept/without/check.js".into());
    for path in [manifest, missing, dir] {
      watch_files.insert_if_file(path.into());
    }
    assert!(!watch_files.contains(manifest));

    let mut files = watch_files.files();
    files.sort();
    let mut expected = vec![ArcStr::from("/kept/without/check.js"), ArcStr::from(manifest)];
    expected.sort();
    assert_eq!(files, expected);
    assert!(watch_files.contains(manifest));

    watch_files.clear();
    assert!(watch_files.is_empty());
  }
}
