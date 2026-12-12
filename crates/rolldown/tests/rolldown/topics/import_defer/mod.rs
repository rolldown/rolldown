use std::{
  collections::BTreeMap,
  path::PathBuf,
  process::Command,
  sync::atomic::{AtomicUsize, Ordering},
};

use rolldown::{
  Bundler, BundlerOptions, InputItem, IsExternal, OutputFormat, RawMinifyOptions, TreeshakeOptions,
};
use rolldown_common::{ModuleSideEffects, Output};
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
  async fn build(
    name: &str,
    files: &[(&str, &str)],
    entries: &[&str],
    mut options: BundlerOptions,
  ) -> Self {
    let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let root_dir = std::env::temp_dir()
      .join(format!("rolldown-import-defer-lazy-host-{}-{name}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root_dir);
    std::fs::create_dir_all(&root_dir).expect("temp fixture dir should be created");
    std::fs::write(root_dir.join("package.json"), "{\"type\":\"module\"}\n")
      .expect("package.json should be written");
    for &(rel_path, content) in files {
      let full_path = root_dir.join(rel_path);
      if let Some(parent) = full_path.parent() {
        std::fs::create_dir_all(parent).expect("parent dir should be created");
      }
      std::fs::write(&full_path, content).expect("source file should be written");
    }

    let dist_dir = root_dir.join("dist");
    let format = options.format.unwrap_or(OutputFormat::Esm);
    let mut experimental = options.experimental.take().unwrap_or_default();
    experimental.import_defer = Some(true);
    options.cwd = Some(root_dir.clone());
    options.dir = Some(dist_dir.to_string_lossy().into_owned());
    options.format = Some(format);
    options.entry_filenames.get_or_insert_with(|| "[name].js".to_string().into());
    options.chunk_filenames.get_or_insert_with(|| "[name].js".to_string().into());
    options.input = Some(
      entries
        .iter()
        .map(|entry| InputItem {
          name: Some((*entry).to_string()),
          import: format!("./{entry}.js"),
        })
        .collect(),
    );
    options.experimental = Some(experimental);

    let mut bundler = Bundler::new(options).expect("bundler should initialize");
    let assets = Box::pin(bundler.write())
      .await
      .expect("bundle should succeed")
      .assets
      .into_iter()
      .filter_map(|output| match output {
        Output::Chunk(chunk) => Some((chunk.filename.to_string(), chunk.code.clone())),
        Output::Asset(_) => None,
      })
      .collect();
    if matches!(format, OutputFormat::Cjs) {
      std::fs::write(dist_dir.join("package.json"), "{\"type\":\"commonjs\"}\n")
        .expect("cjs package marker should be written");
    }

    Self { root_dir, dist_dir, assets }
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
async fn lazy_host_init_declined_many_candidates() {
  // Issue #12230 shape: one shared non-leaf root (`shared.js`) fans out to many candidate
  // importers (`use*`) around a stayed import (`before.js`). `use1` (before `before.js`) still
  // hoists ahead of `setup.js`, while `use2..use{K-1}` (after `before.js`) are blocked.
  const K: usize = 32;
  let mut owned_files: Vec<(String, String)> = Vec::new();
  for i in 0..K {
    owned_files.push((
      format!("feature{i}.js"),
      format!("globalThis.__initLog.push('f{i}'); export const value = {i};"),
    ));
    owned_files.push((
      format!("use{i}.js"),
      format!("import {{ value }} from './feature{i}.js'; globalThis.__initLog.push('u{i}'); export const v = value;"),
    ));
  }
  owned_files.push((
    "setup.js".to_string(),
    "globalThis.__initLog.push('setup'); export const ready = true;".to_string(),
  ));
  owned_files
    .push(("setup_entry.js".to_string(), "export { ready } from './setup.js';".to_string()));
  owned_files.push((
    "before.js".to_string(),
    format!(
      "import {{ ready }} from './setup.js'; import {{ value }} from './feature{last}.js'; globalThis.__initLog.push('before'); export const b = [ready, value];",
      last = K - 1,
    ),
  ));
  let mut shared_lines = vec![
    "import './use0.js';".to_string(),
    "import './use1.js';".to_string(),
    "import './before.js';".to_string(),
  ];
  for i in 2..K {
    shared_lines.push(format!("import './use{i}.js';"));
  }
  shared_lines.push("globalThis.__initLog.push('shared');".to_string());
  owned_files.push(("shared.js".to_string(), shared_lines.join("\n")));
  owned_files
    .push(("a.js".to_string(), "import './shared.js'; export const result = 'a';".to_string()));
  owned_files
    .push(("b.js".to_string(), "import './shared.js'; export const result = 'b';".to_string()));
  let defer_imports: Vec<String> =
    (0..K).map(|i| format!("import defer * as f{i} from './feature{i}.js';")).collect();
  let defer_reads: Vec<String> = (0..K).map(|i| format!("f{i}.value")).collect();
  owned_files.push((
    "defer.js".to_string(),
    format!(
      "{}\nexport const read = () => [{}];",
      defer_imports.join("\n"),
      defer_reads.join(", ")
    ),
  ));
  let file_refs: Vec<(&str, &str)> =
    owned_files.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

  let bundle = TempBundle::build(
    "declined-many-candidates",
    &file_refs,
    &["defer", "setup_entry", "a", "b"],
    BundlerOptions { format: Some(OutputFormat::Esm), ..Default::default() },
  )
  .await;
  assert_eq!(bundle.init_files(), vec!["feature1.init.js"]);
  let mut expected_log = vec![
    "f0".to_string(),
    "f1".to_string(),
    "setup".to_string(),
    "u0".to_string(),
    "u1".to_string(),
    format!("f{}", K - 1),
    "before".to_string(),
  ];
  for i in 2..(K - 1) {
    expected_log.push(format!("f{i}"));
    expected_log.push(format!("u{i}"));
  }
  expected_log.push(format!("u{}", K - 1));
  expected_log.push("shared".to_string());
  assert_eq!(bundle.run_eager("a.js"), json!({ "result": "a", "log": expected_log }));
  assert_eq!(
    bundle.run_defer("defer.js"),
    json!({
      "atLoad": [],
      "value": (0..K).collect::<Vec<_>>(),
      "log": (0..K).map(|i| format!("f{i}")).collect::<Vec<_>>(),
    }),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_host_init_declined_multi_root_and_cascade() {
  // Two disjoint non-leaf roots (`r1 -> m1`, `r2 -> m2`) in one common chunk: `r1` does not visit
  // `m2`, so `m1`'s stayed import of `f1` (after `setup`) must block `m2`'s declined init of `f2`.
  let disjoint_roots_files = [
    ("f0.js", "globalThis.__initLog.push('f0'); export const f0 = 'f0';"),
    ("f1.js", "globalThis.__initLog.push('f1'); export const f1 = 'f1';"),
    ("f2.js", "globalThis.__initLog.push('f2'); export const f2 = 'f2';"),
    ("setup.js", "globalThis.__initLog.push('setup'); export const setup = 'setup';"),
    (
      "r0.js",
      "import { f0 } from './f0.js'; globalThis.__initLog.push('r0'); export const r0 = f0;",
    ),
    (
      "m1.js",
      "import { setup } from './setup.js'; import { f1 } from './f1.js'; globalThis.__initLog.push('m1'); export const m1 = [setup, f1];",
    ),
    (
      "r1.js",
      "import { m1 } from './m1.js'; globalThis.__initLog.push('r1'); export const r1 = m1;",
    ),
    (
      "m2.js",
      "import { f2 } from './f2.js'; globalThis.__initLog.push('m2'); export const m2 = f2;",
    ),
    (
      "r2.js",
      "import { m2 } from './m2.js'; globalThis.__initLog.push('r2'); export const r2 = m2;",
    ),
    (
      "entry_a.js",
      "import { r0 } from './r0.js'; import { r1 } from './r1.js'; import { r2 } from './r2.js'; globalThis.__initLog.push('entry_a'); export const result = [r0, r1, r2];",
    ),
    (
      "entry_b.js",
      "import { r0 } from './r0.js'; import { r1 } from './r1.js'; import { r2 } from './r2.js'; export const result = [r0, r1, r2];",
    ),
    ("entry_setup.js", "export { setup } from './setup.js';"),
    (
      "entry_defer.js",
      "import defer * as f0 from './f0.js'; import defer * as f1 from './f1.js'; import defer * as f2 from './f2.js'; export const read = () => [f0.f0, f1.f1, f2.f2];",
    ),
  ];
  let disjoint_bundle = TempBundle::build(
    "declined-disjoint-non-leaf-roots",
    &disjoint_roots_files,
    &["entry_defer", "entry_setup", "entry_a", "entry_b"],
    BundlerOptions { format: Some(OutputFormat::Esm), ..Default::default() },
  )
  .await;
  assert!(
    disjoint_bundle.assets.values().any(|code| {
      code.contains(r#"globalThis.__initLog.push("r1")"#)
        && code.contains(r#"globalThis.__initLog.push("m1")"#)
        && code.contains(r#"globalThis.__initLog.push("r2")"#)
        && code.contains(r#"globalThis.__initLog.push("m2")"#)
    }),
    "expected `r1`, `m1`, `r2`, and `m2` in one shared chunk"
  );
  assert_eq!(disjoint_bundle.init_files(), vec!["f0.init.js"]);
  assert_eq!(
    disjoint_bundle.run_eager("entry_a.js"),
    json!({
      "result": ["f0", ["setup", "f1"], "f2"],
      "log": ["f0", "setup", "r0", "f1", "m1", "r1", "f2", "m2", "r2", "entry_a"],
    }),
  );

  // Two non-leaf roots in one common chunk where `r1` visits candidate `m2` BEFORE stayed `m1`,
  // while `r2` visits only `{r2, extra}` (no stayed imports): `m2`'s declined init of `f2` must
  // still hoist alongside `f0` ahead of `setup`.
  let ordered_roots_files = [
    ("f0.js", "globalThis.__initLog.push('f0'); export const f0 = 'f0';"),
    ("f1.js", "globalThis.__initLog.push('f1'); export const f1 = 'f1';"),
    ("f2.js", "globalThis.__initLog.push('f2'); export const f2 = 'f2';"),
    ("setup.js", "globalThis.__initLog.push('setup'); export const setup = 'setup';"),
    ("extra.js", "globalThis.__initLog.push('extra'); export const extra = 'extra';"),
    (
      "r0.js",
      "import { f0 } from './f0.js'; globalThis.__initLog.push('r0'); export const r0 = f0;",
    ),
    (
      "m2.js",
      "import { f2 } from './f2.js'; globalThis.__initLog.push('m2'); export const m2 = f2;",
    ),
    (
      "m1.js",
      "import { setup } from './setup.js'; import { f1 } from './f1.js'; globalThis.__initLog.push('m1'); export const m1 = [setup, f1];",
    ),
    (
      "r1.js",
      "import { m2 } from './m2.js'; import { m1 } from './m1.js'; globalThis.__initLog.push('r1'); export const r1 = [m2, m1];",
    ),
    (
      "r2.js",
      "import { extra } from './extra.js'; globalThis.__initLog.push('r2'); export const r2 = extra;",
    ),
    (
      "entry_a.js",
      "import { r0 } from './r0.js'; import { r1 } from './r1.js'; import { r2 } from './r2.js'; globalThis.__initLog.push('entry_a'); export const result = [r0, r1, r2];",
    ),
    (
      "entry_b.js",
      "import { r0 } from './r0.js'; import { r1 } from './r1.js'; import { r2 } from './r2.js'; export const result = [r0, r1, r2];",
    ),
    ("entry_setup.js", "export { setup } from './setup.js';"),
    (
      "entry_defer.js",
      "import defer * as f0 from './f0.js'; import defer * as f1 from './f1.js'; import defer * as f2 from './f2.js'; export const read = () => [f0.f0, f1.f1, f2.f2];",
    ),
  ];
  let ordered_bundle = TempBundle::build(
    "declined-ordered-non-leaf-roots",
    &ordered_roots_files,
    &["entry_defer", "entry_setup", "entry_a", "entry_b"],
    BundlerOptions { format: Some(OutputFormat::Esm), ..Default::default() },
  )
  .await;
  assert!(
    ordered_bundle.assets.values().any(|code| {
      code.contains(r#"globalThis.__initLog.push("r1")"#)
        && code.contains(r#"globalThis.__initLog.push("r2")"#)
        && code.contains(r#"globalThis.__initLog.push("m1")"#)
        && code.contains(r#"globalThis.__initLog.push("m2")"#)
    }),
    "expected `r1`, `r2`, `m1`, and `m2` in one shared chunk"
  );
  assert_eq!(ordered_bundle.init_files(), vec!["f2.init.js"]);
  assert_eq!(
    ordered_bundle.run_eager("entry_a.js"),
    json!({
      "result": ["f0", ["f2", ["setup", "f1"]], "extra"],
      "log": ["f0", "f2", "setup", "r0", "m2", "f1", "m1", "r1", "extra", "r2", "entry_a"],
    }),
  );

  // Two-pass fixed-point propagation across one non-leaf root: `m0` establishes `static_imports`
  // order `[host_a (0), host_b (1), mid (2), setup (3)]`. `before.js` stays on `b1` (chunk pos 1
  // after `setup` at the last pos 3), blocking `m1.js`'s declined `a1` (effective pos 2 after
  // `mid`, raw chunk pos 0) on pass 1; `m1.js` then joins `stayed` with chunk pos 0 and blocks
  // `m2.js`'s declined `a2` (pos 0) on pass 2.
  let cascade_files = [
    ("a0.js", "globalThis.__initLog.push('a0'); export const a0 = 'a0';"),
    ("a1.js", "globalThis.__initLog.push('a1'); export const a1 = 'a1';"),
    ("a2.js", "globalThis.__initLog.push('a2'); export const a2 = 'a2';"),
    ("b0.js", "globalThis.__initLog.push('b0'); export const b0 = 'b0';"),
    ("b1.js", "globalThis.__initLog.push('b1'); export const b1 = 'b1';"),
    ("mid.js", "globalThis.__initLog.push('mid'); export const mid = 'mid';"),
    ("setup.js", "globalThis.__initLog.push('setup'); export const setup = 'setup';"),
    (
      "m0.js",
      "import { a0 } from './a0.js'; import { b0 } from './b0.js'; import { mid } from './mid.js'; globalThis.__initLog.push('m0'); export const m0 = [a0, b0, mid];",
    ),
    (
      "before.js",
      "import { setup } from './setup.js'; import { b1 } from './b1.js'; globalThis.__initLog.push('before'); export const before = [setup, b1];",
    ),
    (
      "m1.js",
      "import { mid } from './mid.js'; import { a1 } from './a1.js'; globalThis.__initLog.push('m1'); export const m1 = [mid, a1];",
    ),
    (
      "m2.js",
      "import { a2 } from './a2.js'; globalThis.__initLog.push('m2'); export const m2 = a2;",
    ),
    (
      "shared.js",
      "import { m0 } from './m0.js'; import { before } from './before.js'; import { m1 } from './m1.js'; import { m2 } from './m2.js'; globalThis.__initLog.push('shared'); export const shared = [m0, before, m1, m2];",
    ),
    (
      "entry_a.js",
      "import { shared } from './shared.js'; globalThis.__initLog.push('entry_a'); export const result = shared;",
    ),
    (
      "entry_b.js",
      "import { shared } from './shared.js'; globalThis.__initLog.push('entry_b'); export const result = shared;",
    ),
    ("entry_mid.js", "export { mid } from './mid.js';"),
    ("entry_setup.js", "export { setup } from './setup.js';"),
    (
      "entry_b_group.js",
      "import { b0 } from './b0.js'; import { b1 } from './b1.js'; export const bg = [b0, b1];",
    ),
    (
      "entry_defer.js",
      "import defer * as a0 from './a0.js'; import defer * as a1 from './a1.js'; import defer * as a2 from './a2.js'; import defer * as b0 from './b0.js'; import defer * as b1 from './b1.js'; export const read = () => [a0.a0, a1.a1, a2.a2, b0.b0, b1.b1];",
    ),
  ];
  let cascade_bundle = TempBundle::build(
    "declined-fixed-point-cascade",
    &cascade_files,
    &["entry_defer", "entry_mid", "entry_setup", "entry_b_group", "entry_a", "entry_b"],
    BundlerOptions { format: Some(OutputFormat::Esm), ..Default::default() },
  )
  .await;
  assert!(
    cascade_bundle.assets.values().any(|code| {
      code.contains(r#"globalThis.__initLog.push("before")"#)
        && code.contains(r#"globalThis.__initLog.push("m1")"#)
        && code.contains(r#"globalThis.__initLog.push("m2")"#)
    }),
    "expected `before`, `m1`, and `m2` in one shared chunk"
  );
  // Only `a0` and `b0` (from `m0`) hoist; `a1` (pass 1) and `a2` (pass 2) stay in body order.
  assert_eq!(cascade_bundle.init_files(), vec!["a0.init.js", "b0.init.js"]);
  assert_eq!(
    cascade_bundle.run_eager("entry_a.js"),
    json!({
      "result": [["a0", "b0", "mid"], ["setup", "b1"], ["mid", "a1"], "a2"],
      "log": ["a0", "b0", "mid", "setup", "m0", "b1", "before", "a1", "m1", "a2", "m2", "shared", "entry_a"],
    }),
  );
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
