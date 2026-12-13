//! The persistent scan cache: saves the result of the scan hooks of each module to disk and
//! reuses it after a restart. See `internal-docs/persistent-cache/implementation.md`.

mod binary_identity;
mod codec;
pub mod saved_result;

use std::{
  borrow::Cow,
  path::{Path, PathBuf},
  sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
  },
  time::{Duration, SystemTime, UNIX_EPOCH},
};

use arcstr::ArcStr;
use rayon::iter::{IntoParallelIterator as _, ParallelIterator as _};
use rolldown_cache_store::{CacheReader, CacheStore, Key, StoreOptions};
use rolldown_common::{
  Log, LogLevel, ModuleId, NormalizedBundlerOptions, SharedNormalizedBundlerOptions,
  bundler_options::CachePathRelocator,
};
use rolldown_fs::{FileStat, FileSystem};
use rolldown_plugin::TransformDependencyObserver;
use rolldown_utils::{
  dashmap::{FxDashMap, FxDashSet},
  pattern_filter::{StringOrRegex, StringOrRegexMatchKind, normalize_path},
};
use rustc_hash::FxHashMap;
use sugar_path::SugarPath as _;
use xxhash_rust::xxh3::Xxh3Default;

use self::saved_result::SavedResult;

/// An input of every module key. See `hash_rolldown_identity`.
const ROLLDOWN_VERSION: &str = env!("CARGO_PKG_VERSION");

pub type SharedPersistentScanCache = Arc<PersistentScanCache>;

/// Precompiled substring matchers for detecting literal occurrences of `cwd` (in logical,
/// canonicalized, forward-slash, or JSON-escaped forms) inside encoded saved results.
struct CwdMatcher {
  finders: Vec<memchr::memmem::Finder<'static>>,
}

impl std::fmt::Debug for CwdMatcher {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("CwdMatcher").field("patterns", &self.finders.len()).finish()
  }
}

impl CwdMatcher {
  fn new(relocator: &CachePathRelocator) -> Self {
    let mut patterns: Vec<Vec<u8>> = Vec::new();
    for prefix in relocator.all_prefixes() {
      let bytes = prefix.as_bytes().to_vec();
      if !patterns.contains(&bytes) {
        patterns.push(bytes);
      }
      if prefix.contains('\\') {
        let escaped = prefix.replace('\\', r"\\").into_bytes();
        if !patterns.contains(&escaped) {
          patterns.push(escaped);
        }
      }
    }
    let finders = patterns
      .into_iter()
      .map(|pattern| memchr::memmem::Finder::new(&pattern).into_owned())
      .collect();
    Self { finders }
  }

  fn contains_cwd(&self, haystack: &[u8]) -> bool {
    self.finders.iter().any(|finder| finder.find(haystack).is_some())
  }
}

/// Lives as long as the `BundleFactory`, so watch mode and the dev engine keep one store open
/// across rebuilds.
#[derive(Debug)]
pub struct PersistentScanCache {
  store: Arc<CacheStore>,
  /// Hash of the cache key, the options hash and the plugin names.
  key1_prefix: u128,
  build_dependencies: Vec<PathBuf>,
  /// Empty when the option is not set, or when `resolve.symlinks` is `false`.
  assume_unchanged: Vec<StringOrRegex>,
  cwd: String,
  relocator: CachePathRelocator,
  cwd_matcher: CwdMatcher,
  /// Mixed into `key1` when a saved result depends on `cwd` (embeds `cwd` in opaque payloads or
  /// references absolute paths outside `cwd`).
  cwd_scope_hash: u128,
  pending_flush: Mutex<Option<std::thread::JoinHandle<std::io::Result<()>>>>,
  /// The hash of the build dependencies at the first scan. The options and plugins of this
  /// factory were made from them. See `start_scan`.
  first_build_dependencies_hash: std::sync::OnceLock<u128>,
}

impl PersistentScanCache {
  /// `None` when `experimental.cache` is off, or when the options do not allow the cache.
  pub fn new<'a>(
    options: &NormalizedBundlerOptions,
    options_hash: Option<u128>,
    resolve_symlinks: bool,
    plugin_names: impl Iterator<Item = Cow<'a, str>>,
  ) -> Option<SharedPersistentScanCache> {
    let cache_options = options.experimental.cache.as_ref()?;
    let options_hash = options_hash?;

    let mut hasher = Xxh3Default::new();
    hash_rolldown_identity(
      &mut hasher,
      cache_options.package_version.as_deref(),
      binary_identity::binary_identity(),
    );
    hash_str(&mut hasher, cache_options.cache_key.as_deref().unwrap_or_default());
    hasher.update(&[u8::from(cache_options.watch_mode.unwrap_or(false))]);
    hasher.update(&options_hash.to_le_bytes());
    for name in plugin_names {
      hash_str(&mut hasher, &name);
    }

    let cwd = &options.cwd;
    let relocator = CachePathRelocator::new(cwd);
    let cwd_matcher = CwdMatcher::new(&relocator);
    let mut cwd_hasher = Xxh3Default::new();
    hash_str(&mut cwd_hasher, &cwd.to_string_lossy());
    hash_str(&mut cwd_hasher, &options.normalized_cwd.to_string_lossy());
    let cwd_scope_hash = cwd_hasher.digest128();

    let max_age = cache_options
      .max_age
      .filter(|ms| ms.is_finite() && *ms >= 0.0)
      .map(|ms| Duration::from_secs_f64(ms / 1000.0));
    let store = CacheStore::open(StoreOptions { dir: cwd.join(&cache_options.dir), max_age });

    Some(Arc::new(Self {
      store: Arc::new(store),
      key1_prefix: hasher.digest128(),
      build_dependencies: cache_options
        .build_dependencies
        .iter()
        .flatten()
        .map(|path| cwd.join(path).normalize().into_owned())
        .collect(),
      assume_unchanged: if resolve_symlinks {
        cache_options.assume_unchanged.clone().unwrap_or_default()
      } else {
        vec![]
      },
      cwd: cwd.to_string_lossy().into_owned(),
      relocator,
      cwd_matcher,
      cwd_scope_hash,
      pending_flush: Mutex::new(None),
      first_build_dependencies_hash: std::sync::OnceLock::new(),
    }))
  }

  fn cwd_scoped_key1(&self, portable_key1: Key) -> Key {
    let mut hasher = Xxh3Default::new();
    hasher.update(&portable_key1.to_le_bytes());
    hasher.update(&self.cwd_scope_hash.to_le_bytes());
    hasher.digest128()
  }

  /// Starts the cache for one scan. Only a full scan reads saved results. An incremental scan
  /// reuses the scan results in memory, which is faster, and only saves new results.
  pub async fn start_scan<Fs: FileSystem + Clone + 'static>(
    self: &Arc<Self>,
    fs: &Fs,
    read: bool,
    options: &SharedNormalizedBundlerOptions,
  ) -> Arc<ScanCacheSession> {
    // Taken before the scan reads any file. See `ScanCacheSession::check_files`.
    let now = SystemTime::now();
    let started_at = now.checked_sub(FILE_CLOCK_LAG).unwrap_or(now);
    self.wait_for_flush(options).await;
    if read {
      let store = Arc::clone(&self.store);
      run_blocking(move || store.refresh()).await;
    }
    let session = ScanCacheSession {
      reader: self.store.reader(),
      cache: Arc::clone(self),
      key1_base: 0,
      read,
      enabled: true,
      file_states: FxDashMap::default(),
      verified_files: FxDashSet::default(),
      stats: FxDashMap::default(),
      registered: FxDashMap::default(),
      pending_saves: Mutex::default(),
      started_at,
    };
    // A build dependency is always hashed, also when its path matches `assumeUnchanged`.
    let mut hasher = Xxh3Default::new();
    for path in &self.build_dependencies {
      let path = path.to_string_lossy();
      self.relocator.hash_path_str(&path, |bytes| hasher.update(bytes));
      session.file_state(fs, &path).await.hash_into(&mut hasher);
    }
    let build_dependencies_hash = hasher.digest128();
    // A build dependency changed while this bundler runs, for example the config file in watch
    // mode. The options and plugins still come from the old one, so a result would be saved
    // under a key that says the new one. The cache stays off until a restart.
    let enabled = *self.first_build_dependencies_hash.get_or_init(|| build_dependencies_hash)
      == build_dependencies_hash;
    let mut hasher = Xxh3Default::new();
    hasher.update(&self.key1_prefix.to_le_bytes());
    hasher.update(&build_dependencies_hash.to_le_bytes());
    Arc::new(ScanCacheSession { key1_base: hasher.digest128(), enabled, ..session })
  }

  /// Writes the results saved during the last scan in the background. A failed write does not
  /// fail the build. The next scan, or `wait_for_flush`, reports it as a warning.
  pub fn start_flush(&self) {
    if !self.store.has_pending() {
      return;
    }
    let store = Arc::clone(&self.store);
    let handle = std::thread::spawn(move || store.flush());
    if let Ok(mut slot) = self.pending_flush.lock() {
      // A flush that is still running stays correct: a store never changes data on disk.
      if let Some(previous) = slot.replace(handle) {
        let _ = previous.join();
      }
    }
  }

  /// Waits for the write that `start_flush` started, and prints a warning if it failed.
  pub async fn wait_for_flush(&self, options: &SharedNormalizedBundlerOptions) {
    let Some(handle) = self.pending_flush.lock().ok().and_then(|mut slot| slot.take()) else {
      return;
    };
    let result = run_blocking(move || handle.join()).await;
    let error = match result {
      Ok(Ok(())) => return,
      Ok(Err(error)) => error.to_string(),
      Err(_) => "the writer thread panicked".to_string(),
    };
    if let Some(on_log) = &options.on_log {
      let _ = on_log
        .call(
          LogLevel::Warn,
          Log {
            message: format!(
              "Could not write the persistent cache: {error}. The build is not affected, but \
               the next build may not reuse its results."
            ),
            code: Some("PERSISTENT_CACHE_WRITE_FAILED".to_string()),
            ..Default::default()
          },
        )
        .await;
    }
  }

  fn assumed_unchanged(&self, path: &str) -> bool {
    if self.assume_unchanged.is_empty() {
      return false;
    }
    let path = normalize_path(path);
    let kind = StringOrRegexMatchKind::Id(&self.cwd);
    self.assume_unchanged.iter().any(|pattern| pattern.test(&path, &kind))
  }
}

/// Some file systems take file times from a clock that moves once per tick, so it lags the system
/// clock: NTFS (often 15.6 ms), and Linux (one jiffy, 1 to 10 ms). The estimated precision cannot
/// see this lag, so the start of a scan is taken this much earlier.
const FILE_CLOCK_LAG: Duration = Duration::from_millis(20);

/// The estimated precision of the `mtime` of files, in milliseconds. As in webpack, one value
/// serves the whole process.
static FILE_TIME_PRECISION_MS: AtomicU64 = AtomicU64::new(2000);

/// Lowers the estimated precision when a file time is finer than it, as webpack's `applyMtime` in
/// `FileSystemInfo.js` does. Returns the precision.
fn apply_file_time(time: SystemTime) -> Duration {
  let mut precision = FILE_TIME_PRECISION_MS.load(Ordering::Relaxed);
  if let Ok(since_epoch) = time.duration_since(UNIX_EPOCH) {
    let ms = since_epoch.as_millis();
    if let Some((lower, _)) = [(1_u64, 2_u64), (10, 20), (100, 200), (1000, 2000)]
      .into_iter()
      .find(|&(lower, step)| precision > lower && ms % u128::from(step) != 0)
    {
      precision = lower.min(FILE_TIME_PRECISION_MS.fetch_min(lower, Ordering::Relaxed));
    }
  }
  Duration::from_millis(precision)
}

impl Drop for PersistentScanCache {
  fn drop(&mut self) {
    if let Some(handle) = self.pending_flush.get_mut().ok().and_then(Option::take) {
      let _ = handle.join();
    }
  }
}

/// The state of a file, as in Restart Validation. Rolldown reads each file once per scan.
#[derive(Debug, Clone, Copy)]
enum FileState {
  Missing,
  Hash(u128),
}

impl FileState {
  fn hash_into(self, hasher: &mut Xxh3Default) {
    match self {
      FileState::Missing => hasher.update(&[0]),
      FileState::Hash(hash) => {
        hasher.update(&[1]);
        hasher.update(&hash.to_le_bytes());
      }
    }
  }
}

/// The cache during one scan.
#[derive(Debug)]
pub struct ScanCacheSession {
  cache: SharedPersistentScanCache,
  reader: CacheReader,
  key1_base: u128,
  read: bool,
  enabled: bool,
  file_states: FxDashMap<String, FileState>,
  /// The paths that this scan found to be files: by `is_file`, and by `module_key` when it stats
  /// or reads a module file. A path that is not a file is not kept, because a plugin can write
  /// the file later in the same scan.
  verified_files: FxDashSet<String>,
  /// The first stat (`mtime`, size, `ctime` and inode) of each transform dependency that a module
  /// task registered before the scan read the file. `None` when nothing was at the path.
  stats: FxDashMap<String, Option<FileStat>>,
  /// What each module task knew about its transform dependencies when it registered them, by
  /// module id.
  registered: FxDashMap<ArcStr, FxHashMap<String, Registered>>,
  /// Results that `finish` checks and puts into the store.
  pending_saves: Mutex<Vec<PendingSave>>,
  started_at: SystemTime,
}

/// What Rolldown knows about a transform dependency when a module task registers it. See
/// `internal-docs/persistent-cache/implementation.md`.
#[derive(Debug, Clone, Copy)]
enum Registered {
  /// The scan had already read the file. The dependency key uses this state.
  State(FileState),
  /// The `mtime`, size, `ctime` and inode of the file. `finish` reads the file, and keeps the
  /// result only when a stat after the read gives the same values: then the file has the contents
  /// that it had at the registration.
  Stat(Option<FileStat>),
}

/// Where `check_files` gets the state of a file.
#[derive(Debug, Clone, Copy)]
enum StateSource {
  /// Only a stat.
  None,
  /// The scan read the file after the stat of the registration.
  Known(FileState),
  Read,
}

/// The files of the queued results, checked once in `finish`.
#[derive(Debug)]
struct FileCheck {
  stat: Option<FileStat>,
  /// The file changed after the start of the scan.
  changed_during_scan: bool,
  /// Only for a file that a module task registered with a stat.
  state: Option<FileState>,
}

#[derive(Debug)]
struct PendingSave {
  module_id: ArcStr,
  key1: Key,
  dependencies: Arc<[String]>,
  /// What the module task knew about each dependency when it registered it.
  registered: Vec<Option<Registered>>,
  /// The module file, when a `load` hook read it by itself after Rolldown read it for the module
  /// key.
  module_file: Option<String>,
  value: Vec<u8>,
}

impl PendingSave {
  fn checked_paths(&self) -> impl Iterator<Item = &str> {
    self.dependencies.iter().map(String::as_str).chain(self.module_file.as_deref())
  }
}

/// The module key of a module, and the contents of its file when Rolldown read them to compute
/// the key.
pub struct ModuleKey {
  pub key: Key,
  pub contents: Option<Vec<u8>>,
}

impl ScanCacheSession {
  pub fn reads_saved_results(&self) -> bool {
    self.read && self.enabled
  }

  /// Whether `path` is a file. Only a `true` is kept for the rest of the scan, in
  /// `verified_files`.
  pub fn is_file<Fs: FileSystem>(&self, fs: &Fs, path: &Path) -> bool {
    let key = path.to_string_lossy();
    if self.verified_files.contains(key.as_ref()) {
      return true;
    }
    let is_file = matches!(fs.metadata(path), Ok(meta) if meta.is_file());
    if is_file {
      self.verified_files.insert(key.into_owned());
    }
    is_file
  }

  /// The module key, or `None` when the module cannot get a saved result: its id is not the
  /// absolute path of a file that exists.
  pub async fn module_key<Fs: FileSystem + Clone + 'static>(
    &self,
    fs: &Fs,
    id: &ModuleId,
  ) -> Option<ModuleKey> {
    if !self.enabled {
      return None;
    }
    let path = id.as_path()?;
    let raw_id = id.raw_id();
    let mut hasher = Xxh3Default::new();
    hasher.update(&self.key1_base.to_le_bytes());
    self.cache.relocator.hash_path_str(id.as_str(), |bytes| hasher.update(bytes));
    if self.cache.assumed_unchanged(raw_id) {
      let is_file = if self.verified_files.contains(raw_id) {
        true
      } else {
        let fs = fs.clone();
        let path = path.to_path_buf();
        let res = run_blocking(move || matches!(fs.metadata(&path), Ok(m) if m.is_file())).await;
        if res {
          self.verified_files.insert(raw_id.to_string());
        }
        res
      };
      if !is_file {
        return None;
      }
      hasher.update(&[0]);
      return Some(ModuleKey { key: hasher.digest128(), contents: None });
    }
    let fs = fs.clone();
    let path = path.to_path_buf();
    let contents = run_blocking(move || fs.read(&path)).await.ok()?;
    let hash = xxhash_rust::xxh3::xxh3_128(&contents);
    self.file_states.insert(raw_id.to_string(), FileState::Hash(hash));
    self.verified_files.insert(raw_id.to_string());
    hasher.update(&[1]);
    hasher.update(&hash.to_le_bytes());
    Some(ModuleKey { key: hasher.digest128(), contents: Some(contents) })
  }

  /// The saved result of a module, newest dependency list first.
  ///
  /// Checks the portable `key1` first, then the `cwd`-scoped key for modules whose saved results
  /// depend on `cwd` (embed `cwd` in opaque payloads or reference absolute paths outside `cwd`).
  pub async fn lookup<Fs: FileSystem + Clone + 'static>(
    &self,
    fs: &Fs,
    key1: Key,
  ) -> Option<SavedResult> {
    if let Some(result) = self.lookup_under_key(fs, key1).await {
      return Some(result);
    }
    if self.cache.relocator.is_enabled() {
      let scoped = self.cache.cwd_scoped_key1(key1);
      return self.lookup_under_key(fs, scoped).await;
    }
    None
  }

  async fn lookup_under_key<Fs: FileSystem + Clone + 'static>(
    &self,
    fs: &Fs,
    key1: Key,
  ) -> Option<SavedResult> {
    // Runs inline, not on the blocking pool: on a warm cache, one blocking task per lookup costs
    // more than the work. `dependency_lists` reads only memory. `reader.get` is one positional
    // read, usually on a segment file that the reader keeps open. Rarely, a segment that another
    // process removed makes it refresh the index.
    let lists = self.reader.dependency_lists(key1);
    for list in lists {
      let key2 = self.dependency_key_from_portable(fs, &list).await;
      if let Some(bytes) = self.reader.get(key1, key2) {
        if let Some(result) = SavedResult::decode(&bytes, &self.cache.relocator) {
          return Some(result);
        }
      }
    }
    None
  }

  /// Queues a saved result for `finish`. `module_file` is the module file when a `load` hook gave
  /// the code.
  pub fn save(
    &self,
    module_id: &ArcStr,
    key1: Key,
    mut dependencies: Vec<String>,
    module_file: Option<String>,
    result: &SavedResult,
  ) {
    dependencies.sort_unstable();
    dependencies.dedup();
    let by_path = self.registered.remove(module_id).map(|(_, by_path)| by_path).unwrap_or_default();
    let registered = dependencies.iter().map(|path| by_path.get(path).copied()).collect();
    let encoded = result.encode(&self.cache.relocator);
    let is_cwd_dependent = encoded.references_outside_cwd
      || dependencies.iter().any(|path| self.cache.relocator.is_outside_cwd_abs(path))
      || self.cache.cwd_matcher.contains_cwd(&encoded.bytes);
    let key1 = if is_cwd_dependent && self.cache.relocator.is_enabled() {
      tracing::debug!(
        module = %module_id,
        "persistent cache entry depends on cwd; storing under cwd-scoped key",
      );
      self.cache.cwd_scoped_key1(key1)
    } else {
      key1
    };
    let save = PendingSave {
      module_id: module_id.clone(),
      key1,
      dependencies: dependencies.into(),
      registered,
      module_file,
      value: encoded.bytes,
    };
    if let Ok(mut pending) = self.pending_saves.lock() {
      pending.push(save);
    }
  }

  /// Puts the queued results into the store, and starts to write them. Call it when the module
  /// tasks of the scan have ended, also when the scan failed.
  ///
  /// A result is dropped when one of its files changed during the scan: its `mtime`, plus the
  /// estimated precision, is later than the start of the scan. The file may have changed
  /// between the read of a hook and the read of Rolldown, so the code and the dependency key could
  /// come from different contents. A result is also dropped when a file that a module task
  /// registered with a stat has another `mtime`, size, `ctime` or inode now. Checking after every
  /// task has ended is stricter
  /// than checking at each save, and it checks each file once. See
  /// `internal-docs/persistent-cache/implementation.md`.
  pub async fn finish<Fs: FileSystem + Clone + 'static>(&self, fs: &Fs) {
    let pending = self.pending_saves.lock().map(|mut pending| std::mem::take(&mut *pending));
    let pending = pending.unwrap_or_default();
    if !pending.is_empty() {
      let checks = self.check_files(fs, &pending).await;
      'saves: for save in pending {
        if let Some(path) = save
          .checked_paths()
          .find(|path| checks.get(*path).is_some_and(|check| check.changed_during_scan))
        {
          tracing::debug!(
            module = %save.module_id,
            path,
            "the persistent cache saves no result for the module: the file changed during the scan",
          );
          continue;
        }
        let mut states = Vec::with_capacity(save.registered.len());
        for (path, registered) in save.dependencies.iter().zip(&save.registered) {
          states.push(match registered {
            Some(Registered::State(state)) => Some(*state),
            Some(Registered::Stat(stat)) => match checks.get(path) {
              Some(FileCheck { stat: now, state: Some(state), .. }) if now == stat => Some(*state),
              _ => {
                tracing::debug!(
                  module = %save.module_id,
                  path,
                  "the persistent cache saves no result for the module: the file changed after \
                   the module registered it",
                );
                continue 'saves;
              }
            },
            None => None,
          });
        }
        let key2 = self.dependency_key(fs, &save.dependencies, &states).await;
        let portable_dependencies: Arc<[String]> = save
          .dependencies
          .iter()
          .map(|path| self.cache.relocator.to_portable_str(path).into_owned())
          .collect();
        self.cache.store.put(save.key1, portable_dependencies, key2, save.value);
      }
    }
    // Release open segment handles and flush buffered usage marks before maintenance runs.
    self.reader.finish();
    self.cache.start_flush();
  }

  /// Stats each checked file of `pending` once, off the async runtime. Gets the state of each file
  /// that a module task registered with a stat: from `file_states` when the scan read the file
  /// after that stat, or else by a read here. The reads run in parallel.
  async fn check_files<Fs: FileSystem + Clone + 'static>(
    &self,
    fs: &Fs,
    pending: &[PendingSave],
  ) -> FxHashMap<String, FileCheck> {
    let mut paths: FxHashMap<&str, StateSource> = FxHashMap::default();
    for save in pending {
      for path in save.checked_paths() {
        paths.entry(path).or_insert(StateSource::None);
      }
      for (path, registered) in save.dependencies.iter().zip(&save.registered) {
        if matches!(registered, Some(Registered::Stat(_))) {
          // A registration takes a new stat only when the scan has not read the file, so a state
          // in `file_states` now comes from a read after that stat.
          paths.insert(
            path,
            self.file_states.get(path).map_or(StateSource::Read, |s| StateSource::Known(*s)),
          );
        }
      }
    }
    let paths: Vec<(String, StateSource)> = paths
      .into_iter()
      .filter(|(path, _)| !self.cache.assumed_unchanged(path))
      .map(|(path, source)| (path.to_string(), source))
      .collect();
    let fs = fs.clone();
    let started_at = self.started_at;
    run_blocking(move || {
      paths
        .into_par_iter()
        .map(|(path, source)| {
          let state = match source {
            StateSource::None => None,
            StateSource::Known(state) => Some(state),
            StateSource::Read => Some(read_file_state(&fs, Path::new(&path))),
          };
          // After the read: a write before the read gives another `mtime`, size or `ctime`.
          let stat = fs.stat(Path::new(&path)).ok().flatten();
          // Only the `mtime`: every write gives a new `ctime`, also one that sets an old `mtime`
          // just before the scan, and no program can set it back. A missing file has no time, so
          // a file deleted during the scan is not seen here. The stat of the registration sees
          // it.
          let changed_during_scan = stat
            .and_then(|stat| stat.modified)
            .is_some_and(|time| time + apply_file_time(time) > started_at);
          (path, FileCheck { stat, changed_during_scan, state })
        })
        .collect()
    })
    .await
  }

  /// The dependency key: each path of a dependency list (in portable form) and the state of the
  /// file at that path. `registered` gives the states that a module task got when it registered
  /// the files.
  async fn dependency_key<Fs: FileSystem + Clone + 'static>(
    &self,
    fs: &Fs,
    dependencies: &[String],
    registered: &[Option<FileState>],
  ) -> Key {
    let mut hasher = Xxh3Default::new();
    for (index, path) in dependencies.iter().enumerate() {
      self.cache.relocator.hash_path_str(path, |bytes| hasher.update(bytes));
      if self.cache.assumed_unchanged(path) {
        hasher.update(&[2]);
      } else if let Some(Some(state)) = registered.get(index) {
        state.hash_into(&mut hasher);
      } else {
        self.file_state(fs, path).await.hash_into(&mut hasher);
      }
    }
    hasher.digest128()
  }

  /// Like [`Self::dependency_key`], for a portable dependency list read back from `CacheStore`.
  async fn dependency_key_from_portable<Fs: FileSystem + Clone + 'static>(
    &self,
    fs: &Fs,
    portable_dependencies: &[String],
  ) -> Key {
    let mut hasher = Xxh3Default::new();
    for portable in portable_dependencies {
      let path = self.cache.relocator.from_portable_str(portable);
      self.cache.relocator.hash_path_str(&path, |bytes| hasher.update(bytes));
      if self.cache.assumed_unchanged(&path) {
        hasher.update(&[2]);
      } else {
        self.file_state(fs, &path).await.hash_into(&mut hasher);
      }
    }
    hasher.digest128()
  }

  async fn file_state<Fs: FileSystem + Clone + 'static>(&self, fs: &Fs, path: &str) -> FileState {
    if let Some(state) = self.file_states.get(path) {
      return *state;
    }
    let state = {
      let fs = fs.clone();
      let path = PathBuf::from(path);
      run_blocking(move || read_file_state(&fs, &path)).await
    };
    *self.file_states.entry(path.to_string()).or_insert(state)
  }

  /// Notes what the scan knows about a transform dependency of a module task when the task
  /// registers it: the earlier stat of the file in this scan, or else the state when the scan
  /// already read the file, or else a new stat. A stat costs much less than a read, so a
  /// JavaScript plugin that registers many files does not wait for reads.
  /// See `internal-docs/persistent-cache/implementation.md`.
  pub fn register_dependency<Fs: FileSystem>(&self, fs: &Fs, module_id: &ArcStr, path: &str) {
    if !self.enabled || self.cache.assumed_unchanged(path) {
      return;
    }
    // An earlier stat of the path comes first: a read after it could see a change that the stat
    // shows.
    let earlier_stat = self.stats.get(path).map(|stat| *stat);
    let known_state = || self.file_states.get(path).map(|state| *state);
    let registered = match (earlier_stat, known_state()) {
      (Some(stat), _) => Registered::Stat(stat),
      (None, Some(state)) => Registered::State(state),
      (None, None) => {
        // The stat runs outside the lock of the map.
        let stat = fs.stat(Path::new(path)).ok().flatten();
        Registered::Stat(*self.stats.entry(path.to_string()).or_insert(stat))
      }
    };
    self
      .registered
      .entry(module_id.clone())
      .or_default()
      .entry(path.to_string())
      .or_insert(registered);
  }
}

/// Notes each transform dependency that a hook of one module task registers.
pub struct DependencyStateReader<Fs> {
  pub session: Arc<ScanCacheSession>,
  pub fs: Fs,
}

impl<Fs: FileSystem> TransformDependencyObserver for DependencyStateReader<Fs> {
  fn registered(&self, module_id: &ArcStr, path: &str) {
    self.session.register_dependency(&self.fs, module_id, path);
  }
}

/// Any read error counts as "missing", for example a directory or a file that cannot be read.
/// The state only has to change when the file changes.
fn read_file_state<Fs: FileSystem>(fs: &Fs, path: &Path) -> FileState {
  fs.read(path)
    .map_or(FileState::Missing, |bytes| FileState::Hash(xxhash_rust::xxh3::xxh3_128(&bytes)))
}

fn hash_str(hasher: &mut Xxh3Default, value: &str) {
  hasher.update(&(value.len() as u64).to_le_bytes());
  hasher.update(value.as_bytes());
}

/// Another Rolldown can change the result of a module in ways that no other input shows. The
/// versions tell releases and previews apart. The content hash of the binary also tells apart
/// local builds, which keep one version.
fn hash_rolldown_identity(
  hasher: &mut Xxh3Default,
  package_version: Option<&str>,
  binary_identity: Option<u128>,
) {
  hash_str(hasher, ROLLDOWN_VERSION);
  hash_str(hasher, package_version.unwrap_or_default());
  match binary_identity {
    Some(identity) => {
      hasher.update(&[1]);
      hasher.update(&identity.to_le_bytes());
    }
    None => hasher.update(&[0]),
  }
}

/// Runs blocking file system work off the async runtime.
async fn run_blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
  #[cfg(not(target_family = "wasm"))]
  {
    match rolldown_utils::futures::try_spawn_blocking(f) {
      Ok(handle) => handle.await.expect("cache task should not panic"),
      Err((_, f)) => f(),
    }
  }
  #[cfg(target_family = "wasm")]
  {
    f()
  }
}

#[cfg(test)]
mod tests {
  use xxhash_rust::xxh3::Xxh3Default;

  use super::hash_rolldown_identity;

  fn key(package_version: Option<&str>, binary_identity: Option<u128>) -> u128 {
    let mut hasher = Xxh3Default::new();
    hash_rolldown_identity(&mut hasher, package_version, binary_identity);
    hasher.digest128()
  }

  #[test]
  fn binaries_with_one_version_and_different_bytes_get_different_keys() {
    assert_eq!(key(Some("1.0.0"), Some(1)), key(Some("1.0.0"), Some(1)));
    assert_ne!(key(Some("1.0.0"), Some(1)), key(Some("1.0.0"), Some(2)));
    assert_ne!(key(Some("1.0.0"), Some(1)), key(Some("1.0.0"), None));
    assert_ne!(key(Some("1.0.0"), None), key(Some("1.0.1"), None));
  }
}
