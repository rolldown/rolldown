use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use criterion::Criterion;
use oxc_resolver::{FileMetadata, ResolveError};
use rolldown::{
  BundleFactory, BundleFactoryOptions, BundlerOptions, InputItem, Platform, ResolveOptions,
  TsConfig,
};
use rolldown_fs::{FileStat, FileSystem, MemoryFileSystem, OxcResolverFileSystem};
use rolldown_resolver::Resolver;
use rolldown_workspace::root_dir;
use tokio::runtime::Runtime;

pub fn bench_preset(name: &str, bench_dir: &str, entry: &str) -> BundlerOptions {
  let dir = root_dir().join(bench_dir);
  BundlerOptions {
    input: Some(vec![InputItem {
      name: Some(name.to_string()),
      import: dir.join(entry).to_str().unwrap().to_string(),
    }]),
    cwd: Some(dir),
    ..Default::default()
  }
}

pub fn rome_ts_preset() -> BundlerOptions {
  let mut opts = bench_preset("rome-ts", "tmp/bench/rome", "src/entry.ts");
  opts.shim_missing_exports = Some(true);
  opts.tsconfig = Some(TsConfig::Manual(root_dir().join("tmp/bench/rome/src/tsconfig.json")));
  opts
}

pub struct BenchItem {
  pub name: String,
  pub options: BundlerOptions,
}

pub struct DeriveOptions {
  pub sourcemap: bool,
  pub minify: bool,
}

pub fn derive_benchmark_items(
  derive_options: &DeriveOptions,
  name: &str,
  options: BundlerOptions,
) -> Vec<BenchItem> {
  let mut ret = vec![BenchItem { name: name.to_string(), options: options.clone() }];

  if derive_options.sourcemap {
    ret.push(BenchItem {
      name: format!("{name}-sourcemap"),
      options: {
        let mut options = options.clone();
        options.sourcemap = Some(rolldown::SourceMapType::File);
        options
      },
    });
  }

  if derive_options.minify {
    ret.push(BenchItem {
      name: format!("{name}-minify"),
      options: {
        let mut options = options.clone();
        options.minify = Some(true.into());
        options
      },
    });
  }

  if derive_options.sourcemap && derive_options.minify {
    ret.push(BenchItem {
      name: format!("{name}-minify-sourcemap"),
      options: {
        let mut options = options;
        options.sourcemap = Some(rolldown::SourceMapType::File);
        options.minify = Some(true.into());
        options
      },
    });
  }

  ret
}

/// Walk a directory recursively and load all files into a `MemoryFileSystem`.
/// This is used in benchmarks to eliminate disk I/O from the timed section.
pub fn preload_into_memory_fs(dir: &Path) -> MemoryFileSystem {
  let mut fs = MemoryFileSystem::default();
  for entry in ignore::WalkBuilder::new(dir)
    .ignore(false)
    .git_ignore(false)
    .git_global(false)
    .git_exclude(false)
    .build()
    .flatten()
  {
    let path = entry.path();
    if path.is_file()
      && let Ok(content) = std::fs::read(path)
    {
      fs.add_file_bytes(path, &content);
    }
  }
  fs
}

/// A `MemoryFileSystem` that notes every path looked up in it.
#[derive(Default, Clone)]
struct RecordingFileSystem {
  fs: MemoryFileSystem,
  paths: Arc<Mutex<BTreeSet<PathBuf>>>,
}

impl RecordingFileSystem {
  fn note(&self, path: &Path) {
    self.paths.lock().unwrap().insert(path.to_path_buf());
  }
}

impl OxcResolverFileSystem for RecordingFileSystem {
  fn new(_yarn_pnp: bool) -> Self {
    Self::default()
  }

  fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
    self.note(path);
    self.fs.read(path)
  }

  fn read_to_string(&self, path: &Path) -> io::Result<String> {
    self.note(path);
    self.fs.read_to_string(path)
  }

  fn metadata(&self, path: &Path) -> io::Result<FileMetadata> {
    self.note(path);
    self.fs.metadata(path)
  }

  fn symlink_metadata(&self, path: &Path) -> io::Result<FileMetadata> {
    self.note(path);
    self.fs.symlink_metadata(path)
  }

  fn read_link(&self, path: &Path) -> Result<PathBuf, ResolveError> {
    self.note(path);
    self.fs.read_link(path)
  }

  fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
    self.note(path);
    self.fs.canonicalize(path)
  }
}

impl FileSystem for RecordingFileSystem {
  fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
    self.fs.remove_dir_all(path)
  }

  fn create_dir_all(&self, path: &Path) -> io::Result<()> {
    self.fs.create_dir_all(path)
  }

  fn write(&self, path: &Path, content: &[u8]) -> io::Result<()> {
    self.fs.write(path, content)
  }

  fn exists(&self, path: &Path) -> bool {
    self.note(path);
    self.fs.exists(path)
  }

  fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
    self.note(path);
    let entries = self.fs.read_dir(path)?;
    for entry in &entries {
      self.note(&path.join(entry));
    }
    Ok(entries)
  }

  fn remove_file(&self, path: &Path) -> io::Result<()> {
    self.fs.remove_file(path)
  }

  fn stat(&self, path: &Path) -> io::Result<Option<FileStat>> {
    self.note(path);
    self.fs.stat(path)
  }
}

/// Precomputed benchmark context: factory, MemoryFileSystem, and resolver config.
/// Created once per benchmark item (outside the timed loop).
pub struct BenchContext {
  pub factory: BundleFactory,
  pub mem_fs: MemoryFileSystem,
  pub cwd: PathBuf,
  pub platform: Platform,
  pub tsconfig: TsConfig,
  pub raw_resolve: ResolveOptions,
}

impl BenchContext {
  /// Create a fresh resolver for each benchmark iteration to avoid cache warming bias.
  pub fn create_resolver(&self) -> Arc<Resolver<MemoryFileSystem>> {
    self.resolver(self.mem_fs.clone())
  }

  fn resolver<Fs: FileSystem + Clone + 'static>(&self, fs: Fs) -> Arc<Resolver<Fs>> {
    Arc::new(Resolver::new(
      fs,
      self.cwd.clone(),
      self.platform,
      &self.tsconfig,
      self.raw_resolve.clone(),
    ))
  }

  /// The files of `mem_fs` that one build looks up. The build has a factory of its own, so the
  /// benchmark's factory keeps nothing from it.
  fn files_a_build_reads(&self, options: &BundlerOptions, runtime: &Runtime) -> MemoryFileSystem {
    let recording = RecordingFileSystem { fs: self.mem_fs.clone(), paths: Arc::default() };
    let bundle = create_bundle_factory(options)
      .create_bundle_with_fs(recording.clone(), self.resolver(recording.clone()));
    runtime.block_on(bundle.generate()).expect("Failed to bundle");
    let mut fs = MemoryFileSystem::default();
    for path in recording.paths.lock().unwrap().iter() {
      if self.mem_fs.metadata(path).is_ok_and(FileMetadata::is_file) {
        fs.add_file_bytes(path, &self.mem_fs.read(path).unwrap());
      }
    }
    fs
  }
}

fn create_bundle_factory(options: &BundlerOptions) -> BundleFactory {
  BundleFactory::new(BundleFactoryOptions {
    bundler_options: options.clone(),
    plugins: vec![],
    session: None,
    disable_tracing_setup: true,
  })
  .expect("Failed to create bundle factory")
}

/// Create a `BenchContext` for a given set of bundler options.
/// This performs all one-time setup (option normalization, FS preloading, resolver creation)
/// so the timed loop only measures bundling work.
pub fn create_bench_context(options: &BundlerOptions, runtime: &Runtime) -> BenchContext {
  let cwd = options
    .cwd
    .clone()
    .unwrap_or_else(|| std::env::current_dir().expect("Failed to get current dir"));
  let mem_fs = preload_into_memory_fs(&cwd);
  // Mirror the normalization in prepare_build_context: derive platform from format,
  // and add default condition_names for Browser/Node.
  let format = options.format.unwrap_or(rolldown::OutputFormat::Esm);
  let platform = options.platform.unwrap_or(match format {
    rolldown::OutputFormat::Cjs => Platform::Node,
    rolldown::OutputFormat::Esm | rolldown::OutputFormat::Iife | rolldown::OutputFormat::Umd => {
      Platform::Browser
    }
  });
  let tsconfig = options.tsconfig.clone().map(|tc| tc.with_base(&cwd)).unwrap_or_default();
  let mut raw_resolve = options.resolve.clone().unwrap_or_default();
  if raw_resolve.condition_names.is_none() && matches!(platform, Platform::Browser | Platform::Node)
  {
    raw_resolve.condition_names = Some(vec!["module".to_string()]);
  }
  let factory = create_bundle_factory(options);
  let mut ctx = BenchContext { factory, mem_fs, cwd, platform, tsconfig, raw_resolve };
  // Seabed's peak memory counts the files kept in memory, and most of a checkout, such as
  // three.js's 400MB of models and textures, is never read.
  ctx.mem_fs = ctx.files_a_build_reads(options, runtime);
  ctx
}

#[derive(Clone, Copy)]
pub enum BenchMode {
  Scan,
  Bundle,
}

pub fn run_bench_group(
  c: &mut Criterion,
  group_name: &str,
  mode: BenchMode,
  derive_options: &DeriveOptions,
  items: Vec<(&str, BundlerOptions)>,
) {
  let mut group = c.benchmark_group(group_name);
  let runtime = tokio::runtime::Builder::new_multi_thread()
    .worker_threads(8)
    // Timers only: bundling from the in-memory file system needs no I/O driver, and Seabed's
    // deterministic Valgrind can hang on a worker parked in `epoll_wait`.
    .enable_time()
    // A fixed interval: otherwise tokio tunes it from wall-clock poll timings, which differ run to run.
    .global_queue_interval(31)
    .max_blocking_threads(4)
    .build()
    .expect("Failed to build tokio runtime");

  for (name, options) in items {
    for item in derive_benchmark_items(derive_options, name, options) {
      // Criterion calls this only for a benchmark it runs, so a run of one doesn't set up the rest.
      let mut ctx = None;
      group.bench_function(format!("{group_name}@{}", item.name), |b| {
        let ctx = ctx.get_or_insert_with(|| create_bench_context(&item.options, &runtime));
        b.to_async(&runtime).iter(|| {
          let bundle = ctx.factory.create_bundle_with_fs(ctx.mem_fs.clone(), ctx.create_resolver());
          async {
            match mode {
              BenchMode::Scan => {
                bundle.scan().await.expect("Failed to scan");
              }
              BenchMode::Bundle => {
                bundle.generate().await.expect("Failed to bundle");
              }
            }
          }
        });
      });
    }
  }
}
