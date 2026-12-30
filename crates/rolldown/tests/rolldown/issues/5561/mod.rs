use std::{borrow::Cow, fs, path::Path, sync::Arc};

use rolldown::{
  BundleOutput, Bundler, BundlerOptions, CacheOptions, ExperimentalOptions, SourceMapType,
};
use rolldown_common::{Output, OutputChunk, ScanMode};
use rolldown_plugin::{
  __inner::SharedPluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookTransformArgs,
  HookTransformOutput, HookTransformReturn, HookUsage, Plugin, SharedLoadPluginContext,
  SharedTransformPluginContext,
};
use rolldown_sourcemap::SourceMap;
use rolldown_workspace::TestDir;

const ORIGINAL: &str = r#"type Input = string

function explode(value: Input) {
  if (value) {
    throw new Error("rd-probe")
  }
}

explode("yes")
"#;

fn options(dir: &Path, input: &str, file: &str) -> BundlerOptions {
  BundlerOptions {
    cwd: Some(dunce::canonicalize(dir).unwrap()),
    input: Some(vec![input.to_owned().into()]),
    file: Some(file.into()),
    sourcemap: Some(SourceMapType::File),
    ..Default::default()
  }
}

async fn build(
  options: BundlerOptions,
  plugins: Vec<SharedPluginable>,
) -> (Arc<OutputChunk>, bool) {
  let map_path = options.cwd.as_ref().unwrap().join("stage.mjs.map");
  let mut bundler = Bundler::with_plugins(options, plugins).unwrap();
  let output = Box::pin(bundler.write()).await.unwrap();
  let watched = bundler.watch_files().contains(map_path.to_str().unwrap());
  bundler.close().await.unwrap();
  (chunk(output), watched)
}

fn chunk(output: BundleOutput) -> Arc<OutputChunk> {
  output
    .assets
    .into_iter()
    .find_map(|asset| match asset {
      Output::Chunk(chunk) => Some(chunk),
      Output::Asset(_) => None,
    })
    .unwrap()
}

// Look up the throw site using the generated code, so changes to the output layout are harmless.
fn frame(chunk: &OutputChunk) -> (&str, u32, u32) {
  let (line, col) = chunk
    .code
    .lines()
    .enumerate()
    .find_map(|(line, text)| text.find("new Error").map(|col| (line, col)))
    .unwrap();
  let map = chunk.map.as_ref().unwrap();
  let token = map
    .lookup_source_view_token(
      &map.generate_lookup_table(),
      line.try_into().unwrap(),
      col.try_into().unwrap(),
    )
    .unwrap();
  (token.get_source().unwrap(), token.get_src_line() + 1, token.get_src_col() + 1)
}

#[tokio::test(flavor = "multi_thread")]
async fn input_sourcemap_survives_two_builds() {
  let tmp = TestDir::new("rolldown-input-sourcemap");
  let dir = tmp.path();
  fs::write(dir.join("original.ts"), ORIGINAL).unwrap();
  for mode in [SourceMapType::Hidden, SourceMapType::Inline, SourceMapType::File] {
    let mut first = options(dir, "./original.ts", "stage.mjs");
    first.sourcemap = Some(mode);
    let (stage, _) = build(first, vec![]).await;
    assert_eq!(frame(&stage), ("original.ts", 5, 11));
    let (chunk, watched) = build(options(dir, "./stage.mjs", "out/final.mjs"), vec![]).await;
    if matches!(mode, SourceMapType::Hidden) {
      assert_eq!(frame(&chunk).0, "../stage.mjs");
    } else {
      assert_eq!(frame(&chunk), ("../original.ts", 5, 11));
    }
    assert_eq!(watched, matches!(mode, SourceMapType::File));
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn load_source_resolves_sourcemap_sources_relative_to_the_map() {
  let tmp = TestDir::new("rolldown-input-sourcemap");
  let dir = tmp.path();
  fs::create_dir(dir.join("maps")).unwrap();
  fs::write(
    dir.join("maps/first pass.map"),
    r#"{"version":3,"sourceRoot":"../src","sources":["original.ts"],"names":[],"mappings":"MAIU"}"#,
  )
  .unwrap();
  fs::write(
    dir.join("stage.mjs"),
    "throw new Error();\n//# sourceMappingURL=maps/first%20pass.map",
  )
  .unwrap();
  let (chunk, _) = build(options(dir, "./stage.mjs", "final.mjs"), vec![]).await;
  assert_eq!(frame(&chunk), ("src/original.ts", 5, 11));
}

#[tokio::test(flavor = "multi_thread")]
async fn input_sourcemap_changes_without_changing_the_module() {
  let tmp = TestDir::new("rolldown-input-sourcemap");
  let dir = tmp.path();
  fs::write(dir.join("original.ts"), ORIGINAL).unwrap();
  fs::write(dir.join("shifted.ts"), format!("\n\n\n{ORIGINAL}")).unwrap();
  build(options(dir, "./original.ts", "stage.mjs"), vec![]).await;
  build(options(dir, "./shifted.ts", "shift.mjs"), vec![]).await;
  let rebuild = || {
    let mut second = options(dir, "./stage.mjs", "final.mjs");
    second.experimental = Some(ExperimentalOptions {
      cache: Some(CacheOptions { dir: ".cache".into(), ..Default::default() }),
      ..Default::default()
    });
    build(second, vec![])
  };
  let mut opts = options(dir, "./stage.mjs", "partial.mjs");
  opts.experimental =
    Some(ExperimentalOptions { incremental_build: Some(true), ..Default::default() });
  let mut incremental = Bundler::new(opts).unwrap();
  let initial = incremental.incremental_generate(ScanMode::Full).await.unwrap();
  assert_eq!(frame(&chunk(initial)), ("original.ts", 5, 11));

  let (before, watched) = rebuild().await;
  assert_eq!(frame(&before), ("original.ts", 5, 11));
  assert!(watched);

  let sidecar = dir.join("stage.mjs.map");
  fs::copy(dir.join("shift.mjs.map"), &sidecar).unwrap();
  let (after, still_watched) = rebuild().await;
  assert_eq!(frame(&after), ("shifted.ts", 8, 11));
  assert!(still_watched);

  let changed = dunce::canonicalize(sidecar).unwrap().to_string_lossy().into();
  let updated = incremental.incremental_generate(ScanMode::Partial(vec![changed])).await.unwrap();
  assert_eq!(frame(&chunk(updated)), ("shifted.ts", 8, 11));
  incremental.close().await.unwrap();
}

#[derive(Debug)]
struct ExplicitMap {
  load: bool,
  map: SourceMap,
}

impl Plugin for ExplicitMap {
  fn name(&self) -> Cow<'static, str> {
    "explicit-map".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Load | HookUsage::Transform
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    Ok(if self.load && args.id.ends_with("stage.mjs") {
      Some(HookLoadOutput {
        code: fs::read_to_string(args.id)?.into(),
        map: Some(self.map.clone()),
        ..Default::default()
      })
    } else {
      None
    })
  }

  async fn transform(
    &self,
    _ctx: SharedTransformPluginContext,
    args: &HookTransformArgs<'_>,
  ) -> HookTransformReturn {
    Ok((!self.load && args.id.ends_with("stage.mjs")).then(|| HookTransformOutput {
      code: Some(args.code.to_string()),
      map: self.map.clone().into(),
      ..Default::default()
    }))
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_plugin_sourcemap_wins_over_the_input_sourcemap() {
  let tmp = TestDir::new("rolldown-input-sourcemap");
  let dir = tmp.path();
  fs::write(dir.join("original.ts"), ORIGINAL).unwrap();
  fs::write(dir.join("shifted.ts"), format!("\n\n\n{ORIGINAL}")).unwrap();
  let (original, _) = build(options(dir, "./original.ts", "stage.mjs"), vec![]).await;
  build(options(dir, "./shifted.ts", "stage.mjs"), vec![]).await;
  for load in [true, false] {
    let plugin = Plugin::new_shared(ExplicitMap { load, map: original.map.clone().unwrap() });
    let (chunk, watched) = build(options(dir, "./stage.mjs", "final.mjs"), vec![plugin]).await;
    // Rolldown normalizes a single-source transform map to the module id.
    assert_eq!(frame(&chunk), (if load { "original.ts" } else { "stage.mjs" }, 5, 11));
    assert!(!watched);
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_malformed_and_disabled_input_sourcemaps() {
  let tmp = TestDir::new("rolldown-input-sourcemap");
  let dir = tmp.path();
  fs::write(dir.join("stage.mjs"), "throw new Error();\n//# sourceMappingURL=stage.mjs.map")
    .unwrap();
  for content in [None, Some("not JSON")] {
    if let Some(content) = content {
      fs::write(dir.join("stage.mjs.map"), content).unwrap();
    }
    let (chunk, _) = build(options(dir, "./stage.mjs", "final.mjs"), vec![]).await;
    assert_eq!(frame(&chunk), ("stage.mjs", 1, 7));
  }
  fs::write(dir.join("original.ts"), ORIGINAL).unwrap();
  build(options(dir, "./original.ts", "stage.mjs"), vec![]).await;
  let mut disabled = options(dir, "./stage.mjs", "final.mjs");
  disabled.sourcemap = None;
  let (chunk, watched) = build(disabled, vec![]).await;
  assert!(chunk.map.is_none());
  assert!(!watched);

  for suffix in [
    "//# sourceMappingURL=data:application/json;base64,!",
    "console.log(`\n//# sourceMappingURL=stage.mjs.map\n`);",
  ] {
    fs::write(dir.join("stage.mjs"), format!("throw new Error();\n{suffix}")).unwrap();
    let (chunk, watched) = build(options(dir, "./stage.mjs", "final.mjs"), vec![]).await;
    assert_eq!(frame(&chunk), ("stage.mjs", 1, 7));
    assert!(!watched);
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_percent_encoded_colons_control_bytes_and_invalid_utf8() {
  let tmp = TestDir::new("rolldown-input-sourcemap-sec");
  let dir = tmp.path();
  for url in [
    "C%3Afoo.map",
    "file%3A///tmp/stage.mjs.map",
    "stage%00.mjs.map",
    "stage%0A.mjs.map",
    "stage%FF.mjs.map",
    "%2Fetc%2Fstage.mjs.map",
    "%5Cserver%5Cshare%5Cstage.mjs.map",
  ] {
    fs::write(dir.join("stage.mjs"), format!("throw new Error();\n//# sourceMappingURL={url}\n"))
      .unwrap();
    let mut bundler = Bundler::new(options(dir, "./stage.mjs", "final.mjs")).unwrap();
    let output = Box::pin(bundler.write()).await.unwrap();
    let watched: Vec<String> =
      bundler.watch_files().files().into_iter().map(|s| s.to_string()).collect();
    bundler.close().await.unwrap();
    assert_eq!(frame(&chunk(output)), ("stage.mjs", 1, 7));
    assert!(
      !watched.iter().any(|w| w.ends_with(".map")),
      "must reject `{url}` without watching any .map path, got {watched:?}"
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn ignores_invalid_comment_forms_and_trailing_empty_or_malformed_directives() {
  let tmp = TestDir::new("rolldown-input-sourcemap-comments");
  let dir = tmp.path();
  fs::write(
    dir.join("stage.mjs.map"),
    r#"{"version":3,"sources":["original.ts"],"names":[],"mappings":"AAAA,MAIU;AAAA,MAIU;AAAA,MAIU;AAAA,MAIU"}"#,
  )
  .unwrap();

  for (filename, code) in [
    ("stage.cjs", "<!--# sourceMappingURL=stage.mjs.map\nthrow new Error();\n"),
    ("stage.cjs", "--># sourceMappingURL=stage.mjs.map\nthrow new Error();\n"),
    ("stage.mjs", "/*@\nsourceMappingURL=stage.mjs.map\n*/\nthrow new Error();\n"),
    ("stage.mjs", "/*#\nsourceMappingURL=stage.mjs.map\n*/\nthrow new Error();\n"),
    ("stage.mjs", "/*# sourceMappingURL=stage.mjs.map\n*/\nthrow new Error();\n"),
    (
      "stage.mjs",
      "throw new Error();\n//# sourceMappingURL=stage.mjs.map\n//# sourceMappingURL=\n",
    ),
    (
      "stage.mjs",
      "throw new Error();\n//# sourceMappingURL=stage.mjs.map\n//# sourceMappingURL=bad url\n",
    ),
    (
      "stage.mjs",
      "throw new Error();\n//# sourceMappingURL=stage.mjs.map\n/*# sourceMappingURL= */\n",
    ),
  ] {
    fs::write(dir.join(filename), code).unwrap();
    let (out, watched) = build(options(dir, &format!("./{filename}"), "final.mjs"), vec![]).await;
    assert!(!watched, "must not watch sidecar for {code:?}");
    assert_eq!(frame(&out).0, filename, "must not load sidecar for {code:?}");
  }

  // Valid single-line block directive and valid directive followed by an ordinary comment work.
  for code in [
    "throw new Error();\n/*# sourceMappingURL=stage.mjs.map */\n",
    "throw new Error();\n//# sourceMappingURL=stage.mjs.map\n// trailing note\n",
  ] {
    fs::write(dir.join("stage.mjs"), code).unwrap();
    let (out, watched) = build(options(dir, "./stage.mjs", "final.mjs"), vec![]).await;
    assert!(watched, "expected sidecar watch for {code:?}");
    assert_eq!(frame(&out).0, "original.ts", "expected original.ts for {code:?}");
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn dual_role_imported_sidecar_updates_both_module_and_sourcemap_in_partial_scan() {
  let tmp = TestDir::new("rolldown-input-sourcemap-dual");
  let dir = tmp.path();
  fs::write(
    dir.join("stage.mjs"),
    "export function boom() { throw new Error(); }\n//# sourceMappingURL=stage.mjs.map\n",
  )
  .unwrap();
  fs::write(
    dir.join("stage.mjs.map"),
    r#"{"version":3,"sources":["first.ts"],"names":[],"mappings":"MAIU"}"#,
  )
  .unwrap();
  fs::write(
    dir.join("entry.mjs"),
    "import { boom } from './stage.mjs';\nimport rawMap from './stage.mjs.map';\nconsole.log(rawMap);\nboom();\n",
  )
  .unwrap();

  let mut opts = options(dir, "./entry.mjs", "out.mjs");
  opts.module_types =
    Some(rustc_hash::FxHashMap::from_iter([("map".to_string(), rolldown::ModuleType::Json)]));
  opts.experimental =
    Some(ExperimentalOptions { incremental_build: Some(true), ..Default::default() });

  let mut incremental = Bundler::new(opts).unwrap();
  let out1 = chunk(incremental.incremental_generate(ScanMode::Full).await.unwrap());
  assert!(out1.code.contains("first.ts"));
  assert!(out1.map.as_ref().unwrap().to_json_string().contains("first.ts"));

  fs::write(
    dir.join("stage.mjs.map"),
    r#"{"version":3,"sources":["second.ts"],"names":[],"mappings":"MAIU"}"#,
  )
  .unwrap();
  let changed = dunce::canonicalize(dir.join("stage.mjs.map")).unwrap().to_string_lossy().into();
  let out2 =
    chunk(incremental.incremental_generate(ScanMode::Partial(vec![changed])).await.unwrap());
  let map_json2 = out2.map.as_ref().unwrap().to_json_string();
  incremental.close().await.unwrap();

  // Both the imported JSON module and the sourcemap of stage.mjs must reflect the edit.
  assert!(
    out2.code.contains("second.ts") && !out2.code.contains("first.ts"),
    "stale code: {}",
    out2.code
  );
  assert!(
    map_json2.contains("second.ts") && !map_json2.contains("first.ts"),
    "stale sourcemap: {map_json2}"
  );
}

#[derive(Debug)]
struct CountStageLoads(Arc<std::sync::atomic::AtomicUsize>);

impl Plugin for CountStageLoads {
  fn name(&self) -> Cow<'static, str> {
    "count-stage-loads".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Load
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    if args.id.ends_with("stage.mjs") {
      self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    Ok(None)
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn ignores_directory_and_root_sourcemap_directives_without_watching_or_rescanning() {
  use std::sync::atomic::{AtomicUsize, Ordering};

  let tmp = TestDir::new("rolldown-input-sourcemap-dir-leak");
  let dir = dunce::canonicalize(tmp.path()).unwrap();
  fs::create_dir_all(dir.join("maps/sub")).unwrap();
  let unrelated = dir.join("maps/unrelated.txt");
  fs::write(&unrelated, "v1").unwrap();
  #[cfg(unix)]
  std::os::unix::fs::symlink(dir.join("maps"), dir.join("maps-link")).unwrap();

  let mut directives = vec![
    ".",
    "./",
    "..",
    "../",
    "../../../../../../../../../../../..",
    "maps/",
    "maps/.",
    "maps/sub/..",
    "maps",
    "%2E",
    "%2E%2E",
    "maps%2F",
    "maps%5C",
  ];
  #[cfg(unix)]
  directives.push("maps-link");

  for (i, url) in directives.into_iter().enumerate() {
    fs::write(dir.join("stage.mjs"), format!("throw new Error();\n//# sourceMappingURL={url}\n"))
      .unwrap();
    let loads = Arc::new(AtomicUsize::new(0));
    let mut opts = options(&dir, "./stage.mjs", "final.mjs");
    opts.experimental =
      Some(ExperimentalOptions { incremental_build: Some(true), ..Default::default() });
    let mut bundler =
      Bundler::with_plugins(opts, vec![Plugin::new_shared(CountStageLoads(Arc::clone(&loads)))])
        .unwrap();

    let out = chunk(bundler.incremental_generate(ScanMode::Full).await.unwrap());
    assert_eq!(frame(&out), ("stage.mjs", 1, 7), "unexpected frame for `{url}`");
    assert_eq!(loads.load(Ordering::SeqCst), 1, "initial load count for `{url}`");

    let watched: Vec<String> =
      bundler.watch_files().files().into_iter().map(|s| s.to_string()).collect();
    assert!(
      watched.iter().all(|w| !Path::new(w).is_dir() && !w.ends_with(['/', '\\'])),
      "must never watch directory or trailing-slash path for `{url}`, got {watched:?}"
    );

    // Editing an unrelated file inside `maps/` must not trigger a partial re-scan of `stage.mjs`.
    fs::write(&unrelated, format!("v{}", i + 2)).unwrap();
    let changed =
      vec![unrelated.to_string_lossy().into(), dir.join("maps").to_string_lossy().into()];
    bundler.incremental_generate(ScanMode::Partial(changed)).await.unwrap();
    bundler.close().await.unwrap();
    assert_eq!(
      loads.load(Ordering::SeqCst),
      1,
      "must not spuriously re-scan `stage.mjs` on unrelated file change for `{url}`"
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn creating_missing_sidecar_later_triggers_partial_scan_rebuild() {
  let tmp = TestDir::new("rolldown-input-sourcemap-create");
  let dir = dunce::canonicalize(tmp.path()).unwrap();
  fs::write(dir.join("original.ts"), ORIGINAL).unwrap();
  build(options(&dir, "./original.ts", "ref.mjs"), vec![]).await;
  fs::write(
    dir.join("stage.mjs"),
    fs::read_to_string(dir.join("ref.mjs")).unwrap().replace("ref.mjs.map", "stage.mjs.map"),
  )
  .unwrap();

  let mut opts = options(&dir, "./stage.mjs", "final.mjs");
  opts.experimental =
    Some(ExperimentalOptions { incremental_build: Some(true), ..Default::default() });
  let mut incremental = Bundler::new(opts).unwrap();

  let first = chunk(incremental.incremental_generate(ScanMode::Full).await.unwrap());
  assert_eq!(frame(&first).0, "stage.mjs");
  let sidecar = dir.join("stage.mjs.map");
  assert!(
    incremental.watch_files().contains(sidecar.to_str().unwrap()),
    "missing regular sidecar must be watched so later creation triggers a rebuild"
  );

  // Create the missing sidecar and notify via Partial scan.
  fs::copy(dir.join("ref.mjs.map"), &sidecar).unwrap();
  let changed = sidecar.to_string_lossy().into();
  let second =
    chunk(incremental.incremental_generate(ScanMode::Partial(vec![changed])).await.unwrap());
  incremental.close().await.unwrap();
  assert_eq!(frame(&second), ("original.ts", 5, 11));
}

#[tokio::test(flavor = "multi_thread")]
async fn sidecar_partial_scan_evicts_hmr_render_cache() {
  use rolldown_common::{ClientHave, HmrNumSet, HmrPullResponse};

  let tmp = TestDir::new("rolldown-input-sourcemap-hmr-cache");
  let dir = dunce::canonicalize(tmp.path()).unwrap();
  fs::write(dir.join("main.js"), "import './a.js';\n").unwrap();
  fs::write(
    dir.join("a.js"),
    "export const a = 1;\nimport.meta.hot.accept();\n//# sourceMappingURL=a.js.map\n",
  )
  .unwrap();
  fs::write(
    dir.join("a.js.map"),
    r#"{"version":3,"sources":["first.ts"],"names":[],"mappings":"AAAA;AAAA"}"#,
  )
  .unwrap();

  let opts = BundlerOptions {
    cwd: Some(dir.clone()),
    input: Some(vec!["./main.js".to_string().into()]),
    sourcemap: Some(SourceMapType::File),
    experimental: Some(ExperimentalOptions {
      dev_mode: Some(rolldown::DevModeOptions { lazy: Some(true), ..Default::default() }),
      ..Default::default()
    }),
    ..Default::default()
  };
  let mut bundler = Bundler::new(opts).unwrap();
  bundler.set_hmr_epoch(7);
  bundler.incremental_generate(ScanMode::Full).await.unwrap();

  let have = {
    let session = bundler.hmr_session().lock();
    ClientHave {
      epoch: 7,
      update: HmrNumSet::from_nums([session.num_of("a.js").unwrap()]),
      executed: HmrNumSet::from_nums([session.num_of("main.js").unwrap()]),
      ..ClientHave::default()
    }
  };
  let mut merged = false;
  let before = match bundler.render_patch(&have, &mut merged).await.unwrap() {
    HmrPullResponse::Payload(patch) => patch,
    HmrPullResponse::Reload { reason } => {
      panic!("expected payload before sidecar edit, got reload: {reason}")
    }
  };
  assert!(
    before.sourcemap.as_deref().unwrap().contains("first.ts"),
    "expected first.ts before edit, got {:?}",
    before.sourcemap
  );

  // Edit only the sidecar `.map` file and run `ScanMode::Partial`.
  fs::write(
    dir.join("a.js.map"),
    r#"{"version":3,"sources":["second.ts"],"names":[],"mappings":"AAAA;AAAA"}"#,
  )
  .unwrap();
  let map_path = dir.join("a.js.map").to_string_lossy().into();
  bundler.incremental_generate(ScanMode::Partial(vec![map_path])).await.unwrap();

  // First pull must not panic on cached-vs-fresh debug check and must serve `second.ts`.
  let after = match bundler.render_patch(&have, &mut merged).await.unwrap() {
    HmrPullResponse::Payload(patch) => patch,
    HmrPullResponse::Reload { reason } => {
      panic!("expected payload after sidecar edit, got reload: {reason}")
    }
  };
  // Second pull hits the newly populated render cache and runs the debug consistency check.
  let after_cached = match bundler.render_patch(&have, &mut merged).await.unwrap() {
    HmrPullResponse::Payload(patch) => patch,
    HmrPullResponse::Reload { reason } => {
      panic!("expected cached payload after sidecar edit, got reload: {reason}")
    }
  };
  bundler.close().await.unwrap();

  let after_map = after.sourcemap.as_deref().unwrap();
  assert!(
    after_map.contains("second.ts") && !after_map.contains("first.ts"),
    "expected fresh second.ts sourcemap, got {after_map}"
  );
  assert_eq!(after_cached.sourcemap.as_deref(), Some(after_map));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ignores_fifo_and_dev_null_sidecars_without_blocking_or_watching() {
  use std::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
  };

  let tmp = TestDir::new("rolldown-input-sourcemap-nonreg");
  let dir = dunce::canonicalize(tmp.path()).unwrap();

  // 1. FIFO sidecar must return immediately without blocking and must not be watched or tracked.
  let fifo = dir.join("stage.mjs.map");
  assert!(std::process::Command::new("mkfifo").arg(&fifo).status().expect("run mkfifo").success());
  fs::write(dir.join("stage.mjs"), "throw new Error();\n//# sourceMappingURL=stage.mjs.map\n")
    .unwrap();

  let (tx, rx) = std::sync::mpsc::channel::<()>();
  let hung = Arc::new(AtomicBool::new(false));
  let (hung_bg, fifo_bg) = (Arc::clone(&hung), fifo.clone());
  let rescue = std::thread::spawn(move || {
    use std::os::unix::fs::OpenOptionsExt as _;
    while matches!(
      rx.recv_timeout(Duration::from_millis(200)),
      Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ) {
      if std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo_bg)
        .is_ok()
      {
        hung_bg.store(true, Ordering::SeqCst);
        break;
      }
    }
  });

  let loads = Arc::new(AtomicUsize::new(0));
  let mut opts = options(&dir, "./stage.mjs", "final.mjs");
  opts.experimental =
    Some(ExperimentalOptions { incremental_build: Some(true), ..Default::default() });
  let mut bundler =
    Bundler::with_plugins(opts, vec![Plugin::new_shared(CountStageLoads(Arc::clone(&loads)))])
      .unwrap();
  let output = chunk(bundler.incremental_generate(ScanMode::Full).await.unwrap());
  let _ = tx.send(());
  rescue.join().unwrap();

  assert!(!hung.load(Ordering::SeqCst), "must never block on FIFO sidecar");
  assert_eq!(frame(&output), ("stage.mjs", 1, 7));
  assert_eq!(loads.load(Ordering::SeqCst), 1);
  let watched: Vec<String> =
    bundler.watch_files().files().into_iter().map(|s| s.to_string()).collect();
  assert!(
    !watched.iter().any(|w| w.ends_with("stage.mjs.map")),
    "must not watch FIFO sidecar, got {watched:?}"
  );
  bundler
    .incremental_generate(ScanMode::Partial(vec![fifo.to_string_lossy().into()]))
    .await
    .unwrap();
  bundler.close().await.unwrap();
  assert_eq!(
    loads.load(Ordering::SeqCst),
    1,
    "FIFO sidecar must not be registered in transform_dependencies"
  );

  // 2. Relative traversal to `/dev/null` or `/dev/zero`, and symlinks to them, must never block,
  // read unbounded streams, or pollute `watch_files` / `transform_dependencies`.
  let null_link = dir.join("null-link.map");
  let zero_link = dir.join("zero-link.map");
  std::os::unix::fs::symlink("/dev/null", &null_link).unwrap();
  std::os::unix::fs::symlink("/dev/zero", &zero_link).unwrap();

  for (url, forbidden_path) in [
    ("../../../../../../../../../../../../dev/null", "/dev/null".to_string()),
    ("null-link.map", null_link.to_string_lossy().into_owned()),
    ("../../../../../../../../../../../../dev/zero", "/dev/zero".to_string()),
    ("zero-link.map", zero_link.to_string_lossy().into_owned()),
  ] {
    fs::write(dir.join("stage.mjs"), format!("throw new Error();\n//# sourceMappingURL={url}\n"))
      .unwrap();
    let loads = Arc::new(AtomicUsize::new(0));
    let mut opts = options(&dir, "./stage.mjs", "final-dev.mjs");
    opts.experimental =
      Some(ExperimentalOptions { incremental_build: Some(true), ..Default::default() });
    let mut bundler =
      Bundler::with_plugins(opts, vec![Plugin::new_shared(CountStageLoads(Arc::clone(&loads)))])
        .unwrap();
    let output = chunk(bundler.incremental_generate(ScanMode::Full).await.unwrap());
    assert_eq!(frame(&output), ("stage.mjs", 1, 7), "unexpected frame for `{url}`");
    assert_eq!(loads.load(Ordering::SeqCst), 1);

    let watched: Vec<String> =
      bundler.watch_files().files().into_iter().map(|s| s.to_string()).collect();
    assert!(
      !watched.iter().any(|w| w == &forbidden_path || w == "/dev/null" || w == "/dev/zero"),
      "must not watch `{url}`, got {watched:?}"
    );

    bundler.incremental_generate(ScanMode::Partial(vec![forbidden_path.into()])).await.unwrap();
    bundler.close().await.unwrap();
    assert_eq!(
      loads.load(Ordering::SeqCst),
      1,
      "`{url}` must not be registered in transform_dependencies"
    );
  }
}
