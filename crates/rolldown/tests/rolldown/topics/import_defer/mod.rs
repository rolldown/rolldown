use std::{
  borrow::Cow,
  collections::BTreeMap,
  path::PathBuf,
  process::Command,
  sync::atomic::{AtomicUsize, Ordering},
};

use itertools::Either;
use rolldown::{
  AddonOutputOption, Bundler, BundlerOptions, BundlerTransformOptions, InputItem, IsExternal,
  OutputFormat, RawMinifyOptions, StrictMode, TreeshakeOptions,
};
use rolldown_common::{ModuleSideEffects, Output};
use rolldown_plugin::{
  __inner::SharedPluginable, HookRenderChunkOutput, HookTransformOutputMap, HookUsage, Plugin,
};
use serde_json::{Value, json};

static NEXT_DIR_ID: AtomicUsize = AtomicUsize::new(0);

struct TempBundle {
  root_dir: PathBuf,
  dist_dir: PathBuf,
  assets: BTreeMap<String, String>,
}

impl Drop for TempBundle {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.root_dir);
  }
}

impl TempBundle {
  async fn try_build(
    name: &str,
    files: &[(&str, &str)],
    entries: &[&str],
    options: BundlerOptions,
  ) -> Result<Self, Vec<String>> {
    Self::try_build_with_plugins(name, files, entries, options, Vec::new()).await
  }

  async fn try_build_with_plugins(
    name: &str,
    files: &[(&str, &str)],
    entries: &[&str],
    mut options: BundlerOptions,
    plugins: Vec<SharedPluginable>,
  ) -> Result<Self, Vec<String>> {
    let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let root_dir = std::env::temp_dir()
      .join(format!("rolldown-import-defer-lazy-host-{}-{name}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root_dir);
    std::fs::create_dir_all(&root_dir).expect("temp fixture dir should be created");
    let mut bundle =
      Self { root_dir: root_dir.clone(), dist_dir: root_dir.join("dist"), assets: BTreeMap::new() };
    std::fs::write(root_dir.join("package.json"), "{\"type\":\"module\"}\n")
      .expect("package.json should be written");
    for &(rel_path, content) in files {
      let full_path = root_dir.join(rel_path);
      if let Some(parent) = full_path.parent() {
        std::fs::create_dir_all(parent).expect("parent dir should be created");
      }
      std::fs::write(&full_path, content).expect("source file should be written");
    }

    let format = options.format.unwrap_or(OutputFormat::Esm);
    let mut experimental = options.experimental.take().unwrap_or_default();
    experimental.import_defer = Some(true);
    options.cwd = Some(root_dir);
    options.dir = Some(bundle.dist_dir.to_string_lossy().into_owned());
    options.format = Some(format);
    options.entry_filenames.get_or_insert_with(|| "[name].js".to_string().into());
    options.chunk_filenames.get_or_insert_with(|| "[name].js".to_string().into());
    options.input = Some(
      entries
        .iter()
        .map(|entry| {
          let (name, import) = match entry.split_once('.') {
            Some((stem, _)) => (stem.to_string(), format!("./{entry}")),
            None => ((*entry).to_string(), format!("./{entry}.js")),
          };
          InputItem { name: Some(name), import }
        })
        .collect(),
    );
    options.experimental = Some(experimental);

    let mut bundler = Bundler::with_plugins(options, plugins).expect("bundler should initialize");
    let result = Box::pin(bundler.write()).await.map_err(|errors| {
      errors.into_vec().into_iter().map(|err| err.kind().to_string()).collect::<Vec<_>>()
    })?;
    bundle.assets = result
      .assets
      .into_iter()
      .filter_map(|output| match output {
        Output::Chunk(chunk) => Some((chunk.filename.to_string(), chunk.code.clone())),
        Output::Asset(_) => None,
      })
      .collect();
    if matches!(format, OutputFormat::Cjs | OutputFormat::Iife | OutputFormat::Umd) {
      std::fs::write(bundle.dist_dir.join("package.json"), "{\"type\":\"commonjs\"}\n")
        .expect("cjs package marker should be written");
    }

    Ok(bundle)
  }

  async fn build(
    name: &str,
    files: &[(&str, &str)],
    entries: &[&str],
    options: BundlerOptions,
  ) -> Self {
    Self::try_build(name, files, entries, options).await.expect("bundle should succeed")
  }

  fn init_files(&self) -> Vec<&str> {
    self.assets.keys().filter(|name| name.contains(".init.")).map(String::as_str).collect()
  }

  fn run_node(&self, entry: &str, setup: &str, body: &str) -> Value {
    let script =
      format!("globalThis.__initLog = []; {setup} const mod = await import('./{entry}'); {body}");
    let output = Command::new("node")
      .current_dir(&self.dist_dir)
      .args(["--input-type=module", "-e", &script])
      .output()
      .expect("Node.js should run");
    assert!(
      output.status.success(),
      "running {entry} failed (status {:?})\nstdout:\n{}\nstderr:\n{}",
      output.status.code(),
      String::from_utf8_lossy(&output.stdout),
      String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).expect("Node stdout should be valid JSON")
  }

  fn run_eager(&self, entry: &str) -> Value {
    self.run_node(
      entry,
      "",
      "console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));",
    )
  }

  fn run_defer(&self, entry: &str) -> Value {
    self.run_node(
      entry,
      "",
      "const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));",
    )
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_coalesce() {
  let files = [
    (
      "m1.js",
      "globalThis.__initLog.push('m1'); export const m1 = 'm1:' + globalThis.__initLog.join(',');",
    ),
    (
      "m2.js",
      "globalThis.__initLog.push('m2'); export const m2 = 'm2:' + globalThis.__initLog.join(',');",
    ),
    (
      "m3.js",
      "globalThis.__initLog.push('m3'); export const m3 = 'm3:' + globalThis.__initLog.join(',');",
    ),
    (
      "y.js",
      "globalThis.__initLog.push('y'); export const y = 'y:' + globalThis.__initLog.join(',');",
    ),
    (
      "deferred.js",
      "import { m1 } from './m1.js'; import { m2 } from './m2.js'; import { m3 } from './m3.js'; globalThis.__initLog.push('deferred'); export const value = [m1, m2, m3];",
    ),
    (
      "entry_defer.js",
      "import defer * as d from './deferred.js'; export const read = () => d.value;",
    ),
    (
      "entry_a.js",
      "import { m1 } from './m1.js'; import { m2 } from './m2.js'; import { m3 } from './m3.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_a'); export const result = [m1, m2, m3, y];",
    ),
    (
      "entry_b.js",
      "import { m1 } from './m1.js'; import { m2 } from './m2.js'; import { m3 } from './m3.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_b'); export const result = [m1, m2, m3, y];",
    ),
  ];
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "coalesce",
      &files,
      &["entry_defer", "entry_a", "entry_b"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    if matches!(format, OutputFormat::Esm) {
      assert_eq!(bundle.init_files(), vec!["m3.init.js"]);
      let init_code = &bundle.assets["m3.init.js"];
      assert!(init_code.contains("init_m1();\ninit_m2();\ninit_m3();"), "{init_code}");
    } else {
      assert_eq!(bundle.init_files(), Vec::<&str>::new());
    }
    assert_eq!(
      bundle.run_eager("entry_a.js"),
      json!({ "result": ["m1:m1", "m2:m1,m2", "m3:m1,m2,m3", "y:m1,m2,m3,y"], "log": ["m1", "m2", "m3", "y", "entry_a"] }),
    );
    assert_eq!(
      bundle.run_eager("entry_b.js"),
      json!({ "result": ["m1:m1", "m2:m1,m2", "m3:m1,m2,m3", "y:m1,m2,m3,y"], "log": ["m1", "m2", "m3", "y", "entry_b"] }),
    );
    assert_eq!(
      bundle.run_defer("entry_defer.js"),
      json!({ "atLoad": [], "value": ["m1:m1", "m2:m1,m2", "m3:m1,m2,m3"], "log": ["m1", "m2", "m3", "deferred"] }),
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_coalesce_boundaries() {
  let files = [
    ("r1.js", "globalThis.__initLog.push('r1'); export const r1 = 'r1';"),
    ("r2.js", "globalThis.__initLog.push('r2'); export const r2 = 'r2';"),
    ("p1.js", "globalThis.__initLog.push('p1'); export const p1 = 'p1';"),
    ("p2.js", "globalThis.__initLog.push('p2'); export const p2 = 'p2';"),
    ("y.js", "globalThis.__initLog.push('y'); export const y = 'y';"),
    (
      "deferred.js",
      "import { r1 } from './r1.js'; import { r2 } from './r2.js'; import { p1 } from './p1.js'; import { p2 } from './p2.js'; globalThis.__initLog.push('deferred'); export const value = [r1, r2, p1, p2];",
    ),
    (
      "entry_defer.js",
      "import defer * as d from './deferred.js'; export const read = () => d.value;",
    ),
    (
      "entry_rev_1.js",
      "import { r1 } from './r1.js'; import { r2 } from './r2.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_rev_1'); export const result = [r1, r2, y];",
    ),
    (
      "entry_rev_2.js",
      "import { r2 } from './r2.js'; import { r1 } from './r1.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_rev_2'); export const result = [r2, r1, y];",
    ),
    (
      "entry_sub_1.js",
      "import { p1 } from './p1.js'; import { p2 } from './p2.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_sub_1'); export const result = [p1, p2, y];",
    ),
    (
      "entry_sub_2.js",
      "import { p1 } from './p1.js'; import defer * as p2ns from './p2.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_sub_2'); export const result = [p1, y]; export const readP2 = () => p2ns.p2;",
    ),
  ];
  let bundle = TempBundle::build(
    "coalesce-boundaries",
    &files,
    &["entry_defer", "entry_rev_1", "entry_rev_2", "entry_sub_1", "entry_sub_2"],
    BundlerOptions::default(),
  )
  .await;
  // Different orders (`r1`/`r2`) and different consumer subsets (`p1`/`p2`) must stay separate.
  assert_eq!(bundle.init_files(), vec!["p1.init.js", "p2.init.js", "r1.init.js", "r2.init.js"]);
  assert_eq!(bundle.run_eager("entry_rev_1.js")["log"], json!(["r1", "r2", "y", "entry_rev_1"]));
  assert_eq!(bundle.run_eager("entry_rev_2.js")["log"], json!(["r2", "r1", "y", "entry_rev_2"]));
  assert_eq!(bundle.run_eager("entry_sub_1.js")["log"], json!(["p1", "p2", "y", "entry_sub_1"]));
  assert_eq!(
    bundle.run_node(
      "entry_sub_2.js",
      "",
      "const atLoad = [...globalThis.__initLog]; const p2 = mod.readP2(); console.log(JSON.stringify({ atLoad, p2, log: globalThis.__initLog }));",
    ),
    json!({ "atLoad": ["p1", "y", "entry_sub_2"], "p2": "p2", "log": ["p1", "y", "entry_sub_2", "p2"] }),
  );
  assert_eq!(
    bundle.run_defer("entry_defer.js"),
    json!({ "atLoad": [], "value": ["r1", "r2", "p1", "p2"], "log": ["r1", "r2", "p1", "p2", "deferred"] }),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_coalesce_tla() {
  let files = [
    (
      "t1.js",
      "globalThis.__initLog.push('t1:before'); await Promise.resolve(); globalThis.__initLog.push('t1:after'); export const t1 = 't1';",
    ),
    ("t2.js", "globalThis.__initLog.push('t2'); export const t2 = 't2';"),
    ("y.js", "globalThis.__initLog.push('y'); export const y = 'y';"),
    (
      "deferred.js",
      "import { t1 } from './t1.js'; import { t2 } from './t2.js'; globalThis.__initLog.push('deferred'); export const value = [t1, t2];",
    ),
    (
      "entry_defer.js",
      "import defer * as d from './deferred.js'; export const read = () => d.value;",
    ),
    (
      "entry_eager.js",
      "import { t1 } from './t1.js'; import { t2 } from './t2.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_eager'); export const result = [t1, t2, y];",
    ),
    ("entry_y.js", "import { y } from './y.js'; export const value = y;"),
  ];
  let bundle = TempBundle::build(
    "coalesce-tla",
    &files,
    &["entry_defer", "entry_eager", "entry_y"],
    BundlerOptions::default(),
  )
  .await;
  assert_eq!(bundle.init_files(), vec!["t1.init.js", "t2.init.js"]);
  assert!(bundle.assets["t1.init.js"].contains("await init_t1();"));
  assert_eq!(
    bundle.run_eager("entry_eager.js"),
    json!({ "result": ["t1", "t2", "y"], "log": ["t1:before", "t2", "y", "t1:after", "entry_eager"] }),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_already_loaded() {
  let files = [
    ("a1.js", "globalThis.__initLog.push('a1'); export const a1 = 'a1';"),
    ("a2.js", "globalThis.__initLog.push('a2'); export const a2 = 'a2';"),
    ("s.js", "globalThis.__initLog.push('s'); export const s = 's';"),
    ("shared.js", "globalThis.__initLog.push('shared'); export const shared = 'shared';"),
    (
      "b.js",
      "import { s } from './s.js'; globalThis.__initLog.push('b:' + s); export const b = 'b';",
    ),
    (
      "c.js",
      "import { s } from './s.js'; globalThis.__initLog.push('c:' + s); export const c = 'c';",
    ),
    ("lib/package.json", r#"{"sideEffects":false}"#),
    (
      "lib/barrel.js",
      "export { a1 } from '../a1.js'; export { b } from '../b.js'; export { a2 } from '../a2.js'; export { c } from '../c.js'; export { s } from '../s.js';",
    ),
    (
      "deferred.js",
      "import { a1 } from './a1.js'; import { a2 } from './a2.js'; import { b } from './b.js'; import { c } from './c.js'; import { s } from './s.js'; globalThis.__initLog.push('deferred'); export const value = [a1, b, a2, c, s];",
    ),
    (
      "entry_defer.js",
      "import { shared } from './shared.js'; import defer * as d from './deferred.js'; export const read = () => [shared, ...d.value];",
    ),
    (
      "entry_1.js",
      "import { a1, b, a2, c } from './lib/barrel.js'; import { shared } from './shared.js'; globalThis.__initLog.push('entry_1'); export const result = [a1, b, a2, c, shared];",
    ),
    (
      "entry_2.js",
      "import { a1, a2, s } from './lib/barrel.js'; import { shared } from './shared.js'; globalThis.__initLog.push('entry_2'); export const result = [a1, a2, s, shared];",
    ),
    (
      "entry_3.js",
      "import { b } from './b.js'; import { shared } from './shared.js'; export const result = [b, shared];",
    ),
    (
      "entry_4.js",
      "import { c } from './c.js'; import { shared } from './shared.js'; export const result = [c, shared];",
    ),
  ];
  let bundle = TempBundle::build(
    "already-loaded",
    &files,
    &["entry_defer", "entry_1", "entry_2", "entry_3", "entry_4"],
    BundlerOptions::default(),
  )
  .await;
  // `b` and `c` get no init chunks because `b` already transitively loads `shared`.
  assert_eq!(bundle.init_files(), vec!["a1.init.js", "a2.init.js"]);
  // `a2` stays after `b` even though `a2` lives in `a1`'s earlier host chunk.
  assert_eq!(
    bundle.run_eager("entry_1.js"),
    json!({ "result": ["a1", "b", "a2", "c", "shared"], "log": ["a1", "shared", "s", "b:s", "a2", "c:s", "entry_1"] }),
  );
  assert_eq!(
    bundle.run_eager("entry_2.js"),
    json!({ "result": ["a1", "a2", "s", "shared"], "log": ["a1", "a2", "shared", "s", "entry_2"] }),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_noop_skip() {
  let files = [
    ("pure.js", "export function double(n) { return n * 2; }"),
    ("s1.js", "globalThis.__initLog.push('s1'); export const s1 = 's1';"),
    ("s2.js", "globalThis.__initLog.push('s2'); export const s2 = 's2';"),
    ("y.js", "globalThis.__initLog.push('y'); export const y = 'y';"),
    (
      "deferred.js",
      "import { double } from './pure.js'; import { s1 } from './s1.js'; import { s2 } from './s2.js'; globalThis.__initLog.push('deferred'); export const value = [double(3), s1, s2];",
    ),
    (
      "entry_defer.js",
      "import defer * as d from './deferred.js'; export const read = () => d.value;",
    ),
    (
      "entry_a.js",
      "import { s1 } from './s1.js'; import { double } from './pure.js'; import { s2 } from './s2.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_a'); export const result = [s1, double(2), s2, y];",
    ),
    (
      "entry_b.js",
      "import { s1 } from './s1.js'; import { s2 } from './s2.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_b'); export const result = [s1, s2, y];",
    ),
    (
      "entry_pure.js",
      "import { double } from './pure.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_pure'); export const result = [double(5), y];",
    ),
  ];
  let bundle = TempBundle::build(
    "noop-skip",
    &files,
    &["entry_defer", "entry_a", "entry_b", "entry_pure"],
    BundlerOptions::default(),
  )
  .await;
  // `pure` gets no init chunk and does not block coalescing `s1` + `s2`.
  assert_eq!(bundle.init_files(), vec!["s2.init.js"]);
  assert!(bundle.assets["s2.init.js"].contains("init_s1();\ninit_s2();"));
  assert_eq!(
    bundle.run_eager("entry_a.js"),
    json!({ "result": ["s1", 4, "s2", "y"], "log": ["s1", "s2", "y", "entry_a"] }),
  );
  assert_eq!(
    bundle.run_eager("entry_b.js"),
    json!({ "result": ["s1", "s2", "y"], "log": ["s1", "s2", "y", "entry_b"] }),
  );
  assert_eq!(
    bundle.run_eager("entry_pure.js"),
    json!({ "result": [10, "y"], "log": ["y", "entry_pure"] }),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_tla_promise_gate() {
  let files = [
    ("a.js", "globalThis.__initLog.push('a'); globalThis.__finishB?.(); export const a = 2;"),
    (
      "b.js",
      "globalThis.__initLog.push('b-start'); if (globalThis.__useGate) { await new Promise((r) => { globalThis.__finishB = r; }); } else { await Promise.resolve(); } globalThis.__initLog.push('b-end'); export const b = 1;",
    ),
    ("later.js", "import { b } from './b.js'; export function later() { return b; }"),
    (
      "eager.js",
      "import { b } from './b.js'; import { a } from './a.js'; import { later } from './later.js'; export const result = [b, a, later()];",
    ),
    (
      "defer.js",
      "import defer * as a from './a.js'; import defer * as l from './later.js'; export const read = () => [a.a, l.later()];",
    ),
  ];
  let bundle = TempBundle::build(
    "tla-promise-gate",
    &files,
    &["b", "defer", "eager"],
    BundlerOptions { preserve_modules: Some(true), ..Default::default() },
  )
  .await;
  assert_eq!(bundle.init_files(), vec!["_virtual/a.init.js"]);
  assert_eq!(
    bundle.run_node(
      "eager.js",
      "globalThis.__useGate = true;",
      "console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));",
    ),
    json!({ "result": [1, 2, 1], "log": ["b-start", "a", "b-end"] }),
  );
  assert_eq!(
    bundle.run_node(
      "defer.js",
      "globalThis.__useGate = false;",
      "const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));",
    ),
    json!({ "atLoad": ["b-start", "b-end"], "value": [2, 1], "log": ["b-start", "b-end", "a"] }),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_tla_setup_before_feature() {
  for shared_setup in [false, true] {
    let other_src = if shared_setup {
      "import { started } from './startup.js'; import './setup.js'; export const result = started;"
    } else {
      "import { started } from './startup.js'; export const result = started;"
    };
    let files = [
      (
        "startup.js",
        "globalThis.__initLog.push('startup-begin'); await new Promise((r) => setImmediate(r)); globalThis.__initLog.push('startup-end'); export const started = 1;",
      ),
      (
        "setup.js",
        "globalThis.__initLog.push('setup'); globalThis.__apiConfig = { base: 'https://example.com' };",
      ),
      (
        "feature.js",
        "globalThis.__initLog.push('feature'); export const apiBase = globalThis.__apiConfig.base;",
      ),
      (
        "eager.js",
        "import { started } from './startup.js'; import './setup.js'; import { apiBase } from './feature.js'; export const result = [started, apiBase];",
      ),
      ("other.js", other_src),
      (
        "defer.js",
        "import defer * as feature from './feature.js'; export function read() { globalThis.__apiConfig = { base: 'https://example.com' }; return feature.apiBase; }",
      ),
    ];
    for minify in [None, Some(RawMinifyOptions::Bool(false)), Some(RawMinifyOptions::Bool(true))] {
      let bundle = TempBundle::build(
        "tla-setup",
        &files,
        &["defer", "eager", "other"],
        BundlerOptions { minify: minify.clone(), ..Default::default() },
      )
      .await;
      assert_eq!(
        bundle.init_files(),
        Vec::<&str>::new(),
        "shared_setup={shared_setup} minify={minify:?}",
      );
      assert_eq!(
        bundle.run_eager("eager.js"),
        json!({ "result": [1, "https://example.com"], "log": ["startup-begin", "startup-end", "setup", "feature"] }),
      );
      assert_eq!(
        bundle.run_defer("defer.js"),
        json!({ "atLoad": [], "value": "https://example.com", "log": ["feature"] }),
      );
      let expected_other_log = if shared_setup {
        json!(["startup-begin", "startup-end", "setup"])
      } else {
        json!(["startup-begin", "startup-end"])
      };
      assert_eq!(bundle.run_eager("other.js"), json!({ "result": 1, "log": expected_other_log }),);
    }
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_declined_limit() {
  let files = [
    ("a.js", "globalThis.__initLog.push('a'); export const a = 'a';"),
    ("x.js", "globalThis.__initLog.push('x'); export const x = 'x';"),
    ("w.js", "globalThis.__initLog.push('w'); export const w = 'w';"),
    ("m0.js", "globalThis.__initLog.push('m0'); export const m0 = 'm0';"),
    (
      "m1.js",
      "import { w } from './w.js'; import { a } from './a.js'; globalThis.__initLog.push('m1'); export const m1 = [w, a];",
    ),
    ("m2.js", "import { x } from './x.js'; globalThis.__initLog.push('m2'); export const m2 = x;"),
    (
      "entry1.js",
      "import { m0 } from './m0.js'; import { m1 } from './m1.js'; import { m2 } from './m2.js'; globalThis.__initLog.push('entry1'); export const result = [m0, m1, m2];",
    ),
    (
      "entry2.js",
      "import { m0 } from './m0.js'; import { m1 } from './m1.js'; import { m2 } from './m2.js'; export const r2 = [m0, m1, m2];",
    ),
    ("entry_a.js", "import { a } from './a.js'; export const ea = a;"),
    ("entry_x.js", "import { x } from './x.js'; export const ex = x;"),
    ("entry_w.js", "import { w } from './w.js'; export const ew = w;"),
    (
      "entry_defer.js",
      "import defer * as a from './a.js'; import defer * as x from './x.js'; export const read = () => [a.a, x.x];",
    ),
  ];
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "declined-limit",
      &files,
      &["entry_a", "entry_x", "entry_w", "entry_defer", "entry1", "entry2"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    assert_eq!(bundle.init_files(), Vec::<&str>::new());
    // `a` must run before `x` (and neither ahead of `w` and `m0`).
    assert_eq!(
      bundle.run_eager("entry1.js"),
      json!({ "result": ["m0", ["w", "a"], "x"], "log": ["w", "m0", "a", "m1", "x", "m2", "entry1"] }),
    );
    assert_eq!(
      bundle.run_defer("entry_defer.js"),
      json!({ "atLoad": [], "value": ["a", "x"], "log": ["a", "x"] }),
    );
  }

  // Sibling importers in a common chunk (no dependency from `m2` to `m1`): `m1`'s `d` staying in
  // the body after `s` must still block `m2` from hoisting `x` ahead of `d`.
  let sibling_common_files = [
    ("d.js", "globalThis.__initLog.push('d'); export const d = 'd';"),
    ("x.js", "globalThis.__initLog.push('x'); export const x = 'x';"),
    ("w.js", "globalThis.__initLog.push('w'); export const w = 'w';"),
    ("s.js", "globalThis.__initLog.push('s'); export const s = 's';"),
    ("m0.js", "import { w } from './w.js'; globalThis.__initLog.push('m0'); export const m0 = w;"),
    (
      "m1.js",
      "import { s } from './s.js'; import { d } from './d.js'; globalThis.__initLog.push('m1'); export const m1 = [s, d];",
    ),
    ("m2.js", "import { x } from './x.js'; globalThis.__initLog.push('m2'); export const m2 = x;"),
    ("m3.js", "globalThis.__initLog.push('m3'); export const m3 = 'm3';"),
    (
      "entry1.js",
      "import { m0 } from './m0.js'; import { m1 } from './m1.js'; import { m2 } from './m2.js'; import { m3 } from './m3.js'; globalThis.__initLog.push('entry1'); export const result = [m0, m1, m2, m3];",
    ),
    (
      "entry2.js",
      "import { m0 } from './m0.js'; import { m1 } from './m1.js'; import { m2 } from './m2.js'; import { m3 } from './m3.js'; export const r2 = [m0, m1, m2, m3];",
    ),
    ("entry_d.js", "import { d } from './d.js'; export const ed = d;"),
    ("entry_x.js", "import { x } from './x.js'; export const ex = x;"),
    ("entry_w.js", "import { w } from './w.js'; export const ew = w;"),
    ("entry_s.js", "import { s } from './s.js'; export const es = s;"),
    (
      "entry_defer.js",
      "import defer * as d from './d.js'; import defer * as x from './x.js'; import defer * as s from './s.js'; export const read = () => [d.d, x.x, s.s];",
    ),
  ];
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "declined-sibling-common",
      &sibling_common_files,
      &["entry_d", "entry_x", "entry_w", "entry_s", "entry_defer", "entry1", "entry2"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    assert_eq!(bundle.init_files(), Vec::<&str>::new(), "format={format:?}");
    assert!(
      bundle.assets.values().any(|code| {
        code.contains(r#"globalThis.__initLog.push("m0")"#)
          && code.contains(r#"globalThis.__initLog.push("m1")"#)
          && code.contains(r#"globalThis.__initLog.push("m2")"#)
          && code.contains(r#"globalThis.__initLog.push("m3")"#)
      }),
      "expected `m0`..`m3` to share one common chunk"
    );
    assert_eq!(
      bundle.run_eager("entry1.js"),
      json!({ "result": ["w", ["s", "d"], "x", "m3"], "log": ["w", "m0", "s", "d", "m1", "x", "m2", "m3", "entry1"] }),
    );
    assert_eq!(
      bundle.run_defer("entry_defer.js"),
      json!({ "atLoad": [], "value": ["d", "x", "s"], "log": ["d", "x", "s"] }),
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_declined_later_importer() {
  // Repro from PR #12142: `y` runs before `entry_main` in chunk module order, `s` stays in `y`'s
  // body, so `a` cannot get an init in `y`; `y` must not block `entry_main`'s init of `a` at pos 0.
  let same_module_files = [
    ("a.js", "globalThis.__initLog.push('a'); export const a = 'a';"),
    ("s.js", "globalThis.__initLog.push('s'); export const s = 's';"),
    ("w.js", "globalThis.__initLog.push('w'); export const w = 'w';"),
    (
      "y.js",
      "import { s } from './s.js'; import { a } from './a.js'; globalThis.__initLog.push('y'); export const y = [s, a];",
    ),
    (
      "deferred.js",
      "import { a } from './a.js'; import { s } from './s.js'; globalThis.__initLog.push('deferred'); export const value = [a, s];",
    ),
    (
      "entry_main.js",
      "import { a } from './a.js'; import { w } from './w.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_main'); export const result = [a, w, y];",
    ),
    (
      "entry_defer.js",
      "import defer * as d from './deferred.js'; export const read = () => d.value;",
    ),
    ("entry_a.js", "import { a } from './a.js'; export const ea = a;"),
  ];
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "declined-later-same",
      &same_module_files,
      &["entry_defer", "entry_a", "entry_main"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    let expected_init_files =
      if matches!(format, OutputFormat::Esm) { vec!["a.init.js"] } else { Vec::<&str>::new() };
    assert_eq!(bundle.init_files(), expected_init_files, "format={format:?}");
    assert!(
      bundle.assets["entry_main.js"].contains(r#"globalThis.__initLog.push("y")"#),
      "expected `y` in `entry_main.js`:\n{}",
      bundle.assets["entry_main.js"]
    );
    assert_eq!(
      bundle.run_eager("entry_main.js"),
      json!({ "result": ["a", "w", ["s", "a"]], "log": ["a", "w", "s", "y", "entry_main"] }),
    );
    assert_eq!(
      bundle.run_defer("entry_defer.js"),
      json!({ "atLoad": [], "value": ["a", "s"], "log": ["a", "s", "deferred"] }),
    );
  }

  // Same shape without `s`: `y` imports `w` (AtLoad) then `a`, so `a` is the first stayed module
  // in `y`, while `entry_main` initializes `a` before `w`.
  let after_at_load_files = [
    ("a.js", "globalThis.__initLog.push('a'); export const a = 'a';"),
    ("w.js", "globalThis.__initLog.push('w'); export const w = 'w';"),
    (
      "y.js",
      "import { w } from './w.js'; import { a } from './a.js'; globalThis.__initLog.push('y'); export const y = [w, a];",
    ),
    (
      "entry_main.js",
      "import { a } from './a.js'; import { w } from './w.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_main'); export const result = [a, w, y];",
    ),
    ("entry_defer.js", "import defer * as a from './a.js'; export const read = () => a.a;"),
    ("entry_a.js", "import { a } from './a.js'; export const ea = a;"),
    ("entry_w.js", "import { w } from './w.js'; export const ew = w;"),
  ];
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "declined-later-after-at-load",
      &after_at_load_files,
      &["entry_defer", "entry_a", "entry_w", "entry_main"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    let expected_init_files =
      if matches!(format, OutputFormat::Esm) { vec!["a.init.js"] } else { Vec::<&str>::new() };
    assert_eq!(bundle.init_files(), expected_init_files, "format={format:?}");
    assert!(
      bundle.assets["entry_main.js"].contains(r#"globalThis.__initLog.push("y")"#),
      "expected `y` in `entry_main.js`:\n{}",
      bundle.assets["entry_main.js"]
    );
    assert_eq!(
      bundle.run_eager("entry_main.js"),
      json!({ "result": ["a", "w", ["w", "a"]], "log": ["a", "w", "y", "entry_main"] }),
    );
    assert_eq!(
      bundle.run_defer("entry_defer.js"),
      json!({ "atLoad": [], "value": "a", "log": ["a"] }),
    );
  }

  // Same shape when `entry_main` imports a sibling `a_other` sharing `a`'s host chunk and `y` is
  // only reached after `a_other`: `y`'s stayed-in-body `a` must not block `entry_main`'s `a_other`.
  let shared_host_files = [
    ("a_other.js", "globalThis.__initLog.push('a_other'); export const a_other = 'a_other';"),
    ("a.js", "globalThis.__initLog.push('a'); export const a = 'a';"),
    ("s.js", "globalThis.__initLog.push('s'); export const s = 's';"),
    ("w.js", "globalThis.__initLog.push('w'); export const w = 'w';"),
    (
      "y.js",
      "import { s } from './s.js'; import { a } from './a.js'; globalThis.__initLog.push('y'); export const y = [s, a];",
    ),
    (
      "deferred.js",
      "import { a_other } from './a_other.js'; import { a } from './a.js'; import { s } from './s.js'; globalThis.__initLog.push('deferred'); export const value = [a_other, a, s];",
    ),
    (
      "entry_main.js",
      "import { a_other } from './a_other.js'; import { w } from './w.js'; import { y } from './y.js'; globalThis.__initLog.push('entry_main'); export const result = [a_other, w, y];",
    ),
    (
      "entry_defer.js",
      "import defer * as d from './deferred.js'; export const read = () => d.value;",
    ),
    (
      "entry_ab.js",
      "import { a_other } from './a_other.js'; import { a } from './a.js'; export const ab = [a_other, a];",
    ),
  ];
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "declined-later-shared-host",
      &shared_host_files,
      &["entry_defer", "entry_ab", "entry_main"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    let expected_init_files = if matches!(format, OutputFormat::Esm) {
      vec!["a_other.init.js"]
    } else {
      Vec::<&str>::new()
    };
    assert_eq!(bundle.init_files(), expected_init_files, "format={format:?}");
    assert!(
      bundle.assets["entry_main.js"].contains(r#"globalThis.__initLog.push("y")"#),
      "expected `y` in `entry_main.js`:\n{}",
      bundle.assets["entry_main.js"]
    );
    assert!(
      bundle.assets.values().any(|code| {
        code.contains(r#"globalThis.__initLog.push("a_other")"#)
          && code.contains(r#"globalThis.__initLog.push("a")"#)
      }),
      "expected `a_other` and `a` to share one host chunk"
    );
    assert_eq!(
      bundle.run_eager("entry_main.js"),
      json!({ "result": ["a_other", "w", ["s", "a"]], "log": ["a_other", "w", "s", "a", "y", "entry_main"] }),
    );
    assert_eq!(
      bundle.run_defer("entry_defer.js"),
      json!({ "atLoad": [], "value": ["a_other", "a", "s"], "log": ["a_other", "a", "s", "deferred"] }),
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_declined_prereq_setup_and_siblings() {
  // Regression from review of PR #12142: `f` imports setup `w` then shared feature `s`, `h`
  // imports `f` then `s` again, and `f`/`h`/`x` share a common chunk. `h -> s` must NOT suppress
  // `f`'s earlier prerequisite (`w` before `s`) even though `h` proposes `s` at pos 0.
  let setup_prereq_files = [
    (
      "w.js",
      "globalThis.__initLog.push('w'); globalThis.__setupReady = true; export const w = 'w';",
    ),
    ("s.js", "globalThis.__initLog.push('s'); export const s = globalThis.__setupReady === true;"),
    (
      "f.js",
      "import { w } from './w.js'; import { s } from './s.js'; globalThis.__initLog.push('f'); export const f = [w, s];",
    ),
    (
      "h.js",
      "import { f } from './f.js'; import { s } from './s.js'; globalThis.__initLog.push('h'); export const h = [f, s];",
    ),
    ("x.js", "globalThis.__initLog.push('x'); export const x = 'x';"),
    (
      "entry_defer.js",
      "import defer * as feature from './s.js'; export const read = () => [feature.s];",
    ),
    ("entry_w.js", "import { w } from './w.js'; export const result = w;"),
    (
      "entry_main.js",
      "import { h } from './h.js'; import { x } from './x.js'; globalThis.__initLog.push('entry_main'); export const result = [h, x];",
    ),
    (
      "entry_next.js",
      "import { h } from './h.js'; import { x } from './x.js'; globalThis.__initLog.push('entry_next'); export const result = [h, x];",
    ),
  ];
  for (format, minify) in [
    (OutputFormat::Esm, None),
    (OutputFormat::Cjs, None),
    (OutputFormat::Esm, Some(RawMinifyOptions::Bool(true))),
  ] {
    let bundle = TempBundle::build(
      "declined-prereq-setup",
      &setup_prereq_files,
      &["entry_defer", "entry_w", "entry_main", "entry_next"],
      BundlerOptions { format: Some(format), minify: minify.clone(), ..Default::default() },
    )
    .await;
    assert_eq!(bundle.init_files(), Vec::<&str>::new(), "format={format:?} minify={minify:?}");
    if minify.is_none() {
      assert!(
        bundle.assets.values().any(|code| {
          code.contains(r#"globalThis.__initLog.push("f")"#)
            && code.contains(r#"globalThis.__initLog.push("h")"#)
            && code.contains(r#"globalThis.__initLog.push("x")"#)
        }),
        "expected `f`, `h`, and `x` to share one common chunk"
      );
    }
    assert_eq!(
      bundle.run_eager("entry_main.js"),
      json!({ "result": [[["w", true], true], "x"], "log": ["w", "s", "f", "h", "x", "entry_main"] }),
    );
    assert_eq!(
      bundle.run_eager("entry_next.js"),
      json!({ "result": [[["w", true], true], "x"], "log": ["w", "s", "f", "h", "x", "entry_next"] }),
    );
    assert_eq!(
      bundle.run_defer("entry_defer.js"),
      json!({ "atLoad": [], "value": [false], "log": ["s"] }),
    );
  }

  // Non-root sibling subtrees inside one entry chunk (`entry_main` imports `g` then `f`; both
  // import deferred modules through a side-effect-free barrel so neither splits out and both go
  // through `add_declined_inits`): `g` runs before `f`, so `f`'s stayed `a` (after `s`) must not
  // block `g`'s declined init of `a` before `w`.
  let sibling_subtree_files = [
    ("a.js", "globalThis.__initLog.push('a'); export const a = 'a';"),
    ("s.js", "globalThis.__initLog.push('s'); export const s = 's';"),
    ("w.js", "globalThis.__initLog.push('w'); export const w = 'w';"),
    ("lib/package.json", r#"{"sideEffects":false}"#),
    ("lib/barrel.js", "export { s } from '../s.js'; export { a } from '../a.js';"),
    (
      "g.js",
      "import { a } from './lib/barrel.js'; import { w } from './w.js'; globalThis.__initLog.push('g'); export const g = [a, w];",
    ),
    (
      "f.js",
      "import { s, a } from './lib/barrel.js'; globalThis.__initLog.push('f'); export const f = [s, a];",
    ),
    (
      "deferred.js",
      "import { a } from './a.js'; import { s } from './s.js'; globalThis.__initLog.push('deferred'); export const value = [a, s];",
    ),
    (
      "entry_main.js",
      "import { g } from './g.js'; import { f } from './f.js'; globalThis.__initLog.push('entry_main'); export const result = [g, f];",
    ),
    (
      "entry_defer.js",
      "import defer * as d from './deferred.js'; export const read = () => d.value;",
    ),
    ("entry_a.js", "import { a } from './a.js'; export const ea = a;"),
    ("entry_w.js", "import { w } from './w.js'; export const ew = w;"),
  ];
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "declined-sibling-subtrees",
      &sibling_subtree_files,
      &["entry_defer", "entry_a", "entry_w", "entry_main"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    let expected_init_files =
      if matches!(format, OutputFormat::Esm) { vec!["a.init.js"] } else { Vec::<&str>::new() };
    assert_eq!(bundle.init_files(), expected_init_files, "format={format:?}");
    assert!(
      bundle.assets["entry_main.js"].contains(r#"globalThis.__initLog.push("g")"#)
        && bundle.assets["entry_main.js"].contains(r#"globalThis.__initLog.push("f")"#),
      "expected `g` and `f` in `entry_main.js`:\n{}",
      bundle.assets["entry_main.js"]
    );
    assert_eq!(
      bundle.run_eager("entry_main.js"),
      json!({ "result": [["a", "w"], ["s", "a"]], "log": ["a", "w", "g", "s", "f", "entry_main"] }),
    );
  }

  // Tree-shaken `sideEffects: false` barrel between `entry_main` and `y`: `y` is still only
  // reached after `a` and `w`, so `a.init.js` is preserved.
  let barrel_files = [
    ("a.js", "globalThis.__initLog.push('a'); export const a = 'a';"),
    ("s.js", "globalThis.__initLog.push('s'); export const s = 's';"),
    ("w.js", "globalThis.__initLog.push('w'); export const w = 'w';"),
    (
      "y.js",
      "import { s } from './s.js'; import { a } from './a.js'; globalThis.__initLog.push('y'); export const y = [s, a];",
    ),
    ("lib/package.json", r#"{"sideEffects":false}"#),
    ("lib/y_barrel.js", "export { y } from '../y.js';"),
    (
      "deferred.js",
      "import { a } from './a.js'; import { s } from './s.js'; globalThis.__initLog.push('deferred'); export const value = [a, s];",
    ),
    (
      "entry_main.js",
      "import { a } from './a.js'; import { w } from './w.js'; import { y } from './lib/y_barrel.js'; globalThis.__initLog.push('entry_main'); export const result = [a, w, y];",
    ),
    (
      "entry_defer.js",
      "import defer * as d from './deferred.js'; export const read = () => d.value;",
    ),
    ("entry_a.js", "import { a } from './a.js'; export const ea = a;"),
  ];
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "declined-later-barrel",
      &barrel_files,
      &["entry_defer", "entry_a", "entry_main"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    let expected_init_files =
      if matches!(format, OutputFormat::Esm) { vec!["a.init.js"] } else { Vec::<&str>::new() };
    assert_eq!(bundle.init_files(), expected_init_files, "format={format:?}");
    assert!(
      bundle.assets["entry_main.js"].contains(r#"globalThis.__initLog.push("y")"#),
      "expected `y` in `entry_main.js`:\n{}",
      bundle.assets["entry_main.js"]
    );
    assert_eq!(
      bundle.run_eager("entry_main.js"),
      json!({ "result": ["a", "w", ["s", "a"]], "log": ["a", "w", "s", "y", "entry_main"] }),
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_declined_ancestor_stmt_order() {
  // Regression from review of PR #12142: `entry_main -> f -> g`, where `f` imports `g` first and
  // then has stayed imports (`s`, `a`). `f`'s later stayed imports must not block `g`'s declined
  // init of `a` before `w`.
  let ancestor_later_stay_files = [
    (
      "a.js",
      "globalThis.__initLog.push('a'); globalThis.__registered = true; export const value = 'a';",
    ),
    (
      "w.js",
      "globalThis.__initLog.push('w'); export const value = globalThis.__registered === true;",
    ),
    ("s.js", "globalThis.__initLog.push('s'); export const value = 's';"),
    ("lib/package.json", r#"{"sideEffects":false}"#),
    ("lib/g-a.js", "export { value } from '../a.js';"),
    ("lib/f-s.js", "export { value } from '../s.js';"),
    (
      "g.js",
      "import { value as a } from './lib/g-a.js'; import { value as w } from './w.js'; globalThis.__initLog.push('g'); export const value = [a, w];",
    ),
    (
      "f.js",
      "import { value as g } from './g.js'; import { value as s } from './lib/f-s.js'; import { value as a } from './a.js'; globalThis.__initLog.push('f'); export const value = [g, s, a];",
    ),
    (
      "entry_defer.js",
      "import defer * as a from './a.js'; import defer * as s from './s.js'; export const read = () => [a.value, s.value];",
    ),
    (
      "entry_shared.js",
      "import { value as a } from './a.js'; import { value as w } from './w.js'; export const result = [a, w];",
    ),
    (
      "entry_main.js",
      "import { value as f } from './f.js'; globalThis.__initLog.push('entry_main'); export const result = [f];",
    ),
  ];
  for (format, minify) in [
    (OutputFormat::Esm, None),
    (OutputFormat::Cjs, None),
    (OutputFormat::Esm, Some(RawMinifyOptions::Bool(true))),
  ] {
    let bundle = TempBundle::build(
      "declined-ancestor-later-stay",
      &ancestor_later_stay_files,
      &["entry_defer", "entry_shared", "entry_main"],
      BundlerOptions { format: Some(format), minify: minify.clone(), ..Default::default() },
    )
    .await;
    let expected_init_files =
      if matches!(format, OutputFormat::Esm) { vec!["a.init.js"] } else { Vec::<&str>::new() };
    assert_eq!(bundle.init_files(), expected_init_files, "format={format:?} minify={minify:?}");
    if minify.is_none() {
      assert!(
        bundle.assets["entry_main.js"].contains(r#"globalThis.__initLog.push("g")"#)
          && bundle.assets["entry_main.js"].contains(r#"globalThis.__initLog.push("f")"#),
        "expected `g` and `f` in `entry_main.js`:\n{}",
        bundle.assets["entry_main.js"]
      );
    }
    assert_eq!(
      bundle.run_eager("entry_main.js"),
      json!({ "result": [[["a", true], "s", "a"]], "log": ["a", "w", "g", "s", "f", "entry_main"] }),
    );
    assert_eq!(
      bundle.run_defer("entry_defer.js"),
      json!({ "atLoad": [], "value": ["a", "s"], "log": ["a", "s"] }),
    );
  }

  // Same shape when the ancestor `f` itself is the entry root (`entry_main`): its later stayed
  // statements still must not block `g`'s declined init of `a` before `w`.
  let root_ancestor_files = [
    (
      "a.js",
      "globalThis.__initLog.push('a'); globalThis.__registered = true; export const value = 'a';",
    ),
    (
      "w.js",
      "globalThis.__initLog.push('w'); export const value = globalThis.__registered === true;",
    ),
    ("s.js", "globalThis.__initLog.push('s'); export const value = 's';"),
    ("lib/package.json", r#"{"sideEffects":false}"#),
    ("lib/g-a.js", "export { value } from '../a.js';"),
    ("lib/f-s.js", "export { value } from '../s.js';"),
    (
      "g.js",
      "import { value as a } from './lib/g-a.js'; import { value as w } from './w.js'; globalThis.__initLog.push('g'); export const value = [a, w];",
    ),
    (
      "entry_defer.js",
      "import defer * as a from './a.js'; import defer * as s from './s.js'; export const read = () => [a.value, s.value];",
    ),
    (
      "entry_shared.js",
      "import { value as a } from './a.js'; import { value as w } from './w.js'; export const result = [a, w];",
    ),
    (
      "entry_main.js",
      "import { value as g } from './g.js'; import { value as s } from './lib/f-s.js'; import { value as a } from './a.js'; globalThis.__initLog.push('entry_main'); export const result = [g, s, a];",
    ),
  ];
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "declined-root-ancestor-later-stay",
      &root_ancestor_files,
      &["entry_defer", "entry_shared", "entry_main"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    let expected_init_files =
      if matches!(format, OutputFormat::Esm) { vec!["a.init.js"] } else { Vec::<&str>::new() };
    assert_eq!(bundle.init_files(), expected_init_files, "format={format:?}");
    assert!(
      bundle.assets["entry_main.js"].contains(r#"globalThis.__initLog.push("g")"#),
      "expected `g` in `entry_main.js`:\n{}",
      bundle.assets["entry_main.js"]
    );
    assert_eq!(
      bundle.run_eager("entry_main.js"),
      json!({ "result": [["a", true], "s", "a"], "log": ["a", "w", "g", "s", "entry_main"] }),
    );
  }

  // Opposite ancestor order: `f` imports setup `w` and stayed feature `s` BEFORE importing `g`,
  // while `g` imports `s` again. `f`'s earlier stayed `s` MUST block `g` from hoisting `s` ahead
  // of `w`.
  let ancestor_earlier_stay_files = [
    (
      "w.js",
      "globalThis.__initLog.push('w'); globalThis.__setupReady = true; export const w = 'w';",
    ),
    ("s.js", "globalThis.__initLog.push('s'); export const s = globalThis.__setupReady === true;"),
    ("lib/package.json", r#"{"sideEffects":false}"#),
    ("lib/g-s.js", "export { s } from '../s.js';"),
    (
      "g.js",
      "import { s } from './lib/g-s.js'; globalThis.__initLog.push('g'); export const g = s;",
    ),
    (
      "f.js",
      "import { w } from './w.js'; import { s } from './s.js'; import { g } from './g.js'; globalThis.__initLog.push('f'); export const f = [w, s, g];",
    ),
    ("x.js", "globalThis.__initLog.push('x'); export const x = 'x';"),
    (
      "entry_defer.js",
      "import defer * as feature from './s.js'; export const read = () => [feature.s];",
    ),
    ("entry_w.js", "import { w } from './w.js'; export const result = w;"),
    (
      "entry_main.js",
      "import { f } from './f.js'; import { x } from './x.js'; globalThis.__initLog.push('entry_main'); export const result = [f, x];",
    ),
    (
      "entry_next.js",
      "import { f } from './f.js'; import { x } from './x.js'; globalThis.__initLog.push('entry_next'); export const result = [f, x];",
    ),
  ];
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "declined-ancestor-earlier-stay",
      &ancestor_earlier_stay_files,
      &["entry_defer", "entry_w", "entry_main", "entry_next"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    assert_eq!(bundle.init_files(), Vec::<&str>::new(), "format={format:?}");
    assert!(
      bundle.assets.values().any(|code| {
        code.contains(r#"globalThis.__initLog.push("g")"#)
          && code.contains(r#"globalThis.__initLog.push("f")"#)
          && code.contains(r#"globalThis.__initLog.push("x")"#)
      }),
      "expected `g`, `f`, and `x` to share one common chunk"
    );
    assert_eq!(
      bundle.run_eager("entry_main.js"),
      json!({ "result": [["w", true, true], "x"], "log": ["w", "s", "g", "f", "x", "entry_main"] }),
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_external_tla() {
  let files = [
    (
      "node_modules/ext-tla/package.json",
      r#"{"name":"ext-tla","type":"module","exports":"./index.mjs","sideEffects":false}"#,
    ),
    (
      "node_modules/ext-tla/index.mjs",
      "globalThis.__initLog.push('ext-start'); if (globalThis.__useGate) { await new Promise((r) => { globalThis.__finishExt = r; }); } else { await Promise.resolve(); } globalThis.__initLog.push('ext-end'); export const extVal = 1;",
    ),
    (
      "b.js",
      "import { extVal } from 'ext-tla'; globalThis.__initLog.push('b'); export const b = extVal;",
    ),
    (
      "a.js",
      "globalThis.__initLog.push('a'); globalThis.__finishExt?.(); export const a = globalThis.__aVal ?? 2;",
    ),
    (
      "later.js",
      "import { b } from './b.js'; globalThis.__initLog.push('later'); export function later() { return b; }",
    ),
    (
      "eager.js",
      "import { b } from './b.js'; import { a } from './a.js'; import { later } from './later.js'; globalThis.__initLog.push('eager'); export const result = [b, a, later()];",
    ),
    (
      "defer.js",
      "import defer * as a from './a.js'; import defer * as l from './later.js'; export const read = () => [a.a, l.later()];",
    ),
    ("entry_a.js", "import { a } from './a.js'; export const ea = a;"),
  ];
  for preserve_modules in [true, false] {
    let bundle = TempBundle::build(
      "external-tla",
      &files,
      &["b", "defer", "eager", "entry_a"],
      BundlerOptions {
        external: Some(IsExternal::from(vec!["ext-tla".to_string()])),
        preserve_modules: Some(preserve_modules),
        treeshake: TreeshakeOptions::Option(rolldown::InnerOptions {
          module_side_effects: ModuleSideEffects::Boolean(false),
          ..Default::default()
        }),
        ..Default::default()
      },
    )
    .await;
    let expected_init_files =
      if preserve_modules { vec!["_virtual/a.init.js"] } else { vec!["a.init.js", "b.init.js"] };
    assert_eq!(bundle.init_files(), expected_init_files, "preserve_modules={preserve_modules}");
    assert_eq!(
      bundle.run_node(
        "eager.js",
        "globalThis.__useGate = true;",
        "console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));",
      ),
      json!({ "result": [1, 2, 1], "log": ["ext-start", "a", "ext-end", "b", "later", "eager"] }),
    );
    let expected_defer = if preserve_modules {
      json!({ "atLoad": ["ext-start", "ext-end", "b"], "value": [2, 1], "log": ["ext-start", "ext-end", "b", "a", "later"] })
    } else {
      json!({ "atLoad": ["ext-start", "ext-end"], "value": [2, 1], "log": ["ext-start", "ext-end", "a", "b", "later"] })
    };
    assert_eq!(
      bundle.run_node(
        "defer.js",
        "globalThis.__useGate = false;",
        "const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));",
      ),
      expected_defer,
    );
  }

  // `import defer` of an external module under default treeshake also preserves `_virtual/a.init.js`.
  let defer_ext_files = [
    ("b.js", "import defer * as ext from 'ext-tla'; export const b = () => ext.extVal;"),
    ("a.js", "globalThis.__initLog.push('a'); export const a = 2;"),
    ("later.js", "import { b } from './b.js'; export function later() { return b(); }"),
    (
      "eager.js",
      "import { b } from './b.js'; import { a } from './a.js'; import { later } from './later.js'; export const result = [b, a, later];",
    ),
    (
      "defer.js",
      "import defer * as a from './a.js'; import defer * as l from './later.js'; export const read = () => [a.a, l.later()];",
    ),
  ];
  let defer_ext_bundle = TempBundle::build(
    "external-defer",
    &defer_ext_files,
    &["b", "defer", "eager"],
    BundlerOptions {
      external: Some(IsExternal::from(vec!["ext-tla".to_string()])),
      preserve_modules: Some(true),
      ..Default::default()
    },
  )
  .await;
  assert_eq!(defer_ext_bundle.init_files(), vec!["_virtual/a.init.js"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_namespace_write_non_esm_strict_auto() {
  // Pure-strict CJS, IIFE, and UMD chunks emit `"use strict"` so writes throw `TypeError`.
  let base_files = [
    ("x.js", "globalThis.__initLog.push('x'); export let a = 1;"),
    ("inner.js", "globalThis.__initLog.push('inner'); export let b = 1;"),
    ("reexport.js", "import defer * as dns from './x.js'; export { dns };"),
    ("wrap.js", "import * as inner from './inner.js'; export { inner };"),
    (
      "main.js",
      r"import defer * as ns from './x.js';
import defer * as wrap from './wrap.js';
import { dns } from './reexport.js';
import * as eagerWrap from './reexport.js';
const err = (fn) => { try { fn(); return 'none'; } catch (e) { return e.constructor.name; } };
export const result = {
  set: err(() => { ns.a = 2; }),
  computed: err(() => { ns['a'] = 2; }),
  thenSet: err(() => { ns.then = 2; }),
  surrogate: err(() => { ns['\ud800'] = 2; }),
  reexport: err(() => { dns.a = 2; }),
  throughEager: err(() => { eagerWrap.dns.a = 2; }),
  afterPlain: [...globalThis.__initLog],
  nestedInner: err(() => { wrap.inner.b = 2; }),
  update: err(() => { ns.a += 1; }),
  del: err(() => { delete ns.a; }),
  val: ns.a,
};",
    ),
  ];

  for (format, minify) in [
    (OutputFormat::Cjs, None),
    (OutputFormat::Cjs, Some(RawMinifyOptions::Bool(true))),
    (OutputFormat::Iife, None),
    (OutputFormat::Umd, None),
  ] {
    let bundle = TempBundle::build(
      "ns-write-auto",
      &base_files,
      &["main"],
      BundlerOptions {
        format: Some(format),
        name: matches!(format, OutputFormat::Iife | OutputFormat::Umd).then(|| "lib".to_string()),
        minify: minify.clone(),
        ..Default::default()
      },
    )
    .await;
    let code = &bundle.assets["main.js"];
    assert!(
      code.starts_with("\"use strict\";") || code.starts_with("'use strict';"),
      "expected strict directive for {format:?} minify={minify:?}:\n{code}",
    );
    let actual = if matches!(format, OutputFormat::Iife | OutputFormat::Umd) {
      let script = "import fs from 'node:fs'; import vm from 'node:vm'; const ctx = { __initLog: [] }; vm.runInNewContext(fs.readFileSync('./main.js', 'utf8'), ctx); console.log(JSON.stringify({ result: ctx.lib.result }));";
      let output = Command::new("node")
        .current_dir(&bundle.dist_dir)
        .args(["--input-type=module", "-e", script])
        .output()
        .expect("Node.js should run");
      assert!(
        output.status.success(),
        "running {format:?} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
      );
      serde_json::from_slice(&output.stdout).expect("Node stdout should be valid JSON")
    } else {
      bundle.run_node("main.js", "", "console.log(JSON.stringify({ result: mod.result }));")
    };
    assert_eq!(
      actual,
      json!({
        "result": {
          "set": "TypeError",
          "computed": "TypeError",
          "thenSet": "TypeError",
          "surrogate": "TypeError",
          "reexport": "TypeError",
          "throughEager": "TypeError",
          "afterPlain": [],
          "nestedInner": "TypeError",
          "update": "TypeError",
          "del": "TypeError",
          "val": 1,
        }
      }),
      "format={format:?} minify={minify:?}",
    );
  }

  // Non-entry dynamic chunk gets `"use strict"` even when the entry chunk already has it.
  let split_bundle = TempBundle::build(
    "ns-write-split",
    &[
      ("x.js", "globalThis.__initLog.push('x'); export let a = 1;"),
      (
        "writer.js",
        "import defer * as ns from './x.js'; export function run() { try { ns.a = 2; return 'none'; } catch (e) { return e.constructor.name; } }",
      ),
      ("main.js", "'use strict'; export const load = () => import('./writer.js');"),
    ],
    &["main"],
    BundlerOptions { format: Some(OutputFormat::Cjs), ..Default::default() },
  )
  .await;
  assert!(split_bundle.assets["writer.js"].starts_with("\"use strict\";"));
  assert_eq!(
    split_bundle.run_node(
      "main.js",
      "",
      "const w = await mod.load(); console.log(JSON.stringify({ err: w.run(), log: globalThis.__initLog }));",
    ),
    json!({ "err": "TypeError", "log": [] }),
  );

  // External deferred import in CJS output emits `"use strict"` and throws without requiring `ext`.
  let ext_bundle = TempBundle::build(
    "ns-write-ext",
    &[(
      "main.js",
      "import defer * as ns from 'ext'; export const run = () => { try { ns.a = 2; return 'none'; } catch (e) { return e.constructor.name; } };",
    )],
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      external: Some(IsExternal::from(vec!["ext".to_string()])),
      ..Default::default()
    },
  )
  .await;
  assert!(ext_bundle.assets["main.js"].starts_with("\"use strict\";"));
  assert_eq!(
    ext_bundle.run_node("main.js", "", "console.log(JSON.stringify({ err: mod.run() }));"),
    json!({ "err": "TypeError" }),
  );

  // A CommonJS module that already has `"use strict"` still allows chunk-level `"use strict"`.
  let strict_cjs_bundle = TempBundle::build(
    "ns-write-strict-cjs",
    &[
      ("helper.cjs", "\"use strict\"; exports.ok = true;"),
      ("x.js", "export let a = 1;"),
      (
        "main.js",
        "import h from './helper.cjs'; import defer * as ns from './x.js'; export const result = [h.ok, (() => { try { ns.a = 2; return 'none'; } catch (e) { return e.constructor.name; } })()];",
      ),
    ],
    &["main"],
    BundlerOptions { format: Some(OutputFormat::Cjs), ..Default::default() },
  )
  .await;
  assert!(strict_cjs_bundle.assets["main.js"].starts_with("\"use strict\";"));
  assert_eq!(
    strict_cjs_bundle.run_node("main.js", "", "console.log(JSON.stringify(mod.result));"),
    json!([true, "TypeError"]),
  );

  // With `preserveModules`, `main.js` is its own pure-strict chunk while sloppy `t.cjs` stays sloppy.
  let preserved_cjs_bundle = TempBundle::build(
    "ns-write-preserve-cjs",
    &[
      ("t.cjs", "exports.foo = 1; exports.isSloppy = function() { return (function() { return this === globalThis; })(); };"),
      (
        "main.js",
        "import defer * as ns from './t.cjs'; export const result = [(() => { try { ns.foo = 2; return 'none'; } catch (e) { return e.constructor.name; } })(), (() => { try { delete ns.foo; return 'none'; } catch (e) { return e.constructor.name; } })(), delete ns.missing, ns.isSloppy()];",
      ),
    ],
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      preserve_modules: Some(true),
      ..Default::default()
    },
  )
  .await;
  assert!(preserved_cjs_bundle.assets["main.js"].starts_with("\"use strict\";"));
  assert!(!preserved_cjs_bundle.assets["t.js"].contains("use strict"));
  assert_eq!(
    preserved_cjs_bundle.run_node("main.js", "", "console.log(JSON.stringify(mod.result));"),
    json!(["TypeError", "TypeError", true, true]),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_namespace_write_non_esm_addons_and_conditional() {
  // Comment-only addons still allow automatic chunk-level `"use strict"`, while addons containing
  // code (such as a sloppy `intro` with `with`) block it and fall back to `ASSIGN_TO_IMPORT`.
  let comment_banner_bundle = TempBundle::build(
    "ns-write-comment-banner",
    &[
      ("x.js", "export let a = 1;"),
      (
        "main.js",
        "import defer * as ns from './x.js'; export const run = () => { try { ns.a = 2; return 'none'; } catch (e) { return e.constructor.name; } };",
      ),
    ],
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      banner: Some(AddonOutputOption::String(Some("/* header */\n// line\n".to_string()))),
      ..Default::default()
    },
  )
  .await;
  assert!(comment_banner_bundle.assets["main.js"].contains("\"use strict\";"));
  assert_eq!(
    comment_banner_bundle.run_node("main.js", "", "console.log(JSON.stringify(mod.run()));"),
    json!("TypeError"),
  );

  let sloppy_intro_err = TempBundle::try_build(
    "ns-write-sloppy-intro",
    &[("x.js", "export let a = 1;"), ("main.js", "import defer * as ns from './x.js'; ns.a = 2;")],
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      intro: Some(AddonOutputOption::String(Some(
        "with ({ value: 7 }) { globalThis.__initLog.push('intro:' + value); }".to_string(),
      ))),
      ..Default::default()
    },
  )
  .await
  .err()
  .expect("expected ASSIGN_TO_IMPORT when code in intro prevents chunk-level use strict");
  assert_eq!(sloppy_intro_err, vec!["ASSIGN_TO_IMPORT"]);

  // A `"use strict"` directive supplied by `banner`, `intro`, or `postBanner` already activates
  // strict mode in output order, while a CJS `intro` directive after code in `banner` does not.
  let addon_strict_files = [
    ("x.js", "globalThis.__initLog.push('x'); export let a = 1;"),
    (
      "main.js",
      "import defer * as ns from './x.js'; export const run = () => { try { ns.a = 2; return 'none'; } catch (e) { return e.constructor.name; } };",
    ),
  ];
  for (name, options) in [
    (
      "banner",
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        banner: Some(AddonOutputOption::String(Some("/* header */\n\"use strict\";".to_string()))),
        ..Default::default()
      },
    ),
    (
      "intro",
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        intro: Some(AddonOutputOption::String(Some("\"use strict\";".to_string()))),
        ..Default::default()
      },
    ),
    (
      "post-banner",
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        post_banner: Some(AddonOutputOption::String(Some("\"use strict\";".to_string()))),
        ..Default::default()
      },
    ),
  ] {
    let bundle = TempBundle::build(
      &format!("ns-write-strict-{name}"),
      &addon_strict_files,
      &["main"],
      options,
    )
    .await;
    assert_eq!(bundle.assets["main.js"].matches("use strict").count(), 1, "{name}");
    assert_eq!(
      bundle.run_node(
        "main.js",
        "",
        "console.log(JSON.stringify({ err: mod.run(), log: globalThis.__initLog }));",
      ),
      json!({ "err": "TypeError", "log": [] }),
      "{name}",
    );
  }

  let shadowed_intro_err = TempBundle::try_build(
    "ns-write-banner-before-intro-strict",
    &addon_strict_files,
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      banner: Some(AddonOutputOption::String(Some("globalThis.__banner = 1;".to_string()))),
      intro: Some(AddonOutputOption::String(Some("\"use strict\";".to_string()))),
      ..Default::default()
    },
  )
  .await
  .err()
  .expect("expected ASSIGN_TO_IMPORT when banner code precedes CJS intro directive");
  assert_eq!(shadowed_intro_err, vec!["ASSIGN_TO_IMPORT"]);

  // Pure-strict `strict: 'auto'` still emits `"use strict"` for logical assignments and `for-of`
  // so branches that reach the setter throw `TypeError`.
  let conditional_strict = TempBundle::build(
    "ns-write-conditional-auto",
    &[
      ("x.js", "globalThis.__initLog.push('x'); export let zero = 0; export let one = 1;"),
      (
        "main.js",
        "import defer * as ns from './x.js'; const err = (fn) => { try { fn(); return 'none'; } catch (e) { return e.constructor.name; } }; export const result = [ns.one ||= 2, err(() => { ns.zero ||= 2; }), err(() => { for (ns.one of [2]) {} })];",
      ),
    ],
    &["main"],
    BundlerOptions { format: Some(OutputFormat::Cjs), ..Default::default() },
  )
  .await;
  assert!(conditional_strict.assets["main.js"].starts_with("\"use strict\";"));
  assert_eq!(
    conditional_strict.run_node("main.js", "", "console.log(JSON.stringify(mod.result));"),
    json!([1, "TypeError", "TypeError"]),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_namespace_write_non_esm_wrapper_addons() {
  let run_iife = |dist_dir: &std::path::Path| -> Value {
    let script = "import fs from 'node:fs'; import vm from 'node:vm'; const ctx = { __initLog: [] }; vm.runInNewContext(fs.readFileSync('./main.js', 'utf8'), ctx); console.log(JSON.stringify({ result: ctx.__result, log: ctx.__initLog, marker: ctx.lib?.marker ?? null }));";
    let output = Command::new("node")
      .current_dir(dist_dir)
      .args(["--input-type=module", "-e", script])
      .output()
      .expect("Node.js should run");
    assert!(
      output.status.success(),
      "running iife failed\nstdout:\n{}\nstderr:\n{}",
      String::from_utf8_lossy(&output.stdout),
      String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).expect("Node stdout should be valid JSON")
  };

  // Named IIFE with a semicolonless `"use strict"` in `banner` or `postBanner`: ASI applies
  // before `var lib = (function(...)`, so the rendered chunk is strict without `ASSIGN_TO_IMPORT`.
  let named_iife_files = [
    ("x.js", "globalThis.__initLog.push('x'); export const a = 1;"),
    (
      "main.js",
      "import defer * as ns from './x.js'; export const marker = 1; try { ns.a = 2; globalThis.__result = 'none'; } catch (e) { globalThis.__result = e.constructor.name; }",
    ),
  ];
  for (name, options) in [
    (
      "iife-named-asi-banner",
      BundlerOptions {
        format: Some(OutputFormat::Iife),
        name: Some("lib".to_string()),
        banner: Some(AddonOutputOption::String(Some("\"use strict\"".to_string()))),
        ..Default::default()
      },
    ),
    (
      "iife-named-asi-post-banner",
      BundlerOptions {
        format: Some(OutputFormat::Iife),
        name: Some("lib".to_string()),
        post_banner: Some(AddonOutputOption::String(Some("\"use strict\"".to_string()))),
        ..Default::default()
      },
    ),
    (
      "iife-banner-code-with-strict-intro",
      BundlerOptions {
        format: Some(OutputFormat::Iife),
        name: Some("lib".to_string()),
        banner: Some(AddonOutputOption::String(Some("var __outer = 1;".to_string()))),
        intro: Some(AddonOutputOption::String(Some("\"use strict\";".to_string()))),
        ..Default::default()
      },
    ),
  ] {
    let bundle = TempBundle::build(name, &named_iife_files, &["main"], options).await;
    assert_eq!(
      run_iife(&bundle.dist_dir),
      json!({ "result": "TypeError", "log": [], "marker": 1 }),
      "{name}",
    );
  }

  // Anonymous IIFE with semicolonless `"use strict"` parses as a call `"use strict"(function...)`,
  // not a directive prologue, so it must still report `ASSIGN_TO_IMPORT`.
  let anon_iife_files =
    [("x.js", "export const a = 1;"), ("main.js", "import defer * as ns from './x.js'; ns.a = 2;")];
  for (name, options) in [
    (
      "iife-anon-asi-banner",
      BundlerOptions {
        format: Some(OutputFormat::Iife),
        banner: Some(AddonOutputOption::String(Some("\"use strict\"".to_string()))),
        ..Default::default()
      },
    ),
    (
      "iife-anon-asi-post-banner",
      BundlerOptions {
        format: Some(OutputFormat::Iife),
        post_banner: Some(AddonOutputOption::String(Some("\"use strict\"".to_string()))),
        ..Default::default()
      },
    ),
  ] {
    let err = TempBundle::try_build(name, &anon_iife_files, &["main"], options)
      .await
      .err()
      .unwrap_or_else(|| panic!("expected ASSIGN_TO_IMPORT for {name}"));
    assert_eq!(err, vec!["ASSIGN_TO_IMPORT"], "{name}");
  }

  // CJS addon wrappers (`banner` + `footer`) whose enclosing function has `"use strict"` (from
  // the banner or from the entry directive) run the module body in strict mode.
  for (name, main_code, banner) in [
    (
      "cjs-addon-strict-wrapper",
      "import defer * as ns from './x.js'; try { ns.a = 2; globalThis.__result = 'none'; } catch (e) { globalThis.__result = e.constructor.name; }",
      "(function () {\n\"use strict\";",
    ),
    (
      "cjs-wrapped-authored-directive",
      "\"use strict\";\nimport defer * as ns from './x.js'; try { ns.a = 2; globalThis.__result = 'none'; } catch (e) { globalThis.__result = e.constructor.name; }",
      "(function () {",
    ),
  ] {
    let bundle = TempBundle::build(
      name,
      &[("x.js", "globalThis.__initLog.push('x'); export const a = 1;"), ("main.js", main_code)],
      &["main"],
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        banner: Some(AddonOutputOption::String(Some(banner.to_string()))),
        footer: Some(AddonOutputOption::String(Some("})();".to_string()))),
        ..Default::default()
      },
    )
    .await;
    assert_eq!(
      bundle.run_node(
        "main.js",
        "",
        "console.log(JSON.stringify({ result: globalThis.__result, log: globalThis.__initLog }));",
      ),
      json!({ "result": "TypeError", "log": [] }),
      "{name}",
    );
  }

  // Negative controls: a strict IIFE closed before the module body, a sloppy wrapper whose entry
  // directive was stripped by `strict: false`, or a wrapper statement preceding the directive
  // leave the module body sloppy and must still report `ASSIGN_TO_IMPORT`.
  for (name, main_code, strict, banner, footer) in [
    (
      "cjs-closed-strict-banner",
      "import defer * as ns from './x.js'; ns.a = 2;",
      StrictMode::Auto,
      "(function () { \"use strict\"; })();",
      None,
    ),
    (
      "cjs-wrapped-strict-never",
      "\"use strict\";\nimport defer * as ns from './x.js'; ns.a = 2;",
      StrictMode::Never,
      "(function () {",
      Some("})();"),
    ),
    (
      "cjs-wrapped-statement-before-directive",
      "\"use strict\";\nimport defer * as ns from './x.js'; ns.a = 2;",
      StrictMode::Auto,
      "(function () {\nvar __before = 1;",
      Some("})();"),
    ),
  ] {
    let err = TempBundle::try_build(
      name,
      &[("x.js", "export const a = 1;"), ("main.js", main_code)],
      &["main"],
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        strict: Some(strict),
        banner: Some(AddonOutputOption::String(Some(banner.to_string()))),
        footer: footer.map(|f| AddonOutputOption::String(Some(f.to_string()))),
        ..Default::default()
      },
    )
    .await
    .err()
    .unwrap_or_else(|| panic!("expected ASSIGN_TO_IMPORT for {name}"));
    assert_eq!(err, vec!["ASSIGN_TO_IMPORT"], "{name}");
  }
}

#[derive(Debug)]
struct RenderChunkTransformPlugin {
  transform: fn(&str) -> String,
}

impl Plugin for RenderChunkTransformPlugin {
  fn name(&self) -> Cow<'static, str> {
    "render-chunk-transform".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::RenderChunk
  }

  async fn render_chunk(
    &self,
    _ctx: &rolldown_plugin::PluginContext,
    args: &rolldown_plugin::HookRenderChunkArgs<'_>,
  ) -> rolldown_plugin::HookRenderChunkReturn {
    Ok(Some(HookRenderChunkOutput {
      code: (self.transform)(&args.code),
      map: HookTransformOutputMap::Null,
    }))
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_namespace_write_non_esm_jsx_and_render_chunk() {
  let jsx_files = [
    ("x.js", "globalThis.__initLog.push('x'); export const a = 1;"),
    (
      "main.jsx",
      "import defer * as ns from './x.js'; try { ns.a = 2; globalThis.__result = 'none'; } catch (e) { globalThis.__result = e.constructor.name; } globalThis.__jsx = <item />;",
    ),
  ];
  let jsx_preserve = || {
    Some(BundlerTransformOptions {
      jsx: Some(Either::Left("preserve".to_string())),
      ..Default::default()
    })
  };

  // Preserved JSX under a strict banner parses without `ASSIGN_TO_IMPORT`, both when kept as
  // JSX and when lowered in `renderChunk`.
  let kept_jsx = TempBundle::try_build(
    "jsx-preserve-kept",
    &jsx_files,
    &["main.jsx"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      banner: Some(AddonOutputOption::String(Some("\"use strict\";".to_string()))),
      transform: jsx_preserve(),
      ..Default::default()
    },
  )
  .await
  .expect("preserved JSX under strict banner should build");
  assert!(kept_jsx.assets["main.js"].contains("<item />"));

  let lowered_jsx = TempBundle::try_build_with_plugins(
    "jsx-preserve-lowered",
    &jsx_files,
    &["main.jsx"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      banner: Some(AddonOutputOption::String(Some("\"use strict\";".to_string()))),
      transform: jsx_preserve(),
      ..Default::default()
    },
    vec![Plugin::new_shared(RenderChunkTransformPlugin {
      transform: |code| code.replace("<item />", "\"item\""),
    })],
  )
  .await
  .expect("preserved JSX lowered in renderChunk should build");
  assert_eq!(
    lowered_jsx.run_node(
      "main.js",
      "",
      "console.log(JSON.stringify({ result: globalThis.__result, jsx: globalThis.__jsx, log: globalThis.__initLog }));",
    ),
    json!({ "result": "TypeError", "jsx": "item", "log": [] }),
  );

  let direct_files = [
    ("x.js", "globalThis.__initLog.push('x'); export const a = 1;"),
    (
      "main.js",
      "import defer * as ns from './x.js'; try { ns.a = 2; globalThis.__result = 'none'; } catch (e) { globalThis.__result = e.constructor.name; }",
    ),
  ];

  // A `renderChunk` hook supplying top-level `"use strict";` or a strict wrapper suppresses
  // `ASSIGN_TO_IMPORT` even when `intro` has code or `output.strict` is `false`.
  for (name, options, transform, expected_log) in [
    (
      "render-chunk-strict-intro",
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        intro: Some(AddonOutputOption::String(Some(
          "globalThis.__initLog.push('intro');".to_string(),
        ))),
        ..Default::default()
      },
      (|code: &str| format!("\"use strict\";\n{code}")) as fn(&str) -> String,
      json!(["intro"]),
    ),
    (
      "render-chunk-strict-never",
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        strict: Some(StrictMode::Never),
        ..Default::default()
      },
      (|code: &str| format!("\"use strict\";\n{code}")) as fn(&str) -> String,
      json!([]),
    ),
    (
      "render-chunk-strict-wrapper",
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        intro: Some(AddonOutputOption::String(Some(
          "globalThis.__initLog.push('intro');".to_string(),
        ))),
        ..Default::default()
      },
      (|code: &str| format!("(function () {{\n\"use strict\";\n{code}\n}})();"))
        as fn(&str) -> String,
      json!(["intro"]),
    ),
  ] {
    let bundle = TempBundle::try_build_with_plugins(
      name,
      &direct_files,
      &["main"],
      options,
      vec![Plugin::new_shared(RenderChunkTransformPlugin { transform })],
    )
    .await
    .unwrap_or_else(|err| panic!("expected {name} to succeed, got {err:?}"));
    assert_eq!(
      bundle.run_node(
        "main.js",
        "",
        "console.log(JSON.stringify({ result: globalThis.__result, log: globalThis.__initLog }));",
      ),
      json!({ "result": "TypeError", "log": expected_log }),
      "{name}",
    );
  }

  // Negative controls: a sloppy wrapper in `renderChunk` or code prepended before `"use strict";`
  // must still report `ASSIGN_TO_IMPORT`.
  for (name, options, transform) in [
    (
      "render-chunk-sloppy-wrapper",
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        strict: Some(StrictMode::Never),
        ..Default::default()
      },
      (|code: &str| format!("(function () {{\n{code}\n}})();")) as fn(&str) -> String,
    ),
    (
      "render-chunk-shadow-strict",
      BundlerOptions { format: Some(OutputFormat::Cjs), ..Default::default() },
      (|code: &str| format!("globalThis.__before = 1;\n{code}")) as fn(&str) -> String,
    ),
  ] {
    let err = TempBundle::try_build_with_plugins(
      name,
      &direct_files,
      &["main"],
      options,
      vec![Plugin::new_shared(RenderChunkTransformPlugin { transform })],
    )
    .await
    .err()
    .unwrap_or_else(|| panic!("expected ASSIGN_TO_IMPORT for {name}"));
    assert_eq!(err, vec!["ASSIGN_TO_IMPORT"], "{name}");
  }

  // Minified strict CJS addon wrapper keeps writes inside its strict function body.
  let minified_wrapper = TempBundle::build(
    "cjs-addon-strict-wrapper-minify",
    &direct_files,
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      minify: Some(RawMinifyOptions::Bool(true)),
      banner: Some(AddonOutputOption::String(Some("(function () {\n\"use strict\";".to_string()))),
      footer: Some(AddonOutputOption::String(Some("})();".to_string()))),
      ..Default::default()
    },
  )
  .await;
  assert_eq!(
    minified_wrapper.run_node(
      "main.js",
      "",
      "console.log(JSON.stringify({ result: globalThis.__result, log: globalThis.__initLog }));",
    ),
    json!({ "result": "TypeError", "log": [] }),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_namespace_write_non_esm_outer_writes_and_transforms() {
  let direct_files = [
    ("x.js", "globalThis.__initLog.push('x'); export const a = 1;"),
    (
      "main.js",
      "import defer * as ns from './x.js'; try { ns.a = 2; globalThis.__result = 'none'; } catch (e) { globalThis.__result = e.constructor.name; }",
    ),
  ];

  // Unrelated outer writes (same property name `a`, or dynamic computed key) before a strict
  // wrapper must not be mistaken for the deferred namespace write when `minify: true` or
  // `postBanner`/`postFooter` is used.
  for (name, options) in [
    (
      "minified-outer-static-write",
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        minify: Some(RawMinifyOptions::Bool(true)),
        banner: Some(AddonOutputOption::String(Some(
          "globalThis.a = 7; globalThis.__initLog.push('addon:' + globalThis.a); (function () {\n\"use strict\";"
            .to_string(),
        ))),
        footer: Some(AddonOutputOption::String(Some("})();".to_string()))),
        ..Default::default()
      },
    ),
    (
      "minified-outer-dynamic-write",
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        minify: Some(RawMinifyOptions::Bool(true)),
        banner: Some(AddonOutputOption::String(Some(
          "globalThis[globalThis.__reviewKey ?? 'note'] = 7; globalThis.__initLog.push('addon:' + globalThis.note); (function () {\n\"use strict\";"
            .to_string(),
        ))),
        footer: Some(AddonOutputOption::String(Some("})();".to_string()))),
        ..Default::default()
      },
    ),
    (
      "minified-post-banner-strict-wrapper",
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        minify: Some(RawMinifyOptions::Bool(true)),
        post_banner: Some(AddonOutputOption::String(Some(
          "globalThis.a = 7; globalThis.__initLog.push('addon:' + globalThis.a); (function () {\n\"use strict\";"
            .to_string(),
        ))),
        post_footer: Some(AddonOutputOption::String(Some("})();".to_string()))),
        ..Default::default()
      },
    ),
  ] {
    let bundle = TempBundle::build(name, &direct_files, &["main"], options).await;
    assert_eq!(
      bundle.run_node(
        "main.js",
        "",
        "console.log(JSON.stringify({ result: globalThis.__result, log: globalThis.__initLog }));",
      ),
      json!({ "result": "TypeError", "log": ["addon:7"] }),
      "{name}",
    );
  }

  // `renderChunk` adding an outer `globalThis.a = 7` write before opening a strict wrapper works
  // with both `minify: false` and `minify: true`, and also when `renderChunk` edits inside the
  // module body (lowering preserved JSX).
  for minify in [false, true] {
    let bundle = TempBundle::try_build_with_plugins(
      &format!("render-chunk-outer-write-minify-{minify}"),
      &direct_files,
      &["main"],
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        minify: minify.then_some(RawMinifyOptions::Bool(true)),
        intro: Some(AddonOutputOption::String(Some(
          "globalThis.__initLog.push('intro');".to_string(),
        ))),
        ..Default::default()
      },
      vec![Plugin::new_shared(RenderChunkTransformPlugin {
        transform: |code| {
          format!(
            "globalThis.a = 7; globalThis.__initLog.push('addon:' + globalThis.a); (function () {{\n\"use strict\";\n{code}\n}})();"
          )
        },
      })],
    )
    .await
    .unwrap_or_else(|err| panic!("expected renderChunk outer write minify={minify} to succeed: {err:?}"));
    assert_eq!(
      bundle.run_node(
        "main.js",
        "",
        "console.log(JSON.stringify({ result: globalThis.__result, log: globalThis.__initLog }));",
      ),
      json!({ "result": "TypeError", "log": ["addon:7", "intro"] }),
      "minify={minify}",
    );
  }

  let jsx_wrapped = TempBundle::try_build_with_plugins(
    "render-chunk-jsx-lower-inside-strict-wrapper",
    &[
      ("x.js", "globalThis.__initLog.push('x'); export const a = 1;"),
      (
        "main.jsx",
        "import defer * as ns from './x.js'; try { ns.a = 2; globalThis.__result = 'none'; } catch (e) { globalThis.__result = e.constructor.name; } globalThis.__jsx = <item />;",
      ),
    ],
    &["main.jsx"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      minify: Some(RawMinifyOptions::Bool(true)),
      transform: Some(BundlerTransformOptions {
        jsx: Some(Either::Left("preserve".to_string())),
        ..Default::default()
      }),
      ..Default::default()
    },
    vec![Plugin::new_shared(RenderChunkTransformPlugin {
      transform: |code| {
        let lowered = code.replace("<item />", "\"item\"");
        format!(
          "globalThis.a = 7; globalThis[globalThis.__k ?? 'note'] = 8; globalThis.__initLog.push('addon:' + globalThis.a); (function () {{\n\"use strict\";\n{lowered}\n}})();"
        )
      },
    })],
  )
  .await
  .expect("strict wrapper with outer writes and lowered JSX should succeed");
  assert_eq!(
    jsx_wrapped.run_node(
      "main.js",
      "",
      "console.log(JSON.stringify({ result: globalThis.__result, jsx: globalThis.__jsx, log: globalThis.__initLog }));",
    ),
    json!({ "result": "TypeError", "jsx": "item", "log": ["addon:7"] }),
  );

  // Negative controls: a closed strict IIFE before the chunk body or a sloppy `renderChunk`
  // transform still reports `ASSIGN_TO_IMPORT` even when `minify: true`.
  let closed_post_banner_err = TempBundle::try_build(
    "minified-closed-post-banner-strict",
    &direct_files,
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      strict: Some(StrictMode::Never),
      minify: Some(RawMinifyOptions::Bool(true)),
      post_banner: Some(AddonOutputOption::String(Some(
        "globalThis.a = 7; (function () { \"use strict\"; })();".to_string(),
      ))),
      ..Default::default()
    },
  )
  .await
  .err()
  .expect("expected ASSIGN_TO_IMPORT when strict postBanner IIFE closes before chunk body");
  assert_eq!(closed_post_banner_err, vec!["ASSIGN_TO_IMPORT"]);

  let sloppy_jsx_err = TempBundle::try_build_with_plugins(
    "render-chunk-jsx-lower-sloppy",
    &[
      ("x.js", "export const a = 1;"),
      ("main.jsx", "import defer * as ns from './x.js'; ns.a = 2; console.log(<item />);"),
    ],
    &["main.jsx"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      strict: Some(StrictMode::Never),
      transform: Some(BundlerTransformOptions {
        jsx: Some(Either::Left("preserve".to_string())),
        ..Default::default()
      }),
      ..Default::default()
    },
    vec![Plugin::new_shared(RenderChunkTransformPlugin {
      transform: |code| code.replace("<item />", "\"item\""),
    })],
  )
  .await
  .err()
  .expect("expected ASSIGN_TO_IMPORT for lowered JSX in sloppy chunk");
  assert_eq!(sloppy_jsx_err, vec!["ASSIGN_TO_IMPORT"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_namespace_write_non_esm_removed_and_mangled() {
  // Writes dead-code eliminated by minification after a `renderChunk` replacement must not report
  // `ASSIGN_TO_IMPORT` under either `strict: false` or `strict: 'auto'` with a code-bearing intro.
  let debug_files = [
    ("x.js", "globalThis.__initLog.push('x'); export const a = 1;"),
    (
      "main.js",
      "import defer * as ns from './x.js'; if (globalThis.__debugFlag) ns.a = 2; globalThis.a = 7; var local = {}; local.a = 9; globalThis.__initLog.push('ready:' + globalThis.a + ':' + local.a);",
    ),
  ];
  for (name, strict, intro, expected_log) in [
    ("minified-away-strict-never", StrictMode::Never, None, json!(["ready:7:9"])),
    (
      "minified-away-auto-intro",
      StrictMode::Auto,
      Some("globalThis.__initLog.push('intro');"),
      json!(["intro", "ready:7:9"]),
    ),
  ] {
    let bundle = TempBundle::try_build_with_plugins(
      name,
      &debug_files,
      &["main"],
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        strict: Some(strict),
        minify: Some(RawMinifyOptions::Bool(true)),
        intro: intro.map(|s| AddonOutputOption::String(Some(s.to_string()))),
        ..Default::default()
      },
      vec![Plugin::new_shared(RenderChunkTransformPlugin {
        transform: |code| code.replace("globalThis.__debugFlag", "false"),
      })],
    )
    .await
    .unwrap_or_else(|err| panic!("expected {name} to succeed, got {err:?}"));
    assert_eq!(
      bundle.run_node("main.js", "", "console.log(JSON.stringify(globalThis.__initLog));"),
      expected_log,
      "{name}",
    );
  }

  // `renderChunk` wrapping in a strict IIFE while renaming the namespace receiver (e.g. via
  // Terser) succeeds even alongside outer `globalThis` and plain-object writes.
  let direct_files = [
    ("x.js", "globalThis.__initLog.push('x'); export const a = 1;"),
    (
      "main.js",
      "import defer * as ns from './x.js'; try { ns.a = 2; globalThis.__result = 'none'; } catch (e) { globalThis.__result = e.constructor.name; }",
    ),
  ];
  let mangled_strict = TempBundle::try_build_with_plugins(
    "render-chunk-mangled-strict-wrapper",
    &direct_files,
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      strict: Some(StrictMode::Never),
      ..Default::default()
    },
    vec![Plugin::new_shared(RenderChunkTransformPlugin {
      transform: |code| {
        let renamed = code.replace("x_deferred", "u");
        format!(
          "globalThis.a = 7; globalThis[globalThis.__k ?? 'note'] = 8; var local = {{}}; local.a = 9; (function () {{\n\"use strict\";\n{renamed}\n}})();"
        )
      },
    })],
  )
  .await
  .expect("renamed receiver inside strict renderChunk wrapper should succeed");
  assert_eq!(
    mangled_strict.run_node(
      "main.js",
      "",
      "console.log(JSON.stringify({ result: globalThis.__result, log: globalThis.__initLog }));",
    ),
    json!({ "result": "TypeError", "log": [] }),
  );

  // Negative control: renaming the receiver inside a sloppy wrapper must still report
  // `ASSIGN_TO_IMPORT`.
  let mangled_sloppy_err = TempBundle::try_build_with_plugins(
    "render-chunk-mangled-sloppy-wrapper",
    &direct_files,
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      strict: Some(StrictMode::Never),
      ..Default::default()
    },
    vec![Plugin::new_shared(RenderChunkTransformPlugin {
      transform: |code| {
        let renamed = code.replace("x_deferred", "u");
        format!("(function () {{\n{renamed}\n}})();")
      },
    })],
  )
  .await
  .err()
  .expect("expected ASSIGN_TO_IMPORT for renamed receiver in sloppy wrapper");
  assert_eq!(mangled_sloppy_err, vec!["ASSIGN_TO_IMPORT"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_namespace_write_non_esm_assign_to_import() {
  // `output.strict: false` reports `ASSIGN_TO_IMPORT` in `cjs`, `iife`, and `umd`.
  let write_cases: &[(&str, &[(&str, &str)])] = &[
    (
      "direct",
      &[
        ("x.js", "export let a = 1;"),
        ("main.js", "import defer * as ns from './x.js'; ns.a = 2;"),
      ],
    ),
    (
      "delete-export",
      &[
        ("x.js", "export let a = 1;"),
        ("main.js", "import defer * as ns from './x.js'; delete ns.a;"),
      ],
    ),
    (
      "surrogate",
      &[
        ("x.js", "export let a = 1;"),
        ("main.js", "import defer * as ns from './x.js'; ns['\\ud800'] = 2;"),
      ],
    ),
    (
      "reexport",
      &[
        ("x.js", "export let a = 1;"),
        ("r.js", "import defer * as ns from './x.js'; export { ns };"),
        ("main.js", "import { ns } from './r.js'; ns.a = 2;"),
      ],
    ),
    (
      "cjs-target",
      &[
        ("t.cjs", "exports.foo = 1;"),
        ("main.js", "import defer * as ns from './t.cjs'; ns.foo = 2;"),
      ],
    ),
  ];
  for format in [OutputFormat::Cjs, OutputFormat::Iife, OutputFormat::Umd] {
    for &(case_name, files) in write_cases {
      let err = TempBundle::try_build(
        &format!("strict-never-{case_name}"),
        files,
        &["main"],
        BundlerOptions {
          format: Some(format),
          strict: Some(StrictMode::Never),
          name: matches!(format, OutputFormat::Iife | OutputFormat::Umd).then(|| "lib".to_string()),
          ..Default::default()
        },
      )
      .await
      .err()
      .unwrap_or_else(|| panic!("expected ASSIGN_TO_IMPORT for {format:?} {case_name}"));
      assert_eq!(err, vec!["ASSIGN_TO_IMPORT"], "{format:?} {case_name}");
    }
  }

  // Mixed chunks with a sloppy CommonJS module cannot add chunk-level `"use strict"`, so they
  // report `ASSIGN_TO_IMPORT` instead of silently ignoring the write or breaking sloppy CJS.
  for &(case_name, files) in &[
    (
      "sloppy-sibling",
      &[
        ("sloppy.cjs", "exports.isSloppy = function() { return this === globalThis; };"),
        ("x.js", "export let a = 1;"),
        (
          "main.js",
          "import s from './sloppy.cjs'; import defer * as ns from './x.js'; ns.a = 2; export const ok = s.isSloppy;",
        ),
      ][..],
    ),
    (
      "sloppy-target",
      &[
        ("t.cjs", "exports.foo = 1;"),
        ("main.js", "import defer * as ns from './t.cjs'; ns.foo = 2;"),
      ][..],
    ),
  ] {
    let err = TempBundle::try_build(
      &format!("mixed-{case_name}"),
      files,
      &["main"],
      BundlerOptions { format: Some(OutputFormat::Cjs), ..Default::default() },
    )
    .await
    .err()
    .unwrap_or_else(|| panic!("expected ASSIGN_TO_IMPORT for {case_name}"));
    assert_eq!(err, vec!["ASSIGN_TO_IMPORT"], "{case_name}");
  }

  // `output.strict: true` and an entry with authored `'use strict'` are already strict, so writes
  // throw `TypeError` even when a sloppy CJS module shares the chunk (with no duplicate directive).
  let strict_override_files = [
    ("sloppy.cjs", "exports.ok = 1;"),
    ("x.js", "export let a = 1;"),
    (
      "main.js",
      "import s from './sloppy.cjs'; import defer * as ns from './x.js'; export const result = [s.ok, (() => { try { ns.a = 2; return 'none'; } catch (e) { return e.constructor.name; } })()];",
    ),
  ];
  let strict_always = TempBundle::build(
    "strict-always",
    &strict_override_files,
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      strict: Some(StrictMode::Always),
      ..Default::default()
    },
  )
  .await;
  assert_eq!(strict_always.assets["main.js"].matches("use strict").count(), 1);
  assert_eq!(
    strict_always.run_node("main.js", "", "console.log(JSON.stringify(mod.result));"),
    json!([1, "TypeError"]),
  );

  let authored_strict_files = [
    ("sloppy.cjs", "exports.ok = 1;"),
    ("x.js", "export let a = 1;"),
    (
      "main.js",
      "'use strict';\nimport s from './sloppy.cjs'; import defer * as ns from './x.js'; export const result = [s.ok, (() => { try { ns.a = 2; return 'none'; } catch (e) { return e.constructor.name; } })()];",
    ),
  ];
  let authored_strict = TempBundle::build(
    "authored-strict",
    &authored_strict_files,
    &["main"],
    BundlerOptions { format: Some(OutputFormat::Cjs), ..Default::default() },
  )
  .await;
  assert_eq!(authored_strict.assets["main.js"].matches("use strict").count(), 1);
  assert_eq!(
    authored_strict.run_node("main.js", "", "console.log(JSON.stringify(mod.result));"),
    json!([1, "TypeError"]),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_namespace_write_non_esm_controls() {
  // Control cases: reads, mutations on exported objects, `delete` of absent/unknown-existence
  // exports (CJS, lone surrogate, `then`), writes inside nested strict scopes (`class`, `"use strict"`
  // functions/arrows), intermediate `ns.then.a` chains, sloppy `intro` with class writes, and
  // tree-shaken writes must neither emit `"use strict"` nor report `ASSIGN_TO_IMPORT`.
  let control_files = [
    (
      "sloppy.cjs",
      "exports.isSloppy = function() { return (function() { return this === globalThis; })(); };",
    ),
    ("leaf.js", "globalThis.__initLog.push('leaf'); export const a = 1;"),
    (
      "then_reexport.js",
      "globalThis.__initLog.push('then_reexport'); export * as then from './leaf.js';",
    ),
    ("x.js", "globalThis.__initLog.push('x'); export const obj = { a: 1 }; export const val = 10;"),
    ("t.cjs", "globalThis.__initLog.push('t'); exports.obj = { a: 1 }; exports.present = 1;"),
    (
      "main.js",
      r"import s from './sloppy.cjs';
import defer * as ns from './x.js';
import defer * as cjsNs from './t.cjs';
import defer * as thenNs from './then_reexport.js';
function dead() { ns.val = 99; }
const err = (fn) => { try { fn(); return 'none'; } catch (e) { return e.constructor.name; } };
class Writer {
  static run() { ns.val = 2; }
  static runSurrogate() { ns['\ud800'] = 2; }
}
function strictFn() { 'use strict'; ns.val = 2; }
const strictArrow = () => { 'use strict'; ns.val = 2; };
const classErr = err(() => Writer.run());
const classSurrogateErr = err(() => Writer.runSurrogate());
const fnErr = err(() => strictFn());
const arrowErr = err(() => strictArrow());
const nestedThenErr = err(() => { thenNs.then.a = 2; });
const nestedThenDel = delete thenNs.then?.a;
const thenAndShort = (ns.then &&= (globalThis.__initLog.push('rhs'), 2));
for (ns.val of []) {}
for ([ns.val] of []) {}
const logBeforeEval = [...globalThis.__initLog];
const orShort = (ns.val ||= (globalThis.__initLog.push('rhs'), 2));
const nullishShort = (ns.val ??= (globalThis.__initLog.push('rhs'), 2));
ns.obj.a = 2;
cjsNs.obj.a = 3;
export const result = {
  classErr,
  classSurrogateErr,
  fnErr,
  arrowErr,
  nestedThenErr,
  nestedThenDel,
  thenAndShort: thenAndShort === undefined,
  logBeforeEval,
  orShort,
  nullishShort,
  val: ns.val,
  objA: ns.obj.a,
  cjsObjA: cjsNs.obj.a,
  delMissingEsm: delete ns.missing,
  delSurrogateEsm: delete ns['\ud800'],
  delMissingCjs: delete cjsNs.missing,
  delThenEsm: delete ns.then,
  delThenCjs: delete cjsNs.then,
  sloppy: s.isSloppy(),
};",
    ),
  ];
  for (strict, minify, intro) in [
    (StrictMode::Auto, None, None),
    (StrictMode::Never, None, None),
    (StrictMode::Never, Some(RawMinifyOptions::Bool(true)), None),
    (
      StrictMode::Auto,
      None,
      Some("with ({ value: 7 }) { globalThis.__initLog.push('intro:' + value); }"),
    ),
  ] {
    let bundle = TempBundle::build(
      &format!("controls-{strict:?}"),
      &control_files,
      &["main"],
      BundlerOptions {
        format: Some(OutputFormat::Cjs),
        strict: Some(strict),
        minify: minify.clone(),
        intro: intro.map(|s| AddonOutputOption::String(Some(s.to_string()))),
        ..Default::default()
      },
    )
    .await;
    assert!(
      !bundle.assets["main.js"].starts_with("\"use strict\";")
        && !bundle.assets["main.js"].starts_with("'use strict';"),
      "unexpected top-level strict directive for {strict:?} minify={minify:?}:\n{}",
      bundle.assets["main.js"],
    );
    let expected_before = if intro.is_some() { json!(["intro:7"]) } else { json!([]) };
    assert_eq!(
      bundle.run_node("main.js", "", "console.log(JSON.stringify(mod.result));"),
      json!({
        "classErr": "TypeError",
        "classSurrogateErr": "TypeError",
        "fnErr": "TypeError",
        "arrowErr": "TypeError",
        "nestedThenErr": "TypeError",
        "nestedThenDel": true,
        "thenAndShort": true,
        "logBeforeEval": expected_before,
        "orShort": 10,
        "nullishShort": 10,
        "val": 10,
        "objA": 2,
        "cjsObjA": 3,
        "delMissingEsm": true,
        "delSurrogateEsm": true,
        "delMissingCjs": true,
        "delThenEsm": true,
        "delThenCjs": true,
        "sloppy": true,
      }),
      "strict={strict:?} minify={minify:?} intro={intro:?}",
    );
  }
}
