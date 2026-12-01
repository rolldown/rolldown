use std::{
  ffi::OsStr,
  fmt,
  hash::{Hash, Hasher},
  io::{self, Read as _},
  path::{Path, PathBuf},
  sync::{Arc, Mutex, OnceLock, PoisonError, RwLock},
};

use oxc_resolver::{FileMetadata, FileSystem as OxcResolverFileSystem, FileSystemOs, ResolveError};

use crate::file_system::FileSystem;

const NUM_SHARDS: usize = 256;
const READDIR_STRIPES: usize = 2;

#[derive(Clone, Copy)]
enum DirEntryKind {
  File,
  Dir,
  Symlink,
  Unknown,
}

struct DirEntries {
  exact: Box<[(Box<OsStr>, DirEntryKind)]>,
  ascii_lower_hashes: Box<[u64]>,
}

#[derive(Clone)]
enum CachedDir {
  Entries(Arc<DirEntries>),
  NotFound,
  Fallback,
}

struct FastHasher(u64);

impl FastHasher {
  #[inline]
  const fn new() -> Self {
    Self(0xcbf2_9ce4_8422_2325)
  }
}

impl Hasher for FastHasher {
  #[inline]
  fn finish(&self) -> u64 {
    self.0
  }

  #[inline]
  fn write(&mut self, bytes: &[u8]) {
    let mut h = self.0;
    for &b in bytes {
      h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    self.0 = h;
  }
}

#[inline]
fn hash_path(path: &Path) -> u64 {
  let mut hasher = FastHasher::new();
  path.hash(&mut hasher);
  hasher.finish()
}

#[inline]
fn hash_ascii_lower(bytes: &[u8]) -> u64 {
  let mut h: u64 = 0xcbf2_9ce4_8422_2325;
  for &b in bytes {
    h = (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x0100_0000_01b3);
  }
  h
}

type DirShardEntry = (u64, Box<Path>, Arc<OnceLock<CachedDir>>);

#[inline]
#[expect(clippy::cast_possible_truncation)]
const fn hash_mask_index(h: u64, mask: usize) -> usize {
  (h as usize) & mask
}

struct ShardedDirCache {
  shards: Box<[RwLock<Vec<DirShardEntry>>]>,
  readdir_gates: [Mutex<()>; READDIR_STRIPES],
}

impl ShardedDirCache {
  fn new() -> Self {
    let shards =
      (0..NUM_SHARDS).map(|_| RwLock::new(Vec::new())).collect::<Vec<_>>().into_boxed_slice();
    Self { shards, readdir_gates: std::array::from_fn(|_| Mutex::new(())) }
  }

  fn clear(&self) {
    for shard in &self.shards {
      let mut guard = shard.write().unwrap_or_else(PoisonError::into_inner);
      if !guard.is_empty() {
        guard.clear();
      }
    }
  }

  fn take_all(&self) -> Vec<Vec<DirShardEntry>> {
    let mut out = Vec::new();
    for shard in &self.shards {
      let mut guard = shard.write().unwrap_or_else(PoisonError::into_inner);
      if !guard.is_empty() {
        out.push(std::mem::take(&mut *guard));
      }
    }
    out
  }

  fn invalidate_parent(&self, path: &Path) {
    let dir = path.parent().unwrap_or(path);
    let h = hash_path(dir);
    let idx = hash_mask_index(h, NUM_SHARDS - 1);
    {
      let mut guard = self.shards[idx].write().unwrap_or_else(PoisonError::into_inner);
      guard.retain(|(eh, ep, _)| !(*eh == h && ep.as_ref() == dir));
    }
    if path != dir {
      let h_self = hash_path(path);
      let idx_self = hash_mask_index(h_self, NUM_SHARDS - 1);
      let mut guard_self = self.shards[idx_self].write().unwrap_or_else(PoisonError::into_inner);
      guard_self.retain(|(eh, ep, _)| !(*eh == h_self && ep.as_ref() == path));
    }
  }

  fn peek_cached(&self, dir: &Path) -> Option<CachedDir> {
    let h = hash_path(dir);
    let idx = hash_mask_index(h, NUM_SHARDS - 1);
    let guard = self.shards[idx].read().unwrap_or_else(PoisonError::into_inner);
    for (eh, ep, cell) in guard.iter() {
      if *eh == h && ep.as_ref() == dir {
        return cell.get().cloned();
      }
    }
    None
  }

  fn ancestor_proves_missing_dir(&self, dir: &Path) -> bool {
    let mut cur = dir;
    for _ in 0..4 {
      let Some((ancestor, child_name)) = split_cacheable_path(cur) else {
        break;
      };
      match self.peek_cached(ancestor) {
        Some(CachedDir::NotFound) => return true,
        Some(CachedDir::Entries(entries)) => {
          if let Ok(pos) = entries.exact.binary_search_by(|(k, _)| k.as_ref().cmp(child_name)) {
            return match entries.exact[pos].1 {
              DirEntryKind::File => true,
              DirEntryKind::Dir | DirEntryKind::Symlink | DirEntryKind::Unknown => false,
            };
          }
          if let Some(s) = child_name.to_str()
            && s.is_ascii()
            && entries.ascii_lower_hashes.binary_search(&hash_ascii_lower(s.as_bytes())).is_err()
          {
            return true;
          }
          return false;
        }
        Some(CachedDir::Fallback) => return false,
        None => cur = ancestor,
      }
    }
    false
  }

  fn get_or_load(&self, parent: &Path) -> CachedDir {
    let h = hash_path(parent);
    let idx = hash_mask_index(h, NUM_SHARDS - 1);
    {
      let guard = self.shards[idx].read().unwrap_or_else(PoisonError::into_inner);
      for (eh, ep, cell) in guard.iter() {
        if *eh == h
          && ep.as_ref() == parent
          && let Some(state) = cell.get()
        {
          return state.clone();
        }
      }
    }

    if self.ancestor_proves_missing_dir(parent) {
      let cell = Arc::new(OnceLock::from(CachedDir::NotFound));
      let mut guard = self.shards[idx].write().unwrap_or_else(PoisonError::into_inner);
      if !guard.iter().any(|(eh, ep, _)| *eh == h && ep.as_ref() == parent) {
        guard.push((h, parent.into(), cell));
      }
      return CachedDir::NotFound;
    }

    let cell = {
      let mut guard = self.shards[idx].write().unwrap_or_else(PoisonError::into_inner);
      if let Some((_, _, existing)) =
        guard.iter().find(|(eh, ep, _)| *eh == h && ep.as_ref() == parent)
      {
        Arc::clone(existing)
      } else {
        let new_cell = Arc::new(OnceLock::new());
        guard.push((h, parent.into(), Arc::clone(&new_cell)));
        new_cell
      }
    };

    cell
      .get_or_init(|| {
        let _gate = self.readdir_gates[hash_mask_index(h, READDIR_STRIPES - 1)]
          .lock()
          .unwrap_or_else(PoisonError::into_inner);
        read_dir_into_cache(parent)
      })
      .clone()
  }
}

fn read_bytes_fast(path: &Path) -> io::Result<Vec<u8>> {
  let mut file = std::fs::File::open(path)?;
  let mut stack_buf = [0u8; 16384];
  let n = file.read(&mut stack_buf)?;
  if n < stack_buf.len() {
    drop(file);
    return Ok(stack_buf[..n].to_vec());
  }
  let extra = file
    .metadata()
    .map_or(16384, |m| usize::try_from(m.len()).unwrap_or(0).saturating_sub(n).saturating_add(1));
  let mut out = Vec::with_capacity(n + extra);
  out.extend_from_slice(&stack_buf);
  file.read_to_end(&mut out)?;
  Ok(out)
}

fn read_to_string_fast(path: &Path) -> io::Result<String> {
  let mut file = std::fs::File::open(path)?;
  let mut stack_buf = [0u8; 16384];
  let n = file.read(&mut stack_buf)?;
  if n < stack_buf.len() {
    drop(file);
    let s = std::str::from_utf8(&stack_buf[..n])
      .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    return Ok(s.to_owned());
  }
  let extra = file
    .metadata()
    .map_or(16384, |m| usize::try_from(m.len()).unwrap_or(0).saturating_sub(n).saturating_add(1));
  let mut out = Vec::with_capacity(n + extra);
  out.extend_from_slice(&stack_buf);
  file.read_to_end(&mut out)?;
  String::from_utf8(out).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn read_dir_into_cache(parent: &Path) -> CachedDir {
  let rd = match std::fs::read_dir(parent) {
    Ok(rd) => rd,
    Err(err) if err.kind() == io::ErrorKind::NotFound => return CachedDir::NotFound,
    Err(_) => return CachedDir::Fallback,
  };
  let mut exact = Vec::new();
  let mut lower_hashes = Vec::new();
  for entry_res in rd {
    let Ok(entry) = entry_res else {
      return CachedDir::Fallback;
    };
    let name = entry.file_name();
    #[expect(clippy::filetype_is_file)]
    let kind = match entry.file_type() {
      Ok(ft) if ft.is_file() => DirEntryKind::File,
      Ok(ft) if ft.is_dir() => DirEntryKind::Dir,
      Ok(ft) if ft.is_symlink() => DirEntryKind::Symlink,
      _ => DirEntryKind::Unknown,
    };
    if let Some(s) = name.to_str()
      && s.is_ascii()
    {
      lower_hashes.push(hash_ascii_lower(s.as_bytes()));
    }
    exact.push((name.into_boxed_os_str(), kind));
  }
  exact.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
  lower_hashes.sort_unstable();
  lower_hashes.dedup();
  CachedDir::Entries(Arc::new(DirEntries {
    exact: exact.into_boxed_slice(),
    ascii_lower_hashes: lower_hashes.into_boxed_slice(),
  }))
}

#[inline]
fn split_cacheable_path(path: &Path) -> Option<(&Path, &OsStr)> {
  let bytes = path.as_os_str().as_encoded_bytes();
  if bytes.is_empty()
    || matches!(bytes.last(), Some(b'/' | b'\\'))
    || bytes.ends_with(b"/.")
    || bytes.ends_with(b"/..")
    || bytes.ends_with(b"\\.")
    || bytes.ends_with(b"\\..")
  {
    return None;
  }
  let name = path.file_name()?;
  let parent = path.parent()?;
  if parent.as_os_str().is_empty() {
    return None;
  }
  Some((parent, name))
}

/// Operating System
#[derive(Clone)]
pub struct OsFileSystem {
  inner: Arc<FileSystemOs>,
  dir_cache: Option<Arc<ShardedDirCache>>,
}

impl fmt::Debug for OsFileSystem {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "OsFileSystem")
  }
}

impl FileSystem for OsFileSystem {
  fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
    let res = std::fs::remove_dir_all(path);
    if let Some(cache) = &self.dir_cache {
      cache.clear();
    }
    res
  }

  fn create_dir_all(&self, path: &Path) -> io::Result<()> {
    let res = std::fs::create_dir_all(path);
    if let Some(cache) = &self.dir_cache {
      cache.clear();
    }
    res
  }

  fn write(&self, path: &Path, content: &[u8]) -> io::Result<()> {
    let res = std::fs::write(path, content);
    if let Some(cache) = &self.dir_cache {
      cache.invalidate_parent(path);
    }
    res
  }

  fn exists(&self, path: &Path) -> bool {
    if self.dir_cache.is_some() {
      return self.metadata(path).is_ok();
    }
    path.exists()
  }

  fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = std::fs::read_dir(path)?;
    let mut paths = Vec::new();
    for entry in entries {
      let entry = entry?;
      paths.push(entry.path());
    }
    Ok(paths)
  }

  fn remove_file(&self, path: &Path) -> io::Result<()> {
    let res = std::fs::remove_file(path);
    if let Some(cache) = &self.dir_cache {
      cache.invalidate_parent(path);
    }
    res
  }

  fn clear_dir_cache(&self) {
    if let Some(cache) = &self.dir_cache {
      cache.clear();
    }
  }

  fn take_dir_cache_for_drop(&self) -> Option<Box<dyn std::any::Any + Send>> {
    let cache = self.dir_cache.as_ref()?;
    let taken = cache.take_all();
    (!taken.is_empty()).then(|| Box::new(taken) as Box<dyn std::any::Any + Send>)
  }
}

impl OxcResolverFileSystem for OsFileSystem {
  fn new(yarn_pnp: bool) -> Self {
    Self {
      inner: Arc::new(FileSystemOs::new(yarn_pnp)),
      dir_cache: (!yarn_pnp).then(|| Arc::new(ShardedDirCache::new())),
    }
  }

  fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
    if self.dir_cache.is_some() {
      return read_bytes_fast(path);
    }
    self.inner.read(path)
  }

  fn read_to_string(&self, path: &Path) -> io::Result<String> {
    if self.dir_cache.is_some() {
      return read_to_string_fast(path);
    }
    self.inner.read_to_string(path)
  }

  fn metadata(&self, path: &Path) -> io::Result<FileMetadata> {
    if self.dir_cache.is_some() && path == Path::new("/") {
      return Ok(FileMetadata::new(false, true, false));
    }
    if let Some(cache) = &self.dir_cache
      && let Some((parent, name)) = split_cacheable_path(path)
    {
      match cache.get_or_load(parent) {
        CachedDir::NotFound => return Err(io::Error::from(io::ErrorKind::NotFound)),
        CachedDir::Fallback => {}
        CachedDir::Entries(entries) => {
          if let Ok(pos) = entries.exact.binary_search_by(|(k, _)| k.as_ref().cmp(name)) {
            match entries.exact[pos].1 {
              DirEntryKind::File => return Ok(FileMetadata::new(true, false, false)),
              DirEntryKind::Dir => return Ok(FileMetadata::new(false, true, false)),
              DirEntryKind::Symlink | DirEntryKind::Unknown => {}
            }
          } else if let Some(s) = name.to_str()
            && s.is_ascii()
            && entries.ascii_lower_hashes.binary_search(&hash_ascii_lower(s.as_bytes())).is_err()
          {
            return Err(io::Error::from(io::ErrorKind::NotFound));
          }
        }
      }
    }
    self.inner.metadata(path)
  }

  fn symlink_metadata(&self, path: &Path) -> io::Result<FileMetadata> {
    if self.dir_cache.is_some() && path == Path::new("/") {
      return Ok(FileMetadata::new(false, true, false));
    }
    if let Some(cache) = &self.dir_cache
      && let Some((parent, name)) = split_cacheable_path(path)
    {
      match cache.get_or_load(parent) {
        CachedDir::NotFound => return Err(io::Error::from(io::ErrorKind::NotFound)),
        CachedDir::Fallback => {}
        CachedDir::Entries(entries) => {
          if let Ok(pos) = entries.exact.binary_search_by(|(k, _)| k.as_ref().cmp(name)) {
            match entries.exact[pos].1 {
              DirEntryKind::File => return Ok(FileMetadata::new(true, false, false)),
              DirEntryKind::Dir => return Ok(FileMetadata::new(false, true, false)),
              DirEntryKind::Symlink => return Ok(FileMetadata::new(false, false, true)),
              DirEntryKind::Unknown => {}
            }
          } else if let Some(s) = name.to_str()
            && s.is_ascii()
            && entries.ascii_lower_hashes.binary_search(&hash_ascii_lower(s.as_bytes())).is_err()
          {
            return Err(io::Error::from(io::ErrorKind::NotFound));
          }
        }
      }
    }
    self.inner.symlink_metadata(path)
  }

  fn read_link(&self, path: &Path) -> Result<PathBuf, ResolveError> {
    self.inner.read_link(path)
  }

  fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
    self.inner.canonicalize(path)
  }
}
