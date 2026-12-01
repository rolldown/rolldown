use std::{
  io,
  path::{Path, PathBuf},
  time::SystemTime,
};

use oxc_resolver::FileSystem as OxcResolverFileSystem;

pub trait FileSystem: Send + Sync + OxcResolverFileSystem {
  /// # Errors
  ///
  /// * See [std::fs::remove_dir_all]
  fn remove_dir_all(&self, path: &Path) -> io::Result<()>;

  /// # Errors
  ///
  /// * See [std::fs::create_dir_all]
  fn create_dir_all(&self, path: &Path) -> io::Result<()>;

  /// # Errors
  ///
  /// * See [std::fs::write]
  fn write(&self, path: &Path, content: &[u8]) -> io::Result<()>;

  /// # Errors
  ///
  /// * See [std::path::Path::exists]
  fn exists(&self, path: &Path) -> bool;

  /// Returns a vector of absolute paths to the directory entries.
  ///
  /// Here we don't return [`std::fs::ReadDir`] because
  /// it's inside the [`std::fs`] module, which might incompatible
  /// with the in-memory mode.
  ///
  /// * See [std::fs::read_dir]
  fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>>;

  /// # Errors
  ///
  /// * See [std::fs::remove_file]
  fn remove_file(&self, path: &Path) -> io::Result<()>;

  /// A stat of the file or directory at `path`, to tell later whether it changed. `Ok(None)`
  /// when nothing is at the path.
  ///
  /// # Errors
  ///
  /// * See [std::fs::metadata]
  fn stamp(&self, path: &Path) -> io::Result<Option<FileStamp>>;
}

/// What a stat of a file gives. Two equal stamps of one path mean that the file did not change
/// between them, as far as the platform can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
  pub modified: Option<SystemTime>,
  /// The time of the last change to the file or to its metadata (`ctime` on Unix). Programs
  /// cannot set it back, so it shows a write that keeps the old `modified`. `None` where std does
  /// not give it, as on Windows and on WASI.
  pub changed: Option<SystemTime>,
  pub len: u64,
  /// The inode on Unix, so that a file replaced by a rename is another file.
  pub inode: Option<u64>,
}
