use std::{
  path::Path,
  sync::{Mutex, PoisonError},
  time::SystemTime,
};

use arcstr::ArcStr;
use rolldown_common::WatcherChangeKind;
use rolldown_fs::{OsFileSystem, OxcResolverFileSystem as _};
use rolldown_utils::{
  dashmap::FxDashMap,
  rayon::{IntoParallelIterator, ParallelIterator},
};

/// The files a build watches, which `watch()`, the dev engine and `bundle.watchFiles` read.
///
/// The file of a module whose code a `load` hook returned is watched only if the path is a file.
/// That check runs when the files are read, so a build whose watch files nothing reads makes no
/// file system call for it.
///
/// With stamps (the dev engine), each path also keeps its size and modification time from before
/// the build read it: a module task takes the stamp of its file first (`stamp`), and other paths
/// are stamped when they are added. The watcher starts to watch a path only after the build, so
/// it does not see an edit made in between; `change_since_added` finds it. With stamps,
/// `insert_if_file` checks the path when it is added, not when the files are read.
/// See internal-docs/watch-mode/implementation.md ("Edits between the read and the watch").
#[derive(Debug)]
pub struct WatchFiles {
  /// The stamp is `None` without stamps, and for a path that is not a file or a missing path.
  files: FxDashMap<ArcStr, Option<FileStamp>>,
  /// Paths added by `insert_if_file` that `files` has not checked yet.
  unchecked: Mutex<Vec<ArcStr>>,
  fs: OsFileSystem,
  stamps: bool,
}

/// A file's size and modification time, or that the path is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStamp {
  Missing,
  File { len: u64, modified: Option<SystemTime> },
}

impl FileStamp {
  /// `None` for a path that exists but is not a file, such as a directory.
  fn of(path: &str) -> Option<Self> {
    match std::fs::metadata(path) {
      Ok(metadata) if metadata.is_file() => {
        Some(Self::File { len: metadata.len(), modified: metadata.modified().ok() })
      }
      Ok(_) => None,
      Err(_) => Some(Self::Missing),
    }
  }
}

impl Default for WatchFiles {
  fn default() -> Self {
    Self::new(OsFileSystem::new(false))
  }
}

impl WatchFiles {
  pub fn new(fs: OsFileSystem) -> Self {
    Self { files: FxDashMap::default(), unchecked: Mutex::default(), fs, stamps: false }
  }

  /// A list that stamps each path when it is added. See `change_since_added`.
  pub fn with_stamps(fs: OsFileSystem) -> Self {
    Self { stamps: true, ..Self::new(fs) }
  }

  /// The stamp of the path now, to pass to `insert_with_stamp` after the path is read. `None`
  /// without stamps, and for a path that is not a file or a missing path.
  pub fn stamp(&self, path: &str) -> Option<FileStamp> {
    if self.stamps { FileStamp::of(path) } else { None }
  }

  /// Like `insert`, with a stamp taken before the path was read.
  pub fn insert_with_stamp(&self, path: ArcStr, stamp: FileStamp) {
    if !self.files.contains_key(&path) {
      self.files.entry(path).or_insert(Some(stamp));
    }
  }

  pub fn insert(&self, path: ArcStr) {
    // The first stamp is kept: it is the oldest, so a change since any read of the file shows.
    if self.files.contains_key(&path) {
      return;
    }
    let stamp = if self.stamps { FileStamp::of(&path) } else { None };
    self.files.entry(path).or_insert(stamp);
  }

  /// Watches the path if it is a file when the watch files are read.
  pub fn insert_if_file(&self, path: ArcStr) {
    if self.stamps {
      if !self.files.contains_key(&path)
        && let Some(stamp @ FileStamp::File { .. }) = FileStamp::of(&path)
      {
        self.files.entry(path).or_insert(Some(stamp));
      }
      return;
    }
    self.unchecked.lock().unwrap_or_else(PoisonError::into_inner).push(path);
  }

  /// Whether the path is watched. A path that `insert_if_file` added counts only after `files`
  /// checked it.
  pub fn contains(&self, path: &str) -> bool {
    self.files.contains_key(path)
  }

  /// How the file changed since the build added it, or `None` if it did not change or the path
  /// has no stamp. Two writes of the same size within one tick of the file system clock look
  /// like no change.
  pub fn change_since_added(&self, path: &str) -> Option<WatcherChangeKind> {
    let added = (*self.files.get(path)?)?;
    match (added, FileStamp::of(path)?) {
      (FileStamp::File { .. }, FileStamp::Missing) => Some(WatcherChangeKind::Delete),
      (FileStamp::Missing, FileStamp::File { .. }) => Some(WatcherChangeKind::Create),
      (added, now) if added != now => Some(WatcherChangeKind::Update),
      _ => None,
    }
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
      if !self.files.contains_key(&path)
        && matches!(self.fs.metadata(Path::new(path.as_str())), Ok(m) if m.is_file())
      {
        self.files.insert(path, None);
      }
    });
    self.files.iter().map(|file| file.key().clone()).collect()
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

  #[test]
  fn stamps_show_changes_since_the_path_was_added() {
    let dir =
      std::env::temp_dir().join(format!("rolldown-watch-files-stamps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| ArcStr::from(dir.join(name).to_string_lossy().as_ref());
    for name in ["same.js", "edited.js", "deleted.js", "loaded.js"] {
      std::fs::write(dir.join(name), "0").unwrap();
    }
    let watch_files = WatchFiles::with_stamps(OsFileSystem::new(false));
    for name in ["same.js", "edited.js", "deleted.js", "created.js"] {
      watch_files.insert(path(name));
    }
    watch_files.insert_if_file(path("loaded.js"));
    watch_files.insert_if_file(path("missing.js"));
    // Checked when added, not when the files are read.
    assert!(watch_files.contains(&path("loaded.js")));
    assert!(!watch_files.contains(&path("missing.js")));

    std::fs::write(dir.join("edited.js"), "edited").unwrap();
    std::fs::write(dir.join("loaded.js"), "edited").unwrap();
    std::fs::remove_file(dir.join("deleted.js")).unwrap();
    std::fs::write(dir.join("created.js"), "0").unwrap();

    let changes = ["same.js", "edited.js", "loaded.js", "deleted.js", "created.js", "unknown.js"]
      .map(|name| watch_files.change_since_added(&path(name)));
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
      changes,
      [
        None,
        Some(WatcherChangeKind::Update),
        Some(WatcherChangeKind::Update),
        Some(WatcherChangeKind::Delete),
        Some(WatcherChangeKind::Create),
        None,
      ]
    );
  }

  #[test]
  fn without_stamps_no_change_is_found() {
    let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let watch_files = WatchFiles::default();
    watch_files.insert(manifest.into());
    assert!(watch_files.contains(manifest));
    assert_eq!(watch_files.change_since_added(manifest), None);
  }
}
