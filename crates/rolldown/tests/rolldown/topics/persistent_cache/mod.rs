//! The persistent scan cache across restarts. Each build uses a new `Bundler`, as a new process
//! would, and reads the cache from disk.

use std::{
  borrow::Cow,
  fmt::Write as _,
  path::{Path, PathBuf},
  sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
  },
  time::{Duration, SystemTime},
};

use rolldown::{
  BundleOutput, Bundler, BundlerOptions, CacheOptions, ExperimentalOptions, InputItem, LogLevel,
  ModuleType, OnLog,
  plugin::{
    __inner::SharedPluginable, HookBuildEndArgs, HookFilterArgs, HookLoadArgs, HookLoadOutput,
    HookLoadReturn, HookNoopReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
    HookTransformArgs, HookTransformAstArgs, HookTransformAstReturn, HookTransformOutput,
    HookTransformReturn, HookUsage, LogWithoutPlugin, Plugin, PluginContext, PluginHookMeta,
    SharedLoadPluginContext, SharedTransformPluginContext,
  },
};
use rolldown_common::{
  EmittedAsset, ImportAttributes, ModuleDefFormat, ModuleInfo, NormalModule, StrOrBytes,
};

/// A project in a temporary directory. The cache lives in `<dir>/.cache`.
struct Project {
  dir: PathBuf,
}

impl Drop for Project {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.dir);
  }
}

impl Project {
  fn new(files: &[(&str, &str)]) -> Self {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir =
      std::env::temp_dir().join(format!("rolldown-persistent-cache-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let project = Self { dir };
    for (path, content) in files {
      project.write(path, content);
    }
    project
  }

  fn path(&self, relative: &str) -> PathBuf {
    self.dir.join(relative)
  }

  fn id(&self, relative: &str) -> String {
    // The temp dir can be behind a symbolic link (macOS `/var` -> `/private/var`). Module ids
    // are real paths.
    dunce::canonicalize(&self.dir).unwrap().join(relative).to_string_lossy().into_owned()
  }

  /// Writes with an old `mtime`. A file with an `mtime` near the start of a scan makes Rolldown
  /// skip the save of the modules that depend on it, which most tests do not expect.
  fn write(&self, relative: &str, content: &str) {
    let path = self.path(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    set_old_mtime(&path);
  }

  fn remove(&self, relative: &str) {
    std::fs::remove_file(self.path(relative)).unwrap();
  }

  fn cache_dir(&self) -> PathBuf {
    self.path(".cache")
  }

  fn options(&self, cache: Option<CacheOptions>) -> BundlerOptions {
    BundlerOptions {
      cwd: Some(dunce::canonicalize(&self.dir).unwrap()),
      input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
      experimental: Some(ExperimentalOptions { cache, ..Default::default() }),
      ..Default::default()
    }
  }

  fn cache(&self) -> CacheOptions {
    CacheOptions { dir: ".cache".into(), ..Default::default() }
  }
}

#[cfg(unix)]
fn ctime(path: &Path) -> (i64, i64) {
  use std::os::unix::fs::MetadataExt as _;
  let metadata = std::fs::metadata(path).unwrap();
  (metadata.ctime(), metadata.ctime_nsec())
}

fn set_old_mtime(path: &Path) {
  let file = std::fs::File::options().write(true).open(path).unwrap();
  file.set_modified(SystemTime::now() - Duration::from_secs(10)).unwrap();
}

#[derive(Debug, Default)]
struct Calls(Mutex<Vec<String>>);

impl Calls {
  fn push(&self, call: String) {
    self.0.lock().unwrap().push(call);
  }

  fn take(&self) -> Vec<String> {
    let mut calls = std::mem::take(&mut *self.0.lock().unwrap());
    calls.sort();
    calls
  }
}

/// Records every `resolveId`, `load` and `transform` call on a module of the project. The
/// transform appends a comment, so the output shows that the hook ran or was reused.
#[derive(Debug, Clone)]
struct Recorder {
  name: &'static str,
  cache: Option<bool>,
  calls: Arc<Calls>,
  /// Only these files (by file name) pass the hook filter. `None` lets every module pass.
  filter: Option<Vec<&'static str>>,
  /// Files whose transform reads a dependency with `this.addWatchFile`.
  watch: Vec<(&'static str, PathBuf)>,
  /// Files whose transform prints a warning.
  warn: Vec<&'static str>,
  /// Files whose transform emits an asset.
  emit: Vec<&'static str>,
  /// Files whose transform calls `this.load` on `./b.js`.
  load: Vec<&'static str>,
}

impl Recorder {
  fn new(name: &'static str, cache: Option<bool>) -> (Arc<Self>, Arc<Calls>) {
    let calls = Arc::new(Calls::default());
    let plugin = Self {
      name,
      cache,
      calls: Arc::clone(&calls),
      filter: None,
      watch: vec![],
      warn: vec![],
      emit: vec![],
      load: vec![],
    };
    (Arc::new(plugin), calls)
  }

  fn file_name(id: &str) -> &str {
    Path::new(id).file_name().and_then(|n| n.to_str()).unwrap_or(id)
  }

  fn matches(&self, id: &str) -> bool {
    self.filter.as_ref().is_none_or(|files| files.contains(&Self::file_name(id)))
  }
}

impl Plugin for Recorder {
  fn name(&self) -> Cow<'static, str> {
    self.name.into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load | HookUsage::Transform
  }

  fn hook_filter_matches(&self, _ctx: &PluginContext, args: HookFilterArgs<'_>) -> bool {
    match args {
      // With a file filter, `resolveId` never matches.
      HookFilterArgs::ResolveId(_) => self.filter.is_none(),
      HookFilterArgs::Load(args) => self.matches(args.id),
      HookFilterArgs::Transform(args) => self.matches(args.id),
      HookFilterArgs::RenderChunk(_) => true,
    }
  }

  async fn resolve_id(
    &self,
    ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    if !self.hook_filter_matches(ctx, HookFilterArgs::ResolveId(args)) {
      return Ok(None);
    }
    if args.importer.is_some() {
      self.calls.push(format!("resolveId {}", args.specifier));
    }
    // `@/x` points into `src/`, as a tsconfig alias would. It shows that a reused saved
    // result still resolves the import.
    if let Some(rest) = args.specifier.strip_prefix("@/") {
      let cwd = ctx.cwd();
      return Ok(Some(HookResolveIdOutput {
        id: cwd.join("src").join(rest).to_string_lossy().into_owned().into(),
        ..Default::default()
      }));
    }
    Ok(None)
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: self.cache })
  }

  async fn load(&self, ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    if !self.hook_filter_matches(&ctx, HookFilterArgs::Load(args)) {
      return Ok(None);
    }
    if !args.id.starts_with('\0') {
      self.calls.push(format!("load {}", Self::file_name(args.id)));
    }
    Ok(None)
  }

  fn load_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: self.cache })
  }

  async fn transform(
    &self,
    ctx: SharedTransformPluginContext,
    args: &HookTransformArgs<'_>,
  ) -> HookTransformReturn {
    if !self.hook_filter_matches(&ctx, HookFilterArgs::Transform(args)) || args.id.starts_with('\0')
    {
      return Ok(None);
    }
    let file = Self::file_name(args.id);
    self.calls.push(format!("transform {file}"));
    let mut code = format!("{}\n// {} saw {file}\n", args.code, self.name);
    for (watched, dependency) in &self.watch {
      if *watched == file {
        ctx.add_watch_file(&dependency.to_string_lossy());
        let content = std::fs::read_to_string(dependency).unwrap_or_else(|_| "missing".into());
        let _ = writeln!(code, "console.log({content:?});");
      }
    }
    if self.warn.contains(&file) {
      ctx.warn(LogWithoutPlugin {
        message: format!("warning from {file}"),
        id: Some(args.id.to_string()),
        code: Some("TEST_WARNING".into()),
        ..Default::default()
      });
    }
    if self.emit.contains(&file) {
      let reference_id = ctx.emit_file(
        EmittedAsset {
          name: Some(format!("{file}.txt")),
          source: StrOrBytes::Str(format!("asset of {file}")),
          ..Default::default()
        },
        None,
        None,
      )?;
      let _ = writeln!(code, "export const asset = {reference_id:?};");
    }
    if self.load.contains(&file) {
      let b = Path::new(args.id).with_file_name("b.js");
      ctx
        .load(
          &b.to_string_lossy(),
          ImportAttributes::default(),
          false,
          None,
          ModuleDefFormat::default(),
          false,
          None,
        )
        .await?;
    }
    Ok(Some(HookTransformOutput { code: Some(code), ..Default::default() }))
  }

  fn transform_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: self.cache })
  }
}

struct BuildResult {
  /// File name and content of each output file, sorted by file name.
  files: Vec<(String, String)>,
  warnings: Vec<String>,
  logs: Vec<String>,
}

/// Collects the logs of a build in `logs`.
fn with_log(options: BundlerOptions, logs: &Arc<Mutex<Vec<String>>>) -> BundlerOptions {
  BundlerOptions {
    on_log: Some(OnLog::new(Arc::new({
      let logs = Arc::clone(logs);
      move |level: LogLevel, log| {
        logs.lock().unwrap().push(format!(
          "{level:?} {} {} {}",
          log.plugin.unwrap_or_default(),
          log.code.unwrap_or_default(),
          log.message
        ));
        Box::pin(async { Ok(()) })
      }
    }))),
    ..options
  }
}

async fn build(options: BundlerOptions, plugins: Vec<SharedPluginable>) -> BuildResult {
  let logs = Arc::new(Mutex::new(vec![]));
  let options = with_log(options, &logs);
  let mut bundler = Bundler::with_plugins(options, plugins).expect("create bundler");
  let BundleOutput { assets, warnings, .. } =
    bundler.generate().await.expect("build should succeed");
  bundler.close().await.expect("close");
  let mut files: Vec<(String, String)> = assets
    .iter()
    .map(|output| {
      (
        output.filename().to_string(),
        String::from_utf8_lossy(output.content_as_bytes()).into_owned(),
      )
    })
    .collect();
  files.sort();
  let mut logs = std::mem::take(&mut *logs.lock().unwrap());
  logs.sort();
  BuildResult {
    files,
    warnings: warnings.iter().map(|w| w.to_diagnostic().to_string()).collect(),
    logs,
  }
}

fn plugins(list: &[&Arc<Recorder>]) -> Vec<SharedPluginable> {
  list.iter().map(|plugin| <Recorder as Plugin>::new_shared((***plugin).clone())).collect()
}

fn files_in(dir: &Path) -> usize {
  std::fs::read_dir(dir).map(Iterator::count).unwrap_or(0)
}

fn basic_project() -> Project {
  Project::new(&[
    ("main.js", "import { b } from './b.js';\nimport { c } from '@/c.js';\nconsole.log(b, c);\n"),
    ("b.js", "export const b = 'b';\n"),
    ("src/c.js", "export const c = 'c';\n"),
  ])
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_reuses_saved_results_and_gives_the_same_output() {
  let project = basic_project();
  let (plugin, calls) = Recorder::new("p", Some(true));

  let clean = build(project.options(None), plugins(&[&plugin])).await;
  calls.take();

  let first = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(
    calls.take(),
    [
      "load b.js",
      "load c.js",
      "load main.js",
      "resolveId ./b.js",
      "resolveId @/c.js",
      "transform b.js",
      "transform c.js",
      "transform main.js",
    ]
  );
  assert!(files_in(&project.cache_dir()) > 0, "the cache is written");

  let second = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new(), "no hook of a saved module runs again");
  assert_eq!(second.files, first.files);
  assert_eq!(second.files, clean.files);
}

#[tokio::test(flavor = "multi_thread")]
async fn cache_off_writes_nothing() {
  let project = basic_project();
  let (plugin, calls) = Recorder::new("p", Some(true));
  build(project.options(None), plugins(&[&plugin])).await;
  build(project.options(None), plugins(&[&plugin])).await;
  assert!(!project.cache_dir().exists());
  assert_eq!(calls.take().len(), 16, "every hook runs in both builds");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hook_without_cache_runs_again_for_the_modules_it_was_called_for() {
  let project = basic_project();
  let (cached, cached_calls) = Recorder::new("cached", Some(true));
  // This plugin's hooks only see `b.js`, and they do not have the cache on.
  let (mut uncached, uncached_calls) = Recorder::new("uncached", None);
  Arc::get_mut(&mut uncached).unwrap().filter = Some(vec!["b.js"]);

  let first = build(project.options(Some(project.cache())), plugins(&[&cached, &uncached])).await;
  cached_calls.take();
  uncached_calls.take();

  let second = build(project.options(Some(project.cache())), plugins(&[&cached, &uncached])).await;
  // `b.js` has no saved result, because hooks without the cache were called for it. The filter
  // blocks every other call of the uncached plugin, so the other modules are reused.
  assert_eq!(cached_calls.take(), ["load b.js", "transform b.js"]);
  assert_eq!(uncached_calls.take(), ["load b.js", "transform b.js"]);
  assert_eq!(second.files, first.files);
}

#[tokio::test(flavor = "multi_thread")]
async fn cache_false_is_not_changed_by_assume_cacheable_hooks() {
  let project = basic_project();
  let (unset, unset_calls) = Recorder::new("unset", None);
  let cache = CacheOptions {
    assume_cacheable_hooks: Some(rolldown::AssumeCacheableHooks {
      resolve_id: Some(true),
      load: Some(true),
      transform: Some(true),
    }),
    ..project.cache()
  };
  build(project.options(Some(cache.clone())), plugins(&[&unset])).await;
  unset_calls.take();
  build(project.options(Some(cache.clone())), plugins(&[&unset])).await;
  assert_eq!(unset_calls.take(), Vec::<String>::new(), "assumed cacheable");

  let (never, never_calls) = Recorder::new("never", Some(false));
  build(project.options(Some(cache.clone())), plugins(&[&never])).await;
  never_calls.take();
  build(project.options(Some(cache)), plugins(&[&never])).await;
  assert_eq!(never_calls.take().len(), 8, "`cache: false` always runs");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_module_runs_again_alone() {
  let project = basic_project();
  let (plugin, calls) = Recorder::new("p", Some(true));
  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  calls.take();

  project.write("b.js", "export const b = 'changed';\n");
  let second = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), ["load b.js", "transform b.js"]);
  let clean = build(project.options(None), plugins(&[&plugin])).await;
  assert_eq!(second.files, clean.files);
  assert!(second.files[0].1.contains("changed"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_transform_dependency_makes_its_module_run_again() {
  let project = basic_project();
  project.write("theme.json", "red");
  let (mut plugin, calls) = Recorder::new("p", Some(true));
  Arc::get_mut(&mut plugin).unwrap().watch = vec![("b.js", project.path("theme.json"))];

  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  calls.take();

  // Unchanged: reused.
  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new());

  // Changed contents.
  project.write("theme.json", "blue");
  let changed = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), ["load b.js", "transform b.js"]);
  assert!(changed.files[0].1.contains("blue"));

  // Deleted.
  project.remove("theme.json");
  let deleted = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), ["load b.js", "transform b.js"]);
  assert!(deleted.files[0].1.contains("missing"));

  // Created again with the first contents: the first saved result is found again.
  project.write("theme.json", "red");
  let restored = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new(), "the result of the first build is reused");
  assert!(restored.files[0].1.contains("red"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_previously_missing_dependency_that_appears_makes_its_module_run_again() {
  let project = basic_project();
  let (mut plugin, calls) = Recorder::new("p", Some(true));
  Arc::get_mut(&mut plugin).unwrap().watch = vec![("b.js", project.path("theme.json"))];
  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  calls.take();

  project.write("theme.json", "new");
  let second = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), ["load b.js", "transform b.js"]);
  assert!(second.files[0].1.contains("new"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_tsconfig_makes_its_modules_run_again() {
  let project = basic_project();
  // Without `allowJs`, a tsconfig does not govern `.js` files.
  project
    .write("tsconfig.json", r#"{ "compilerOptions": { "allowJs": true, "target": "es2020" } }"#);
  let (plugin, calls) = Recorder::new("p", Some(true));
  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  calls.take();

  project
    .write("tsconfig.json", r#"{ "compilerOptions": { "allowJs": true, "target": "es2022" } }"#);
  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 8, "every module under the tsconfig runs again");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_extended_tsconfig_makes_its_modules_run_again() {
  let project = basic_project();
  project.write("tsconfig.json", r#"{ "extends": "./tsconfig.base.json" }"#);
  project.write("tsconfig.base.json", r#"{ "extends": "./tsconfig.root.json" }"#);
  project.write(
    "tsconfig.root.json",
    r#"{ "compilerOptions": { "allowJs": true, "target": "es2020" } }"#,
  );
  let (plugin, calls) = Recorder::new("p", Some(true));
  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  calls.take();

  project.write(
    "tsconfig.root.json",
    r#"{ "compilerOptions": { "allowJs": true, "target": "es2022" } }"#,
  );
  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 8, "every module under the tsconfig runs again");

  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new(), "nothing changed");
}

#[tokio::test(flavor = "multi_thread")]
async fn options_cache_key_and_build_dependencies_change_every_key() {
  let project = basic_project();
  project.write("rolldown.config.js", "export default {}");
  let (plugin, calls) = Recorder::new("p", Some(true));
  let cache = CacheOptions {
    cache_key: Some("a".into()),
    build_dependencies: Some(vec!["rolldown.config.js".into()]),
    ..project.cache()
  };
  build(project.options(Some(cache.clone())), plugins(&[&plugin])).await;
  calls.take();

  build(project.options(Some(cache.clone())), plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 0);

  // A changed option.
  let mut options = project.options(Some(cache.clone()));
  options.define = Some(vec![("__X__".into(), "1".into())].into_iter().collect());
  build(options, plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 8, "a changed option is a miss for every module");

  // A changed cache key.
  let cache_b = CacheOptions { cache_key: Some("b".into()), ..cache.clone() };
  build(project.options(Some(cache_b)), plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 8, "a changed cache key is a miss for every module");

  // Another version of the `rolldown` package, as a preview build of another commit has.
  let cache_preview =
    CacheOptions { package_version: Some("1.3.3+commit.abc".into()), ..cache.clone() };
  build(project.options(Some(cache_preview)), plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 8, "another package version is a miss for every module");

  // A changed build dependency.
  project.write("rolldown.config.js", "export default { changed: true }");
  build(project.options(Some(cache.clone())), plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 8, "a changed build dependency is a miss for every module");

  // Changing `dir`-unrelated cache options does not matter: `maxAge` is not an input.
  let cache_max_age = CacheOptions { max_age: Some(1e9), ..cache };
  build(project.options(Some(cache_max_age)), plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 0, "maxAge is not part of the options hash");
}

#[tokio::test(flavor = "multi_thread")]
async fn assume_unchanged_skips_hashing_and_relies_on_build_dependencies() {
  let project = Project::new(&[
    ("main.js", "import { lib } from './node_modules/lib/index.js';\nconsole.log(lib);\n"),
    ("node_modules/lib/index.js", "export const lib = 1;\n"),
    ("lock.yaml", "v1"),
  ]);
  let (plugin, calls) = Recorder::new("p", Some(true));
  let cache = CacheOptions {
    build_dependencies: Some(vec!["lock.yaml".into()]),
    assume_unchanged: Some(vec![rolldown_utils::pattern_filter::StringOrRegex::String(
      "**/node_modules/**".into(),
    )]),
    ..project.cache()
  };
  build(project.options(Some(cache.clone())), plugins(&[&plugin])).await;
  calls.take();

  // The host broke its guarantee: the package changed but the lock file did not. The file is
  // assumed unchanged, so its saved result is reused.
  project.write("node_modules/lib/index.js", "export const lib = 2;\n");
  build(project.options(Some(cache.clone())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new());

  // With the lock file changed, every module runs again.
  project.write("lock.yaml", "v2");
  let third = build(project.options(Some(cache)), plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 5);
  let clean = build(project.options(None), plugins(&[&plugin])).await;
  assert_eq!(third.files, clean.files);
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_and_emitted_files_are_done_again_on_reuse() {
  let project = basic_project();
  let (mut plugin, calls) = Recorder::new("p", Some(true));
  {
    let plugin = Arc::get_mut(&mut plugin).unwrap();
    plugin.warn = vec!["b.js"];
    plugin.emit = vec!["b.js"];
  }
  let first = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  calls.take();
  let second = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new());
  assert_eq!(second.files, first.files);
  assert!(
    second.files.iter().any(|(name, content)| name.ends_with(".txt") && content == "asset of b.js")
  );
  assert_eq!(second.logs, first.logs);
  assert!(second.logs.iter().any(|log| log.contains("TEST_WARNING warning from b.js")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reused_wasm_source_module_emits_its_asset_again() {
  let project = Project::new(&[
    ("main.js", "import source mod from './a.wasm';\nconsole.log(mod);\n"),
    ("a.wasm", "\0asm\u{1}\0\0\0"),
  ]);
  let (plugin, calls) = Recorder::new("p", Some(true));

  let clean = build(project.options(None), plugins(&[&plugin])).await;
  calls.take();

  let first = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(
    calls.take(),
    [
      "load a.wasm?phase=source",
      "load main.js",
      "resolveId ./a.wasm",
      "transform a.wasm?phase=source",
      "transform main.js",
    ]
  );

  // `builtin:source-phase-wasm` emits the asset in `load`, which the saved result replaces.
  let second = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new());
  assert_eq!(second.files, first.files);
  assert_eq!(second.files, clean.files);
  assert!(second.files.iter().any(|(name, _)| name.ends_with(".wasm")));
}

#[tokio::test(flavor = "multi_thread")]
async fn this_load_makes_the_calling_module_run_again() {
  let project = basic_project();
  let (mut plugin, calls) = Recorder::new("p", Some(true));
  Arc::get_mut(&mut plugin).unwrap().load = vec!["main.js"];
  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  calls.take();
  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(
    calls.take(),
    ["load main.js", "resolveId ./b.js", "resolveId @/c.js", "transform main.js"]
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn unresolved_imports_warn_again_on_reuse() {
  let project = Project::new(&[("main.js", "import 'missing-package';\nconsole.log(1);\n")]);
  let (plugin, calls) = Recorder::new("p", Some(true));
  let first = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  calls.take();
  let second = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new());
  assert_eq!(second.warnings, first.warnings);
  assert!(second.warnings.iter().any(|w| w.contains("missing-package")));
  assert_eq!(second.files, first.files);
}

#[tokio::test(flavor = "multi_thread")]
async fn data_url_imports_only_affect_their_importer() {
  let project = Project::new(&[
    ("main.js", "import './a.js';\nimport { b } from './b.js';\nconsole.log(b);\n"),
    ("a.js", "import 'data:text/javascript,console.log(1)';\n"),
    ("b.js", "export const b = 1;\n"),
  ]);
  let (plugin, calls) = Recorder::new("p", Some(true));
  let first = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  calls.take();
  let second = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  // `a.js` imports a data URL. The data URL plugin's `resolveId` is not cacheable, so `a.js`
  // runs again. The other modules are reused.
  assert_eq!(
    calls.take(),
    ["load a.js", "resolveId data:text/javascript,console.log(1)", "transform a.js"]
  );
  assert_eq!(second.files, first.files);
}

#[tokio::test(flavor = "multi_thread")]
async fn damaged_or_removed_cache_data_does_not_break_the_build() {
  let project = basic_project();
  let (plugin, calls) = Recorder::new("p", Some(true));
  let first = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  calls.take();

  for entry in std::fs::read_dir(project.cache_dir()).unwrap() {
    let path = entry.unwrap().path();
    let mut bytes = std::fs::read(&path).unwrap();
    for byte in bytes.iter_mut().skip(16).step_by(7) {
      *byte ^= 0x5a;
    }
    std::fs::write(&path, bytes).unwrap();
  }
  let damaged = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(damaged.files, first.files);
  calls.take();

  std::fs::remove_dir_all(project.cache_dir()).unwrap();
  let removed = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 8);
  assert_eq!(removed.files, first.files);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_write_warns_and_does_not_fail_the_build() {
  use std::os::unix::fs::PermissionsExt;
  let project = basic_project();
  std::fs::create_dir_all(project.cache_dir()).unwrap();
  std::fs::set_permissions(project.cache_dir(), std::fs::Permissions::from_mode(0o555)).unwrap();
  if std::fs::write(project.cache_dir().join("probe"), "").is_ok() {
    // Running as root: the directory is still writable.
    return;
  }
  let (plugin, _calls) = Recorder::new("p", Some(true));
  let result = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert!(result.logs.iter().any(|log| log.contains("PERSISTENT_CACHE_WRITE_FAILED")));
  std::fs::set_permissions(project.cache_dir(), std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn two_builds_can_share_one_cache_dir_at_the_same_time() {
  let project = basic_project();
  let (plugin, calls) = Recorder::new("p", Some(true));
  let (a, b) = tokio::join!(
    build(project.options(Some(project.cache())), plugins(&[&plugin])),
    build(project.options(Some(project.cache())), plugins(&[&plugin])),
  );
  assert_eq!(a.files, b.files);
  calls.take();
  let third = build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new());
  assert_eq!(third.files, a.files);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_incremental_build_saves_its_results_for_the_next_restart() {
  let project = basic_project();
  let (plugin, calls) = Recorder::new("p", Some(true));
  let mut options = project.options(Some(project.cache()));
  options.experimental.as_mut().unwrap().incremental_build = Some(true);

  let logs = Arc::new(Mutex::new(vec![]));
  let mut bundler =
    Bundler::with_plugins(with_log(options.clone(), &logs), plugins(&[&plugin])).unwrap();
  bundler.incremental_generate(rolldown_common::ScanMode::Full).await.unwrap();
  calls.take();
  project.write("b.js", "export const b = 'edited';\n");
  bundler
    .incremental_generate(rolldown_common::ScanMode::Partial(vec![project.id("b.js").into()]))
    .await
    .unwrap();
  assert_eq!(
    calls.take(),
    ["load b.js", "transform b.js"],
    "an incremental build does not read the cache"
  );
  bundler.close().await.unwrap();
  drop(bundler);

  let restarted = build(options, plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new(), "the edit was saved by the incremental build");
  assert!(restarted.files[0].1.contains("edited"));
}

#[tokio::test(flavor = "multi_thread")]
async fn module_type_from_load_is_kept() {
  #[derive(Debug)]
  struct TextLoader;
  impl Plugin for TextLoader {
    fn name(&self) -> Cow<'static, str> {
      "text-loader".into()
    }
    fn register_hook_usage(&self) -> HookUsage {
      HookUsage::Load
    }
    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
      if !args.id.ends_with(".txt") {
        return Ok(None);
      }
      let code = std::fs::read_to_string(args.id)?;
      Ok(Some(HookLoadOutput {
        code: code.into(),
        module_type: Some(ModuleType::Text),
        ..Default::default()
      }))
    }
    fn load_meta(&self) -> Option<PluginHookMeta> {
      Some(PluginHookMeta { order: None, cache: Some(true) })
    }
  }
  let project = Project::new(&[
    ("main.js", "import text from './a.txt';\nconsole.log(text);\n"),
    ("a.txt", "hello"),
  ]);
  let plugins: Vec<SharedPluginable> = vec![TextLoader::new_shared(TextLoader)];
  let first = build(project.options(Some(project.cache())), plugins.clone()).await;
  let second = build(project.options(Some(project.cache())), plugins).await;
  assert_eq!(second.files, first.files);
  assert!(second.files[0].1.contains("hello"));
}

#[tokio::test(flavor = "multi_thread")]
async fn assume_cacheable_hooks_does_not_turn_on_the_unsafe_inner_hooks() {
  let project = Project::new(&[
    ("main.js", "import './a.js';\nimport { b } from './b.js';\nconsole.log(b);\n"),
    ("a.js", "import x from 'data:text/javascript,export default 1';\nconsole.log(x);\n"),
    ("b.js", "export const b = 1;\n"),
  ]);
  let (plugin, calls) = Recorder::new("p", None);
  let cache = CacheOptions {
    assume_cacheable_hooks: Some(rolldown::AssumeCacheableHooks {
      resolve_id: Some(true),
      load: Some(true),
      transform: Some(true),
    }),
    ..project.cache()
  };
  let first = build(project.options(Some(cache.clone())), plugins(&[&plugin])).await;
  calls.take();
  // Before the data URL plugin set `cache: Some(false)`, this build failed to load the data URL
  // module.
  let second = build(project.options(Some(cache)), plugins(&[&plugin])).await;
  assert_eq!(
    calls.take(),
    ["load a.js", "resolveId data:text/javascript,export default 1", "transform a.js"]
  );
  assert_eq!(second.files, first.files);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caught_emit_error_is_not_replayed() {
  #[derive(Debug)]
  struct BadEmit;
  impl Plugin for BadEmit {
    fn name(&self) -> Cow<'static, str> {
      "bad-emit".into()
    }
    fn register_hook_usage(&self) -> HookUsage {
      HookUsage::Transform
    }
    async fn transform(
      &self,
      ctx: SharedTransformPluginContext,
      _args: &HookTransformArgs<'_>,
    ) -> HookTransformReturn {
      // An invalid name: the emit fails, and the plugin ignores the error.
      let _ = ctx.emit_file(
        EmittedAsset {
          name: Some("../outside.txt".into()),
          source: StrOrBytes::Str("x".into()),
          ..Default::default()
        },
        None,
        None,
      );
      Ok(None)
    }
    fn transform_meta(&self) -> Option<PluginHookMeta> {
      Some(PluginHookMeta { order: None, cache: Some(true) })
    }
  }
  let project = basic_project();
  let first =
    build(project.options(Some(project.cache())), vec![BadEmit::new_shared(BadEmit)]).await;
  let second =
    build(project.options(Some(project.cache())), vec![BadEmit::new_shared(BadEmit)]).await;
  assert_eq!(second.files, first.files);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_module_format_of_an_id_with_a_query_is_kept() {
  /// Loads an id with a query from the file without the query, as Vite does.
  #[derive(Debug)]
  struct QueryLoader;
  impl Plugin for QueryLoader {
    fn name(&self) -> Cow<'static, str> {
      "query-loader".into()
    }
    fn register_hook_usage(&self) -> HookUsage {
      HookUsage::Load
    }
    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
      let Some((path, _)) = args.id.split_once('?') else { return Ok(None) };
      Ok(Some(HookLoadOutput { code: std::fs::read_to_string(path)?.into(), ..Default::default() }))
    }
    fn load_meta(&self) -> Option<PluginHookMeta> {
      Some(PluginHookMeta { order: None, cache: Some(true) })
    }
  }
  let project = Project::new(&[
    ("main.js", "import x from './b.mjs?v=1';\nconsole.log(x);\n"),
    ("b.mjs", "import c from './c.cjs';\nexport default c;\n"),
    ("c.cjs", "module.exports = { a: 1 };\n"),
  ]);
  let plugins = || vec![QueryLoader::new_shared(QueryLoader)];
  let clean = build(project.options(None), plugins()).await;
  build(project.options(Some(project.cache())), plugins()).await;
  // `main.js` is reused. The format of `./b.mjs?v=1` comes from its path without the query, as
  // the built-in resolver gives it.
  let second = build(project.options(Some(project.cache())), plugins()).await;
  assert_eq!(second.files, clean.files);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_dependency_that_changes_while_the_bundler_runs_turns_the_cache_off() {
  let project = basic_project();
  project.write("rolldown.config.js", "export default { banner: 'A' }");
  let (plugin, calls) = Recorder::new("p", Some(true));
  let cache =
    CacheOptions { build_dependencies: Some(vec!["rolldown.config.js".into()]), ..project.cache() };
  let logs = Arc::new(Mutex::new(vec![]));
  let options = with_log(project.options(Some(cache)), &logs);

  let mut bundler = Bundler::with_plugins(options.clone(), plugins(&[&plugin])).unwrap();
  bundler.generate().await.unwrap();
  calls.take();
  // The config changes, but this bundler still uses the options and plugins it was made with.
  project.write("rolldown.config.js", "export default { banner: 'B' }");
  bundler.generate().await.unwrap();
  assert_eq!(calls.take().len(), 8, "the cache is off for this bundler");
  bundler.close().await.unwrap();
  drop(bundler);

  // A restart with the new config finds nothing that the old config saved under its key.
  build(options, plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 8);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_on_log_fails_a_build_that_reuses_a_native_log() {
  let project = basic_project();
  let (mut plugin, calls) = Recorder::new("p", Some(true));
  Arc::get_mut(&mut plugin).unwrap().warn = vec!["b.js"];
  let failing_on_log = || {
    OnLog::new(Arc::new(|_level: LogLevel, _log| {
      Box::pin(async { Err(anyhow::anyhow!("onLog turned the warning into an error")) })
    }))
  };
  let options =
    BundlerOptions { on_log: Some(failing_on_log()), ..project.options(Some(project.cache())) };
  let mut bundler = Bundler::with_plugins(options.clone(), plugins(&[&plugin])).unwrap();
  assert!(bundler.generate().await.is_err(), "a failing onLog of a native log fails the build");
  bundler.close().await.unwrap();
  calls.take();
  let mut bundler = Bundler::with_plugins(options, plugins(&[&plugin])).unwrap();
  assert!(bundler.generate().await.is_err(), "the same holds when the log is replayed");
  bundler.close().await.unwrap();
  assert_eq!(calls.take(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn watch_mode_is_an_input_of_key_1() {
  let project = basic_project();
  let (plugin, calls) = Recorder::new("p", Some(true));
  let in_watch_mode = CacheOptions { watch_mode: Some(true), ..project.cache() };
  build(project.options(Some(in_watch_mode.clone())), plugins(&[&plugin])).await;
  calls.take();
  build(project.options(Some(project.cache())), plugins(&[&plugin])).await;
  assert_eq!(calls.take().len(), 8, "results saved in watch mode are not reused outside it");
  build(project.options(Some(in_watch_mode)), plugins(&[&plugin])).await;
  assert_eq!(calls.take(), Vec::<String>::new());
}

/// A Rust plugin that keeps module meta. `resolve_id` sets a value for the module that `./b.js`
/// resolves to. `transform` sets a value for its own module. `build_end` reads the values of
/// the modules of the build into `seen`. `transform_ast` and `module_parsed` of `a.js` read into
/// `reads` what the task of `a.js` set.
#[derive(Debug, Clone, Default)]
struct MetaPlugin {
  calls: Arc<Calls>,
  seen: Arc<Mutex<Vec<String>>>,
  reads: Arc<Calls>,
  /// Module ids that `build_end` also reads directly, in the build or not.
  probes: Vec<String>,
}

impl MetaPlugin {
  const RESOLVED_BY: &'static str = "meta-plugin:resolved-by";
  const TRANSFORMED: &'static str = "meta-plugin:transformed";

  fn shared(&self) -> Vec<SharedPluginable> {
    vec![<Self as Plugin>::new_shared(self.clone())]
  }

  fn seen(&self) -> Vec<String> {
    self.seen.lock().unwrap().clone()
  }

  /// Only for `a.js`: the reads of another module task depend on the order of the tasks.
  fn read_in_task_of_a(&self, ctx: &PluginContext, hook: &str, id: &str) {
    if Recorder::file_name(id) != "a.js" {
      return;
    }
    let b = Path::new(id).with_file_name("b.js");
    self.reads.push(format!(
      "{hook}: resolved-by of b.js {:?}, transformed of a.js {:?}",
      ctx.get_module_meta(&b.to_string_lossy(), Self::RESOLVED_BY).as_deref(),
      ctx.get_module_meta(id, Self::TRANSFORMED).as_deref(),
    ));
  }
}

impl Plugin for MetaPlugin {
  fn name(&self) -> Cow<'static, str> {
    "meta-plugin".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId
      | HookUsage::Transform
      | HookUsage::TransformAst
      | HookUsage::ModuleParsed
      | HookUsage::BuildEnd
  }

  async fn resolve_id(
    &self,
    ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    if let (Some(importer), "./b.js") = (args.importer, args.specifier) {
      self.calls.push(format!("resolveId {}", args.specifier));
      let resolved = Path::new(importer).with_file_name("b.js");
      ctx.set_module_meta(
        &resolved.to_string_lossy(),
        Self::RESOLVED_BY,
        Recorder::file_name(importer).as_bytes(),
      );
    }
    Ok(None)
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn transform(
    &self,
    ctx: SharedTransformPluginContext,
    args: &HookTransformArgs<'_>,
  ) -> HookTransformReturn {
    if args.id.starts_with('\0') {
      return Ok(None);
    }
    self.calls.push(format!("transform {}", Recorder::file_name(args.id)));
    // Not text: a value is bytes.
    let length = u8::try_from(args.code.len()).unwrap_or(u8::MAX);
    ctx.set_module_meta(args.id, Self::TRANSFORMED, vec![0, 255, length]);
    Ok(None)
  }

  fn transform_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn transform_ast(
    &self,
    ctx: &PluginContext,
    args: HookTransformAstArgs<'_>,
  ) -> HookTransformAstReturn {
    self.read_in_task_of_a(ctx, "transform_ast", args.id);
    Ok(args.ast)
  }

  async fn module_parsed(
    &self,
    ctx: &PluginContext,
    module_info: Arc<ModuleInfo>,
    _normal_module: &NormalModule,
  ) -> HookNoopReturn {
    self.read_in_task_of_a(ctx, "module_parsed", &module_info.id);
    Ok(())
  }

  async fn build_end(
    &self,
    ctx: &PluginContext,
    _args: Option<&HookBuildEndArgs<'_>>,
  ) -> HookNoopReturn {
    let mut seen = vec![];
    for key in [Self::RESOLVED_BY, Self::TRANSFORMED] {
      let mut ids = ctx.module_ids_with_meta(key);
      assert_eq!(ids.len(), ctx.count_modules_with_meta(key));
      ids.sort();
      for id in ids {
        let value = ctx.get_module_meta(&id, key).expect("a listed module has the key");
        seen.push(format!("{key} {} {:?}", Recorder::file_name(&id), &*value));
      }
    }
    for id in &self.probes {
      let value = ctx.get_module_meta(id, Self::TRANSFORMED);
      seen.push(format!("probe {} {:?}", Recorder::file_name(id), value.as_deref()));
    }
    *self.seen.lock().unwrap() = seen;
    Ok(())
  }
}

fn meta_project() -> Project {
  Project::new(&[
    ("main.js", "import './a.js';\n"),
    ("a.js", "import './b.js';\nconsole.log('a');\n"),
    ("b.js", "console.log('b');\n"),
  ])
}

#[tokio::test(flavor = "multi_thread")]
async fn the_meta_of_a_rust_plugin_is_set_again_on_reuse() {
  let project = meta_project();
  let plugin = MetaPlugin::default();
  let options = || project.options(Some(project.cache()));

  build(options(), plugin.shared()).await;
  assert_eq!(
    plugin.calls.take(),
    ["resolveId ./b.js", "transform a.js", "transform b.js", "transform main.js"]
  );
  let first = plugin.seen();
  assert_eq!(
    first,
    [
      "meta-plugin:resolved-by b.js [97, 46, 106, 115]",
      "meta-plugin:transformed a.js [0, 255, 35]",
      "meta-plugin:transformed b.js [0, 255, 18]",
      "meta-plugin:transformed main.js [0, 255, 17]",
    ]
  );

  // Each build has a new bundler, so every value of this build comes from a saved result. The
  // value that the `resolve_id` call of `a.js` set for `b.js` is in the saved result of `a.js`.
  build(options(), plugin.shared()).await;
  assert_eq!(plugin.calls.take(), Vec::<String>::new());
  assert_eq!(plugin.seen(), first);

  // `a.js` no longer imports `b.js`: its saved result is not found, so nothing sets a value
  // for `b.js`.
  project.write("a.js", "console.log('a');\n");
  build(options(), plugin.shared()).await;
  assert_eq!(plugin.calls.take(), ["transform a.js"]);
  let edited = plugin.seen();
  assert_eq!(
    edited,
    ["meta-plugin:transformed a.js [0, 255, 18]", "meta-plugin:transformed main.js [0, 255, 17]"]
  );

  build(project.options(None), plugin.shared()).await;
  assert_eq!(plugin.seen(), edited, "the same as a build without the cache");
}

/// Without the cache, the resolve hooks of a module run after its `transform_ast` hook and
/// before its `module_parsed` hook. So `transform_ast` of `a.js` does not see the value that
/// `resolve_id` sets for `b.js`.
#[tokio::test(flavor = "multi_thread")]
async fn a_value_from_resolve_id_is_set_again_after_transform_ast() {
  let project = meta_project();
  let plugin = MetaPlugin::default();
  let expected = [
    "module_parsed: resolved-by of b.js Some([97, 46, 106, 115]), transformed of a.js Some([0, 255, 35])",
    "transform_ast: resolved-by of b.js None, transformed of a.js Some([0, 255, 35])",
  ];

  build(project.options(None), plugin.shared()).await;
  assert_eq!(plugin.reads.take(), expected, "without the cache");
  plugin.calls.take();

  build(project.options(Some(project.cache())), plugin.shared()).await;
  assert_eq!(plugin.reads.take(), expected, "the hooks ran");
  assert_eq!(plugin.calls.take().len(), 4);

  build(project.options(Some(project.cache())), plugin.shared()).await;
  assert_eq!(plugin.reads.take(), expected, "reuse");
  assert_eq!(plugin.calls.take(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_meta_of_a_rust_plugin_stays_between_the_builds_of_one_bundler() {
  for cache in [false, true] {
    let project = meta_project();
    let plugin = MetaPlugin { probes: vec![project.id("b.js")], ..Default::default() };
    let options = project.options(cache.then(|| project.cache()));
    let mut bundler = Bundler::with_plugins(options, plugin.shared()).unwrap();

    bundler.generate().await.unwrap();
    assert_eq!(
      plugin.seen(),
      [
        "meta-plugin:resolved-by b.js [97, 46, 106, 115]",
        "meta-plugin:transformed a.js [0, 255, 35]",
        "meta-plugin:transformed b.js [0, 255, 18]",
        "meta-plugin:transformed main.js [0, 255, 17]",
        "probe b.js Some([0, 255, 18])",
      ]
    );

    project.write("a.js", "console.log('edited');\n");
    bundler.generate().await.unwrap();
    assert_eq!(
      plugin.seen(),
      [
        // The new value replaced the old one.
        "meta-plugin:transformed a.js [0, 255, 23]",
        "meta-plugin:transformed main.js [0, 255, 17]",
        // `b.js` is not a module of this build. Its value is still there.
        "probe b.js Some([0, 255, 18])",
      ],
      "cache: {cache}"
    );
    bundler.close().await.unwrap();
  }
}

/// These builtin plugins have hooks without a filter, which are called for every module.
#[tokio::test(flavor = "multi_thread")]
async fn builtin_plugins_keep_modules_cacheable() {
  use rolldown_plugin_esm_external_require::EsmExternalRequirePlugin;
  use rolldown_plugin_inject::{InjectPlugin, InjectPluginOptions};
  use rolldown_plugin_replace::ReplacePlugin;
  use rolldown_utils::pattern_filter::StringOrRegex;

  let builtin = |name: &str| -> SharedPluginable {
    match name {
      "replace" => ReplacePlugin::new_shared(
        ReplacePlugin::new(std::iter::once(("__X__".to_string(), "1".to_string())).collect())
          .unwrap(),
      ),
      "inject" => InjectPlugin::new_shared(InjectPlugin::new(InjectPluginOptions {
        injects: vec![rolldown_common::InjectImport::named(
          "x".into(),
          Some("$x".into()),
          "./b.js".into(),
        )],
        include: vec![],
        exclude: vec![],
        cwd: None,
      })),
      _ => EsmExternalRequirePlugin::new_shared(EsmExternalRequirePlugin {
        external: vec![StringOrRegex::String("node:fs".into())],
        skip_duplicate_check: true,
      }),
    }
  };
  for name in ["replace", "inject", "esm_external_require"] {
    let project = basic_project();
    let (plugin, calls) = Recorder::new("p", Some(true));
    let with_builtin = || {
      let mut list = plugins(&[&plugin]);
      list.push(builtin(name));
      list
    };
    build(project.options(Some(project.cache())), with_builtin()).await;
    calls.take();
    build(project.options(Some(project.cache())), with_builtin()).await;
    assert_eq!(calls.take(), Vec::<String>::new(), "{name}: no hook of a saved module runs again");
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_resolve_target_is_resolved_again() {
  let project = Project::new(&[
    ("main.js", "import { b } from './b';\nconsole.log(b);\n"),
    ("b.js", "export const b = 'js';\n"),
  ]);
  build(project.options(Some(project.cache())), vec![]).await;
  project.remove("b.js");
  project.write("b.ts", "export const b: string = 'ts';\n");
  // `main.js` saved `./b` as `b.js`, which no longer exists.
  let warm = build(project.options(Some(project.cache())), vec![]).await;
  let clean = build(project.options(None), vec![]).await;
  assert_eq!(warm.files, clean.files);
}

/// As in watch mode: the next build of one bundler is a full scan, which reads saved results.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_resolve_target_is_resolved_again_in_the_next_build_of_one_bundler() {
  let project = Project::new(&[
    ("main.js", "import { b } from './b';\nconsole.log(b);\n"),
    ("b.js", "export const b = 'js';\n"),
  ]);
  let mut bundler = Bundler::with_plugins(project.options(Some(project.cache())), vec![]).unwrap();
  bundler.generate().await.unwrap();
  project.remove("b.js");
  project.write("b.ts", "export const b: string = 'ts';\n");
  bundler.clear_resolver_cache();
  let output = bundler.generate().await.expect("the build should resolve `./b` again");
  bundler.close().await.unwrap();
  let code: String =
    output.assets.iter().map(|asset| String::from_utf8_lossy(asset.content_as_bytes())).collect();
  assert!(code.contains("\"ts\""), "{code}");
}

/// Resolves `virtual-target` to a path with no file, and loads that path.
#[derive(Debug)]
struct PathWithoutFile {
  path: String,
}

impl Plugin for PathWithoutFile {
  fn name(&self) -> Cow<'static, str> {
    "path-without-file".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    Ok(
      (args.specifier == "virtual-target")
        .then(|| HookResolveIdOutput { id: self.path.as_str().into(), ..Default::default() }),
    )
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    Ok((args.id == self.path).then(|| HookLoadOutput {
      code: "export const v = 'generated';\n".into(),
      ..Default::default()
    }))
  }

  fn load_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resolve_target_that_was_never_a_file_keeps_the_saved_result() {
  let project =
    Project::new(&[("main.js", "import { v } from 'virtual-target';\nconsole.log(v);\n")]);
  let (recorder, calls) = Recorder::new("p", Some(true));
  let with_target = || {
    let mut list = plugins(&[&recorder]);
    list.push(PathWithoutFile::new_shared(PathWithoutFile {
      path: project.path("generated.js").to_string_lossy().into_owned(),
    }));
    list
  };
  build(project.options(Some(project.cache())), with_target()).await;
  calls.take();
  build(project.options(Some(project.cache())), with_target()).await;
  let main_calls: Vec<String> =
    calls.take().into_iter().filter(|call| call.contains("main.js")).collect();
  assert_eq!(main_calls, Vec::<String>::new(), "`main.js` reuses its saved result");
}

/// How a file changes during the first build of a test of "Changes during a build".
#[derive(Debug, Clone, Copy)]
enum Change {
  /// The `transform` hook of `b.js` reads `theme.json`, rewrites it, and then registers it.
  RewriteBeforeRegister,
  /// The `transform` hook of `b.js` registers and reads `theme.json`. Then the file is rewritten
  /// with an old `mtime`, so the `mtime` check does not see the change. The size changes.
  RewriteWithOldMtime,
  /// As `RewriteWithOldMtime`, but the size and the `mtime` stay exactly the same, so only the
  /// `ctime` shows the change.
  #[cfg(unix)]
  RewriteSameSizeWithOldMtime,
  /// The `transform` hook of `main.js` registers and reads `b.js`, and rewrites it with an old
  /// `mtime`. Then the module task of `b.js` reads `b.js` again for its module key.
  RewriteModuleFileWithOldMtime,
  /// The `load` hook of `b.js` rewrites `b.js` after Rolldown read it for the module key, then
  /// reads it.
  LoadRewritesModule,
}

impl Change {
  /// The module whose hook makes the change, the changed file, and its old and new contents.
  fn files(self) -> (&'static str, &'static str, &'static str, &'static str) {
    match self {
      Change::RewriteBeforeRegister | Change::RewriteWithOldMtime => {
        ("b.js", "theme.json", "red", "blue")
      }
      #[cfg(unix)]
      Change::RewriteSameSizeWithOldMtime => ("b.js", "theme.json", "red", "tan"),
      Change::RewriteModuleFileWithOldMtime => {
        ("main.js", "b.js", "export const b = 'b';\n", "export const b = 'changed';\n")
      }
      Change::LoadRewritesModule => {
        ("b.js", "b.js", "export const b = 'b';\n", "export const b = 'changed';\n")
      }
    }
  }
}

#[derive(Debug, Clone)]
struct Changer {
  change: Change,
  dir: PathBuf,
  /// The change happens once, in the first call.
  pending: Arc<AtomicBool>,
  calls: Arc<Calls>,
}

impl Changer {
  /// Writes the new contents. A write that the `mtime` check must see gets an `mtime` clearly
  /// after the start of the scan, because some file systems take the `mtime` from a clock that
  /// runs behind the system clock.
  fn rewrite(&self) {
    let (_, file, _, new) = self.change.files();
    let path = self.dir.join(file);
    #[cfg(unix)]
    let before = std::fs::metadata(&path).and_then(|metadata| metadata.modified()).unwrap();
    #[cfg(unix)]
    let ctime_before = ctime(&path);
    std::fs::write(&path, new).unwrap();
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    match self.change {
      Change::RewriteWithOldMtime | Change::RewriteModuleFileWithOldMtime => set_old_mtime(&path),
      #[cfg(unix)]
      Change::RewriteSameSizeWithOldMtime => {
        // The same `mtime` as before, to the nanosecond. On Linux, the `ctime` comes from a coarse
        // clock, so the write can get the `ctime` of the fixture write. Then nothing can show the
        // change. Set the `mtime` again until the `ctime` is another one.
        file.set_modified(before).unwrap();
        for _ in 0..1000 {
          if ctime(&path) != ctime_before {
            break;
          }
          std::thread::sleep(Duration::from_millis(1));
          file.set_modified(before).unwrap();
        }
        assert_ne!(ctime(&path), ctime_before, "the rewrite should change the ctime");
      }
      _ => file.set_modified(SystemTime::now() + Duration::from_secs(1)).unwrap(),
    }
  }
}

impl Plugin for Changer {
  fn name(&self) -> Cow<'static, str> {
    "changer".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Load | HookUsage::Transform
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    let (module, ..) = self.change.files();
    if !matches!(self.change, Change::LoadRewritesModule) || Recorder::file_name(args.id) != module
    {
      return Ok(None);
    }
    self.calls.push(format!("load {module}"));
    if self.pending.swap(false, Ordering::Relaxed) {
      self.rewrite();
    }
    let code = std::fs::read_to_string(args.id).unwrap();
    Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }))
  }

  fn load_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn transform(
    &self,
    ctx: SharedTransformPluginContext,
    args: &HookTransformArgs<'_>,
  ) -> HookTransformReturn {
    let (module, file, ..) = self.change.files();
    if matches!(self.change, Change::LoadRewritesModule) || Recorder::file_name(args.id) != module {
      return Ok(None);
    }
    self.calls.push(format!("transform {module}"));
    let path = self.dir.join(file);
    let pending = self.pending.swap(false, Ordering::Relaxed);
    if matches!(self.change, Change::RewriteBeforeRegister) {
      let content = std::fs::read_to_string(&path).unwrap();
      if pending {
        self.rewrite();
      }
      ctx.add_watch_file(&path.to_string_lossy());
      return Ok(Some(HookTransformOutput {
        code: Some(format!("{}\nconsole.log({content:?});\n", args.code)),
        ..Default::default()
      }));
    }
    ctx.add_watch_file(&path.to_string_lossy());
    let content = std::fs::read_to_string(&path).unwrap();
    if pending {
      self.rewrite();
    }
    Ok(Some(HookTransformOutput {
      code: Some(format!("{}\nconsole.log({content:?});\n", args.code)),
      ..Default::default()
    }))
  }

  fn transform_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }
}

/// Verification case 7 of Restart Validation. Returns whether the first build saved a result for
/// the module whose hook made the change.
async fn first_build_with_a_change(change: Change) -> bool {
  let project = basic_project();
  let (_, file, old, _) = change.files();
  project.write(file, old);
  let calls = Arc::new(Calls::default());
  let changer = |pending: bool, calls: &Arc<Calls>| {
    vec![Changer::new_shared(Changer {
      change,
      // The real path, as module ids are: `main.js` registers `b.js` with the id of `b.js`.
      dir: dunce::canonicalize(project.path("")).unwrap(),
      pending: Arc::new(AtomicBool::new(pending)),
      calls: Arc::clone(calls),
    })]
  };
  let clean = async || build(project.options(None), changer(false, &Arc::default())).await.files;

  let logs = Arc::new(Mutex::new(vec![]));
  let options = with_log(project.options(Some(project.cache())), &logs);
  let mut bundler = Bundler::with_plugins(options, changer(true, &calls)).unwrap();
  bundler.generate().await.unwrap();
  // The changed file gets an old `mtime`, so that the next builds save results.
  set_old_mtime(&project.path(file));

  // As in watch mode, a second full scan of the same bundler.
  let output = bundler.generate().await.unwrap();
  bundler.close().await.unwrap();
  // Dropping the bundler waits for the cache write.
  drop(bundler);
  let mut second: Vec<(String, String)> = output
    .assets
    .iter()
    .map(|asset| {
      (asset.filename().to_string(), String::from_utf8_lossy(asset.content_as_bytes()).into())
    })
    .collect();
  second.sort();
  calls.take();
  assert_eq!(second, clean().await, "the second build of one bundler");

  let restart = build(project.options(Some(project.cache())), changer(false, &calls)).await;
  assert_eq!(calls.take(), Vec::<String>::new(), "the second build saved a result");
  assert_eq!(restart.files, clean().await, "the build after a restart");

  // With the old contents again, only a result saved by the first build can be found.
  project.write(file, old);
  let old_contents = build(project.options(Some(project.cache())), changer(false, &calls)).await;
  assert_eq!(old_contents.files, clean().await, "the build with the old contents");
  calls.take().is_empty()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dependency_that_changes_before_it_is_registered_stops_the_save() {
  assert!(!first_build_with_a_change(Change::RewriteBeforeRegister).await);
}

/// The size and the `ctime` at the registration differ from those in `finish`, also though the
/// `mtime` is old.
#[tokio::test(flavor = "multi_thread")]
async fn a_dependency_that_changes_after_it_is_registered_stops_the_save() {
  assert!(!first_build_with_a_change(Change::RewriteWithOldMtime).await);
}

/// Only the `ctime` shows the change. Windows has no `ctime` in std, so there the change is missed.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_same_size_change_with_an_old_mtime_after_the_registration_stops_the_save() {
  assert!(!first_build_with_a_change(Change::RewriteSameSizeWithOldMtime).await);
}

/// The module task of `b.js` reads `b.js` again for the module key, after `main.js` registered it.
#[tokio::test(flavor = "multi_thread")]
async fn a_module_file_that_another_module_registered_and_that_changes_stops_the_save() {
  assert!(!first_build_with_a_change(Change::RewriteModuleFileWithOldMtime).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_module_file_that_changes_before_load_reads_it_stops_the_save() {
  assert!(!first_build_with_a_change(Change::LoadRewritesModule).await);
}

#[derive(Debug)]
struct WriteOnLoadPlugin {
  target: PathBuf,
  write_file: bool,
}

impl Plugin for WriteOnLoadPlugin {
  fn name(&self) -> Cow<'static, str> {
    "write-on-load".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { cache: Some(true), ..Default::default() })
  }

  fn load_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { cache: Some(true), ..Default::default() })
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    if args.specifier == "./trigger" {
      return Ok(Some(HookResolveIdOutput {
        id: self.target.to_string_lossy().into_owned().into(),
        ..Default::default()
      }));
    }
    Ok(None)
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    if Path::new(args.id) == self.target {
      if self.write_file {
        std::fs::write(&self.target, "export const v = 'from-js';\n").unwrap();
        set_old_mtime(&self.target);
      }
      return Ok(Some(HookLoadOutput {
        code: "import './consumer.js';\nexport const v = 'from-js';\n".into(),
        ..Default::default()
      }));
    }
    Ok(None)
  }
}

/// A negative `is_file` check early in a scan must not be cached if a plugin creates that file
/// later in the same scan; otherwise the saved resolution omits the existence check on reuse.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_written_later_in_a_scan_is_still_checked_on_reuse() {
  let project = Project::new(&[
    ("main.js", "import './trigger';\n"),
    ("consumer.js", "import { v } from './gen';\nconsole.log(v);\n"),
  ]);
  let gen_js = PathBuf::from(project.id("gen.js"));

  // Build 1: `main.js` resolves `./trigger` -> `gen.js` before `gen.js` exists (`is_file` is
  // false). `load` of `gen.js` then writes `gen.js` to disk and imports `consumer.js`, which
  // resolves `./gen` -> `gen.js` after it exists and must save `is_file: true`.
  let first = build(
    project.options(Some(project.cache())),
    vec![WriteOnLoadPlugin::new_shared(WriteOnLoadPlugin {
      target: gen_js.clone(),
      write_file: true,
    })],
  )
  .await;
  assert!(first.files[0].1.contains("from-js"), "{:?}", first.files);

  // Build 2: replace `gen.js` with `gen.ts`. `consumer.js` must detect that `gen.js` is gone
  // and re-resolve `./gen` to `gen.ts`.
  project.remove("gen.js");
  project.write("gen.ts", "export const v: string = 'from-ts';\n");

  let second = build(
    project.options(Some(project.cache())),
    vec![WriteOnLoadPlugin::new_shared(WriteOnLoadPlugin { target: gen_js, write_file: false })],
  )
  .await;
  let clean = build(
    project.options(None),
    vec![WriteOnLoadPlugin::new_shared(WriteOnLoadPlugin {
      target: PathBuf::from(project.id("gen.js")),
      write_file: false,
    })],
  )
  .await;
  assert!(second.files[0].1.contains("from-ts"), "{:?}", second.files);
  assert_eq!(second.files, clean.files);
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
  std::fs::create_dir_all(dst).unwrap();
  for entry in std::fs::read_dir(src).unwrap() {
    let entry = entry.unwrap();
    let from = entry.path();
    let to = dst.join(entry.file_name());
    if entry.file_type().unwrap().is_dir() {
      copy_dir_recursive(&from, &to);
    } else {
      std::fs::copy(&from, &to).unwrap();
    }
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn moved_project_reuses_cache_and_relocates_paths() {
  use rolldown_common::{ResolveOptions, TsConfig};

  let files = [
    ("package.json", r#"{"name":"portable-test","type":"module"}"#),
    ("tsconfig.app.json", r#"{"compilerOptions":{"target":"ES2022"}}"#),
    ("theme.json", "orange"),
    ("main.js", "import { a } from '@/a.js';\nconsole.log(a);\n"),
    ("src/a.js", "import { b } from './b.js';\nexport const a = b + '!';\n"),
    ("src/b.js", "export const b = 'hello';\n"),
  ];
  let project_a = Project::new(&files);
  let project_b = Project::new(&files);

  let make_options = |project: &Project, cache: Option<CacheOptions>| {
    let root = dunce::canonicalize(&project.dir).unwrap();
    let mut options = project.options(cache);
    options.preserve_modules_root = Some("src".into());
    options.tsconfig = Some(TsConfig::Manual(root.join("tsconfig.app.json")));
    options.resolve = Some(ResolveOptions {
      alias: Some(vec![("@".into(), vec![Some(root.join("src").to_string_lossy().into_owned())])]),
      ..Default::default()
    });
    options
  };
  let make_cache = || CacheOptions {
    dir: ".cache".into(),
    build_dependencies: Some(vec!["package.json".into()]),
    ..Default::default()
  };

  let (mut plugin_a, calls_a) = Recorder::new("p", Some(true));
  Arc::make_mut(&mut plugin_a)
    .watch
    .push(("b.js", dunce::canonicalize(&project_a.dir).unwrap().join("theme.json")));
  let cold = build(make_options(&project_a, Some(make_cache())), plugins(&[&plugin_a])).await;
  assert_ne!(calls_a.take(), Vec::<String>::new());

  // Copy only the cache directory into a completely different checkout path.
  copy_dir_recursive(&project_a.cache_dir(), &project_b.cache_dir());

  let (mut plugin_b, calls_b) = Recorder::new("p", Some(true));
  Arc::make_mut(&mut plugin_b)
    .watch
    .push(("b.js", dunce::canonicalize(&project_b.dir).unwrap().join("theme.json")));
  let mut bundler_b =
    Bundler::with_plugins(make_options(&project_b, Some(make_cache())), plugins(&[&plugin_b]))
      .unwrap();
  let warm_output = bundler_b.generate().await.unwrap();
  let watch_files: Vec<String> =
    bundler_b.watch_files().files().into_iter().map(|p| p.to_string()).collect();
  bundler_b.close().await.unwrap();
  let mut warm_files: Vec<(String, String)> = warm_output
    .assets
    .iter()
    .map(|asset| {
      (asset.filename().to_string(), String::from_utf8_lossy(asset.content_as_bytes()).into())
    })
    .collect();
  warm_files.sort();
  assert_eq!(
    calls_b.take(),
    Vec::<String>::new(),
    "moved project should reuse every cached module without re-running hooks"
  );
  assert_eq!(warm_files, cold.files);
  assert!(
    watch_files.contains(&project_b.id("theme.json")),
    "watched dependency should be relocated to the new cwd: {watch_files:?}"
  );
  assert!(
    !watch_files.iter().any(|p| p.contains(&project_a.id(""))),
    "relocated watch files must not retain the original cwd: {watch_files:?}"
  );

  // Editing the watched dependency in project B must invalidate only `b.js`.
  project_b.write("theme.json", "blue");
  let after_edit = build(make_options(&project_b, Some(make_cache())), plugins(&[&plugin_b])).await;
  let edit_calls = calls_b.take();
  assert!(edit_calls.iter().any(|c| c.contains("b.js")), "{edit_calls:?}");
  assert!(!edit_calls.iter().any(|c| c.contains("main.js")), "{edit_calls:?}");
  let clean = build(make_options(&project_b, None), plugins(&[&plugin_b])).await;
  assert_eq!(after_edit.files, clean.files);
}

#[derive(Debug)]
struct SourcemapPlugin {
  calls: Arc<Calls>,
}

impl Plugin for SourcemapPlugin {
  fn name(&self) -> Cow<'static, str> {
    "sourcemap-plugin".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Transform
  }

  fn transform_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn transform(
    &self,
    _ctx: SharedTransformPluginContext,
    args: &HookTransformArgs<'_>,
  ) -> HookTransformReturn {
    if args.id.starts_with('\0') {
      return Ok(None);
    }
    self.calls.push(format!("transform {}", args.id));
    let mut builder = rolldown_sourcemap::SourceMapBuilder::default();
    let src_id = builder.set_source_and_content(args.id, args.code);
    builder.add_token(0, 0, 0, 0, Some(src_id), None);
    Ok(Some(HookTransformOutput {
      code: Some(format!("{}\n", args.code)),
      map: rolldown::plugin::HookTransformOutputMap::Sourcemap(Box::new(
        builder.into_sourcemap().into_owned(),
      )),
      ..Default::default()
    }))
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn moved_project_relocates_sourcemap_sources() {
  use rolldown_common::SourceMapType;

  let files = [
    ("main.js", "import { x } from './a.js';\nconsole.log(x);\n"),
    ("a.js", "export const x = 42;\n"),
  ];
  let project_a = Project::new(&files);
  let project_b = Project::new(&files);

  let make_options = |project: &Project, cache: Option<CacheOptions>| {
    let mut options = project.options(cache);
    options.sourcemap = Some(SourceMapType::File);
    options
  };

  let calls_a = Arc::new(Calls::default());
  build(
    make_options(&project_a, Some(project_a.cache())),
    vec![SourcemapPlugin::new_shared(SourcemapPlugin { calls: Arc::clone(&calls_a) })],
  )
  .await;
  assert_ne!(calls_a.take(), Vec::<String>::new());

  copy_dir_recursive(&project_a.cache_dir(), &project_b.cache_dir());

  let calls_b = Arc::new(Calls::default());
  let warm = build(
    make_options(&project_b, Some(project_b.cache())),
    vec![SourcemapPlugin::new_shared(SourcemapPlugin { calls: Arc::clone(&calls_b) })],
  )
  .await;
  assert_eq!(calls_b.take(), Vec::<String>::new(), "moved project should reuse cached sourcemaps");

  let clean = build(
    make_options(&project_b, None),
    vec![SourcemapPlugin::new_shared(SourcemapPlugin { calls: Arc::new(Calls::default()) })],
  )
  .await;
  assert_eq!(warm.files, clean.files);
}

/// Embeds the absolute module path into `b.js`, while leaving other modules portable.
#[derive(Debug)]
struct CwdEmbeddingPlugin {
  calls: Arc<Calls>,
}

impl Plugin for CwdEmbeddingPlugin {
  fn name(&self) -> Cow<'static, str> {
    "cwd-embedding-plugin".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Transform
  }

  fn transform_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn transform(
    &self,
    _ctx: SharedTransformPluginContext,
    args: &HookTransformArgs<'_>,
  ) -> HookTransformReturn {
    if args.id.starts_with('\0') {
      return Ok(None);
    }
    let name = Path::new(args.id).file_name().unwrap_or_default().to_string_lossy();
    self.calls.push(format!("transform {name}"));
    if name == "b.js" {
      Ok(Some(HookTransformOutput {
        code: Some(format!("export const absPath = {:?};\n", args.id)),
        ..Default::default()
      }))
    } else {
      Ok(Some(HookTransformOutput {
        code: Some(format!("/* portable */\n{}", args.code)),
        ..Default::default()
      }))
    }
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn cwd_embedded_in_output_is_scoped_to_cwd_and_coexists_in_shared_cache() {
  let files = [
    (
      "main.js",
      "import { a } from './a.js';\nimport { absPath } from './b.js';\nconsole.log(a, absPath);\n",
    ),
    ("a.js", "export const a = 'ok';\n"),
    ("b.js", "export const absPath = '';\n"),
  ];
  let project_a = Project::new(&files);
  let project_b = Project::new(&files);
  let shared_cache_dir = project_a.cache_dir();

  let shared_cache =
    || CacheOptions { dir: shared_cache_dir.to_string_lossy().into_owned(), ..Default::default() };
  let run = |project: &Project, calls: &Arc<Calls>| {
    build(
      project.options(Some(shared_cache())),
      vec![CwdEmbeddingPlugin::new_shared(CwdEmbeddingPlugin { calls: Arc::clone(calls) })],
    )
  };

  let expected_a = project_a.id("b.js").replace('\\', "\\\\");
  let expected_b = project_b.id("b.js").replace('\\', "\\\\");

  let calls = Arc::new(Calls::default());
  let out_a1 = run(&project_a, &calls).await;
  let _ = calls.take();
  assert!(out_a1.files[0].1.contains(&expected_a), "{:?}", out_a1.files);

  // In project B: portable modules (`main.js`, `a.js`) hit the shared cache, while `b.js` misses
  // and recomputes with project B's path.
  let out_b1 = run(&project_b, &calls).await;
  assert_eq!(calls.take(), vec!["transform b.js"]);
  assert!(out_b1.files[0].1.contains(&expected_b), "{:?}", out_b1.files);
  assert!(!out_b1.files[0].1.contains(&expected_a), "{:?}", out_b1.files);

  // Both worktrees now hit 100% in the shared cache without clobbering each other.
  let out_a2 = run(&project_a, &calls).await;
  assert_eq!(calls.take(), Vec::<String>::new());
  assert_eq!(out_a2.files, out_a1.files);

  let out_b2 = run(&project_b, &calls).await;
  assert_eq!(calls.take(), Vec::<String>::new());
  assert_eq!(out_b2.files, out_b1.files);
}

/// Resolves `'shared-dep'` to a file outside `cwd` (simulating a parent workspace package).
#[derive(Debug)]
struct OutsideCwdResolver {
  target: String,
  calls: Arc<Calls>,
}

impl Plugin for OutsideCwdResolver {
  fn name(&self) -> Cow<'static, str> {
    "outside-cwd-resolver".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    if args.specifier == "shared-dep" {
      self.calls.push(format!("resolve_id {}", args.specifier));
      return Ok(Some(HookResolveIdOutput {
        id: self.target.as_str().into(),
        ..Default::default()
      }));
    }
    Ok(None)
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn outside_cwd_resolve_target_is_scoped_to_cwd() {
  let shared_a = Project::new(&[("dep.js", "export const origin = 'from-a';\n")]);
  let shared_b = Project::new(&[("dep.js", "export const origin = 'from-b';\n")]);

  let files = [("main.js", "import { origin } from 'shared-dep';\nconsole.log(origin);\n")];
  let project_a = Project::new(&files);
  let project_b = Project::new(&files);

  let calls_a = Arc::new(Calls::default());
  let out_a = build(
    project_a.options(Some(project_a.cache())),
    vec![OutsideCwdResolver::new_shared(OutsideCwdResolver {
      target: shared_a.id("dep.js"),
      calls: Arc::clone(&calls_a),
    })],
  )
  .await;
  assert!(out_a.files[0].1.contains("from-a"));
  assert_eq!(calls_a.take(), vec!["resolve_id shared-dep"]);

  // Copy cache to project B while `shared_a/dep.js` STILL exists on disk.
  copy_dir_recursive(&project_a.cache_dir(), &project_b.cache_dir());

  let calls_b = Arc::new(Calls::default());
  let out_b = build(
    project_b.options(Some(project_b.cache())),
    vec![OutsideCwdResolver::new_shared(OutsideCwdResolver {
      target: shared_b.id("dep.js"),
      calls: Arc::clone(&calls_b),
    })],
  )
  .await;
  assert_eq!(
    calls_b.take(),
    vec!["resolve_id shared-dep"],
    "an import resolved outside cwd must not silently reuse the old worktree's resolution"
  );
  assert!(out_b.files[0].1.contains("from-b"));
  assert!(!out_b.files[0].1.contains("from-a"));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn build_dependency_symlink_parent_traversal_invalidates_cache() {
  let project =
    Project::new(&[("main.js", "console.log('hello');\n"), ("folder/setting.txt", "v1")]);
  std::fs::create_dir_all(project.path("folder/sub")).unwrap();
  std::os::unix::fs::symlink(project.path("folder/sub"), project.path("link")).unwrap();

  let make_cache = || CacheOptions {
    dir: ".cache".into(),
    build_dependencies: Some(vec!["link/../setting.txt".into()]),
    ..Default::default()
  };

  let (recorder, calls) = Recorder::new("rec", Some(true));
  let first = build(project.options(Some(make_cache())), plugins(&[&recorder])).await;
  assert_ne!(calls.take(), Vec::<String>::new());

  // Warm build with unchanged `folder/setting.txt` reuses the cache.
  let warm = build(project.options(Some(make_cache())), plugins(&[&recorder])).await;
  assert_eq!(calls.take(), Vec::<String>::new());
  assert_eq!(warm.files, first.files);

  // Editing `folder/setting.txt` (resolved through `link/..`) must invalidate the cache.
  project.write("folder/setting.txt", "v2");
  let after_edit = build(project.options(Some(make_cache())), plugins(&[&recorder])).await;
  assert_ne!(
    calls.take(),
    Vec::<String>::new(),
    "editing folder/setting.txt reached via link/../setting.txt must invalidate the cache"
  );
  assert_eq!(after_edit.files, first.files);
}

#[cfg(unix)]
#[derive(Debug)]
struct LogicalVsPhysicalPlugin {
  logical_prefix: String,
  physical_dep: String,
}

#[cfg(unix)]
impl Plugin for LogicalVsPhysicalPlugin {
  fn name(&self) -> Cow<'static, str> {
    "logical-vs-physical".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Transform
  }

  fn resolve_id_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  fn transform_meta(&self) -> Option<PluginHookMeta> {
    Some(PluginHookMeta { order: None, cache: Some(true) })
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    if args.specifier == "physical-dep" {
      return Ok(Some(HookResolveIdOutput {
        id: self.physical_dep.as_str().into(),
        ..Default::default()
      }));
    }
    Ok(None)
  }

  async fn transform(
    &self,
    _ctx: SharedTransformPluginContext,
    args: &HookTransformArgs<'_>,
  ) -> HookTransformReturn {
    if args.id.ends_with("dep.js") {
      let tag =
        if args.id.starts_with(&self.logical_prefix) { "from-logical" } else { "from-physical" };
      return Ok(Some(HookTransformOutput {
        code: Some(args.code.replace("PLACEHOLDER", tag)),
        ..Default::default()
      }));
    }
    Ok(None)
  }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn symlinked_cwd_with_preserve_symlinks_keeps_logical_and_physical_ids_separate() {
  let root = Project::new(&[]);
  let real_dir = root.path("real");
  let link_dir = root.path("link");
  std::fs::create_dir_all(&real_dir).unwrap();
  std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

  let write_old = |name: &str, content: &str| {
    let path = real_dir.join(name);
    std::fs::write(&path, content).unwrap();
    set_old_mtime(&path);
  };
  write_old(
    "main.js",
    "import { v as a } from './dep.js';\nimport { v as b } from 'physical-dep';\nconsole.log(a, b);\n",
  );
  write_old("dep.js", "export const v = 'PLACEHOLDER';\n");

  let physical_dep = std::fs::canonicalize(real_dir.join("dep.js")).unwrap();
  let make_options = |cache: Option<CacheOptions>| BundlerOptions {
    cwd: Some(link_dir.clone()),
    input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
    resolve: Some(rolldown::ResolveOptions { symlinks: Some(false), ..Default::default() }),
    experimental: Some(ExperimentalOptions { cache, ..Default::default() }),
    ..Default::default()
  };
  let make_plugin = || {
    vec![LogicalVsPhysicalPlugin::new_shared(LogicalVsPhysicalPlugin {
      logical_prefix: link_dir.to_string_lossy().into_owned(),
      physical_dep: physical_dep.to_string_lossy().into_owned(),
    })]
  };
  let cache_opts = || CacheOptions { dir: ".cache".into(), ..Default::default() };

  let cold = build(make_options(Some(cache_opts())), make_plugin()).await;
  assert!(cold.files[0].1.contains("from-logical"), "{:?}", cold.files);
  assert!(cold.files[0].1.contains("from-physical"), "{:?}", cold.files);

  let warm = build(make_options(Some(cache_opts())), make_plugin()).await;
  let clean = build(make_options(None), make_plugin()).await;
  assert!(warm.files[0].1.contains("from-logical"), "{:?}", warm.files);
  assert!(warm.files[0].1.contains("from-physical"), "{:?}", warm.files);
  assert_eq!(warm.files, clean.files);
}

#[tokio::test(flavor = "multi_thread")]
async fn relative_external_outside_cwd_is_scoped_to_cwd() {
  let root = Project::new(&[]);
  let dir_a = root.path("alpha/nested/proj");
  let dir_b = root.path("beta/proj");
  std::fs::create_dir_all(&dir_a).unwrap();
  std::fs::create_dir_all(&dir_b).unwrap();

  for dir in [&dir_a, &dir_b] {
    let main = dir.join("main.js");
    std::fs::write(&main, "import ext from '../../outside.mjs';\nconsole.log(ext);\n").unwrap();
    set_old_mtime(&main);
  }

  let make_options = |dir: &Path, cache: Option<CacheOptions>| BundlerOptions {
    cwd: Some(dir.to_path_buf()),
    input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
    external: Some(vec!["../../outside.mjs".to_string()].into()),
    dir: Some("dist".into()),
    experimental: Some(ExperimentalOptions { cache, ..Default::default() }),
    ..Default::default()
  };
  let cache_opts = || CacheOptions { dir: ".cache".into(), ..Default::default() };

  let cold_a = build(make_options(&dir_a, Some(cache_opts())), vec![]).await;
  assert!(cold_a.files[0].1.contains("outside.mjs"), "{:?}", cold_a.files);

  copy_dir_recursive(&dir_a.join(".cache"), &dir_b.join(".cache"));

  let warm_b = build(make_options(&dir_b, Some(cache_opts())), vec![]).await;
  let clean_b = build(make_options(&dir_b, None), vec![]).await;
  assert_eq!(
    warm_b.files, clean_b.files,
    "relative external outside cwd must not reuse the original directory's relative import"
  );
  assert!(!warm_b.files[0].1.contains("alpha"), "{:?}", warm_b.files);
}
