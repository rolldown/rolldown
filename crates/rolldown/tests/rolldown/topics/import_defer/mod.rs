use std::{
  collections::BTreeMap,
  path::PathBuf,
  process::Command,
  sync::atomic::{AtomicUsize, Ordering},
};

use rolldown::{
  Bundler, BundlerOptions, InputItem, IsExternal, OutputFormat, RawMinifyOptions, TreeshakeOptions,
};
use rolldown_common::{
  CodeSplittingMode, ExperimentalOptions, InlineCommonChunksOptions, ManualCodeSplittingOptions,
  ModuleSideEffects, ModuleSideEffectsRule, Output, PreserveEntrySignatures,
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
        .map(|entry| {
          let (name, import) = match entry.rsplit_once('.') {
            Some((stem, _)) => (stem.to_string(), format!("./{entry}")),
            None => ((*entry).to_string(), format!("./{entry}.js")),
          };
          InputItem { name: Some(name), import }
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
async fn preserved_entry_eager_import_order() {
  for strict in [false, true] {
    let bundle = TempBundle::build(
      "preserved-entry",
      &[
        ("a.js", "globalThis.__initLog.push('a'); export const a = 1;"),
        ("b.js", "globalThis.__initLog.push('b');"),
        ("eager.js", "import { a } from './a.js'; import './b.js'; export const result = a;"),
        ("defer.js", "import defer * as ns from './a.js'; export const read = () => ns.a;"),
      ],
      &["a", "defer", "eager"],
      BundlerOptions {
        preserve_modules: Some(true),
        strict_execution_order: Some(strict),
        ..Default::default()
      },
    )
    .await;
    assert_eq!(bundle.run_eager("eager.js"), json!({ "result": 1, "log": ["a", "b"] }));
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn preserved_entry_tla_sibling_starts_concurrently() {
  for depends_on_rel in [true, false] {
    let wait_src = if depends_on_rel {
      "globalThis.__initLog.push('wait-start'); await new Promise((r) => { globalThis.__releaseWait = r; }); globalThis.__initLog.push('wait-end'); export const v = 1;"
    } else {
      "globalThis.__initLog.push('wait-start'); await Promise.resolve(); globalThis.__initLog.push('wait-end'); export const v = 1;"
    };
    let bundle = TempBundle::build(
      "preserved-entry-tla",
      &[
        ("wait.js", wait_src),
        (
          "rel.js",
          "globalThis.__initLog.push('rel'); globalThis.__releaseWait?.(); export const v = 1;",
        ),
        (
          "main.js",
          "import './wait.js'; import './rel.js'; import defer * as ns from './rel.js'; globalThis.__initLog.push('main'); export const result = ns.v;",
        ),
      ],
      &["main", "rel"],
      BundlerOptions { preserve_modules: Some(true), ..Default::default() },
    )
    .await;
    assert_eq!(
      bundle.run_eager("main.js"),
      json!({ "result": 1, "log": ["wait-start", "rel", "wait-end", "main"] }),
      "depends_on_rel={depends_on_rel}",
    );

    let with_leading_sync = TempBundle::build(
      "preserved-entry-tla-leading-sync",
      &[
        ("a.js", "globalThis.__initLog.push('a'); export const v = 1;"),
        ("wait.js", wait_src),
        (
          "rel.js",
          "globalThis.__initLog.push('rel'); globalThis.__releaseWait?.(); export const v = 1;",
        ),
        (
          "main.js",
          "import './a.js'; import './wait.js'; import './rel.js'; import defer * as a from './a.js'; import defer * as w from './wait.js'; import defer * as r from './rel.js'; globalThis.__initLog.push('main'); export const result = [a.v, w.v, r.v];",
        ),
      ],
      &["main"],
      BundlerOptions { preserve_modules: Some(true), ..Default::default() },
    )
    .await;
    assert_eq!(
      with_leading_sync.run_eager("main.js"),
      json!({ "result": [1, 1, 1], "log": ["a", "wait-start", "rel", "wait-end", "main"] }),
      "leading_sync depends_on_rel={depends_on_rel}",
    );
  }

  // Independent earlier async sibling (`a`) must remain tracked after `b` is added so `rel`
  // (which depends only on `b`, not `a`) still starts concurrently with `a`.
  let independent_siblings = TempBundle::build(
    "preserved-entry-tla-independent-siblings",
    &[
      (
        "a.js",
        "globalThis.__initLog.push('a'); await new Promise((r) => { globalThis.__release = r; }); globalThis.__initLog.push('end'); export const a = 1;",
      ),
      ("b.js", "globalThis.__initLog.push('b'); await 0; globalThis.__initLog.push('ready'); export const b = 1;"),
      (
        "rel.js",
        "import './b.js'; globalThis.__initLog.push('rel'); globalThis.__release?.(); export const r = 1;",
      ),
      (
        "main.js",
        "import './a.js'; import './b.js'; import './rel.js'; globalThis.__initLog.push('main'); export const result = true;",
      ),
      ("other.js", "import defer * as a from './a.js'; export const getA = () => a.a;"),
      ("other-r.js", "import defer * as r from './rel.js'; export const getR = () => r.r;"),
    ],
    &["main", "other", "other-r"],
    BundlerOptions { preserve_modules: Some(true), ..Default::default() },
  )
  .await;
  assert_eq!(
    independent_siblings.run_eager("main.js"),
    json!({ "result": true, "log": ["a", "b", "ready", "rel", "end", "main"] }),
  );

  // A dependent TLA chain where every later module statically reaches its predecessor needs no
  // init chunks and prunes covered earlier async inits instead of rewalking the entire chain.
  let chain_len = 64usize;
  let mut owned_files: Vec<(String, String)> = Vec::with_capacity(chain_len + 2);
  let mut main_imports = String::new();
  let mut expected_log: Vec<serde_json::Value> = Vec::with_capacity(chain_len + 1);
  for i in 0..chain_len {
    let dep = if i == 0 { "await 0;".to_string() } else { format!("import './m{}.js';", i - 1) };
    owned_files.push((
      format!("m{i}.js"),
      format!("{dep} globalThis.__initLog.push({i}); export const v = {i};"),
    ));
    let _ = std::fmt::Write::write_fmt(&mut main_imports, format_args!("import './m{i}.js';\n"));
    expected_log.push(json!(i));
  }
  main_imports.push_str("globalThis.__initLog.push('done'); export const result = true;");
  expected_log.push(json!("done"));
  owned_files.push(("main.js".to_string(), main_imports));
  owned_files.push((
    "other.js".to_string(),
    format!("import defer * as x from './m{}.js'; export const read = () => x.v;", chain_len - 1),
  ));
  let file_refs: Vec<(&str, &str)> =
    owned_files.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
  let chain_bundle = TempBundle::build(
    "preserved-entry-tla-chain",
    &file_refs,
    &["main", "other"],
    BundlerOptions { preserve_modules: Some(true), ..Default::default() },
  )
  .await;
  assert_eq!(chain_bundle.init_files(), Vec::<&str>::new());
  assert_eq!(chain_bundle.run_eager("main.js"), json!({ "result": true, "log": expected_log }),);
}

#[tokio::test(flavor = "multi_thread")]
async fn preserved_entry_strict_order_after_entry_import() {
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let bundle = TempBundle::build(
      "preserved-entry-strict",
      &[
        ("a.js", "globalThis.__initLog.push('a');"),
        ("b.js", "globalThis.__initLog.push('b');"),
        (
          "main.js",
          "import './a.js'; import './b.js'; globalThis.__initLog.push('main'); export const result = true;",
        ),
        ("other.js", "import defer * as ns from './b.js'; export const read = () => typeof ns;"),
      ],
      &["other", "main", "a", "b"],
      BundlerOptions {
        format: Some(format),
        preserve_modules: Some(true),
        strict_execution_order: Some(true),
        ..Default::default()
      },
    )
    .await;
    assert_eq!(
      bundle.run_eager("main.js"),
      json!({ "result": true, "log": ["a", "b", "main"] }),
      "format={format:?}",
    );
  }

  let with_trailing_non_entry = TempBundle::build(
    "preserved-entry-strict-tail",
    &[
      ("a.js", "globalThis.__initLog.push('a');"),
      ("b.js", "globalThis.__initLog.push('b');"),
      ("c.js", "globalThis.__initLog.push('c');"),
      (
        "main.js",
        "import './a.js'; import './b.js'; import './c.js'; globalThis.__initLog.push('main'); export const result = true;",
      ),
      ("other.js", "import defer * as ns from './b.js'; export const read = () => typeof ns;"),
    ],
    &["main", "a", "b", "other"],
    BundlerOptions {
      preserve_modules: Some(true),
      strict_execution_order: Some(true),
      ..Default::default()
    },
  )
  .await;
  assert_eq!(
    with_trailing_non_entry.run_eager("main.js"),
    json!({ "result": true, "log": ["c", "a", "b", "main"] }),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn preserved_lazy_esm_reexport_cjs_no_load_crash() {
  for dynamic in [false, true] {
    for preserve_modules in [true, false] {
      if !dynamic && !preserve_modules {
        continue;
      }
      let main_src = if dynamic {
        "export const read = async () => { const ns = await import.defer('./x.js'); globalThis.__initLog.push('loaded'); return ns.v; };"
      } else {
        "import defer * as ns from './x.js'; globalThis.__initLog.push('loaded'); export const read = () => ns.v;"
      };
      let bundle = TempBundle::build(
        "lazy-esm-reexport-cjs",
        &[
          ("y.cjs", "globalThis.__initLog.push('y'); exports.v = 42;"),
          ("m.js", "export { v } from './y.cjs';"),
          ("x.js", "export { v } from './m.js'; export { default as y } from './y.cjs';"),
          ("main.js", main_src),
        ],
        &["main"],
        BundlerOptions { preserve_modules: Some(preserve_modules), ..Default::default() },
      )
      .await;
      let run_script = if dynamic {
        "const value = await mod.read(); console.log(JSON.stringify({ value, log: globalThis.__initLog }));"
      } else {
        "const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));"
      };
      let expected = if dynamic {
        json!({ "value": 42, "log": ["loaded", "y"] })
      } else {
        json!({ "atLoad": ["loaded"], "value": 42, "log": ["loaded", "y"] })
      };
      assert_eq!(
        bundle.run_node("main.js", "", run_script),
        expected,
        "dynamic={dynamic} preserve_modules={preserve_modules}",
      );
    }
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn preserved_cjs_tla_deferred_wait_starts_concurrently() {
  for depends_on_rel in [true, false] {
    let wait_src = if depends_on_rel {
      "globalThis.__initLog.push('wait-start'); await new Promise((r) => { globalThis.__releaseWait = r; }); globalThis.__initLog.push('wait-end'); export const v = 1;"
    } else {
      "globalThis.__initLog.push('wait-start'); await 0; globalThis.__initLog.push('wait-end'); export const v = 1;"
    };
    let bundle = TempBundle::build(
      "preserved-cjs-tla",
      &[
        ("wait.js", wait_src),
        (
          "rel.cjs",
          "globalThis.__initLog.push('rel'); globalThis.__releaseWait?.(); exports.v = 1;",
        ),
        (
          "main.js",
          "import './wait.js'; import './rel.cjs'; import defer * as ns from './rel.cjs'; globalThis.__initLog.push('main'); export const result = ns.v;",
        ),
        ("other.js", "import defer * as w from './wait.js'; export const read = () => typeof w;"),
      ],
      &["main", "other"],
      BundlerOptions { preserve_modules: Some(true), ..Default::default() },
    )
    .await;
    assert_eq!(
      bundle.run_eager("main.js"),
      json!({ "result": 1, "log": ["wait-start", "rel", "wait-end", "main"] }),
      "depends_on_rel={depends_on_rel}",
    );

    let with_leading_cjs = TempBundle::build(
      "preserved-cjs-tla-leading-cjs",
      &[
        ("a.cjs", "globalThis.__initLog.push('a'); exports.v = 1;"),
        ("wait.js", wait_src),
        (
          "rel.cjs",
          "globalThis.__initLog.push('rel'); globalThis.__releaseWait?.(); exports.v = 1;",
        ),
        (
          "main.js",
          "import './a.cjs'; import './wait.js'; import './rel.cjs'; import defer * as a from './a.cjs'; import defer * as w from './wait.js'; import defer * as r from './rel.cjs'; globalThis.__initLog.push('main'); export const result = [a.v, w.v, r.v];",
        ),
      ],
      &["main"],
      BundlerOptions { preserve_modules: Some(true), ..Default::default() },
    )
    .await;
    assert_eq!(
      with_leading_cjs.run_eager("main.js"),
      json!({ "result": [1, 1, 1], "log": ["a", "wait-start", "rel", "wait-end", "main"] }),
      "leading_cjs depends_on_rel={depends_on_rel}",
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn cjs_entry_lazy_host_preserves_eager_order() {
  for format in [OutputFormat::Cjs, OutputFormat::Esm] {
    for preserve_modules in [false, true] {
      let bundle = TempBundle::build(
        "cjs-entry-eager-order",
        &[
          ("b.cjs", "globalThis.__initLog.push('b'); exports.b = 1;"),
          ("c.js", "globalThis.__initLog.push('c'); export const c = 2;"),
          (
            "main.js",
            "import './b.cjs'; import './c.js'; globalThis.__initLog.push('main'); export const result = true;",
          ),
          (
            "other.js",
            "import defer * as ns from './b.cjs'; export const read = () => ns.default.b;",
          ),
        ],
        &["main", "b.cjs", "c", "other"],
        BundlerOptions {
          format: Some(format),
          preserve_modules: Some(preserve_modules),
          ..Default::default()
        },
      )
      .await;
      assert_eq!(
        bundle.run_eager("main.js"),
        json!({ "result": true, "log": ["b", "c", "main"] }),
        "format={format:?} preserve_modules={preserve_modules}",
      );
      assert_eq!(
        bundle.run_defer("other.js"),
        json!({ "atLoad": [], "value": 1, "log": ["b"] }),
        "format={format:?} preserve_modules={preserve_modules}",
      );
    }
  }

  let strict_cjs = TempBundle::build(
    "preserved-cjs-strict-after-entry",
    &[
      ("a.js", "globalThis.__initLog.push('a');"),
      ("b.cjs", "globalThis.__initLog.push('b'); exports.x = 1;"),
      (
        "main.js",
        "import './a.js'; import './b.cjs'; globalThis.__initLog.push('main'); export const result = true;",
      ),
      ("other.js", "import defer * as ns from './b.cjs'; export const read = () => ns.default.x;"),
    ],
    &["main", "a", "b.cjs", "other"],
    BundlerOptions {
      preserve_modules: Some(true),
      strict_execution_order: Some(true),
      ..Default::default()
    },
  )
  .await;
  assert_eq!(strict_cjs.run_eager("main.js"), json!({ "result": true, "log": ["a", "b", "main"] }),);
}

#[tokio::test(flavor = "multi_thread")]
async fn dynamic_defer_same_chunk_cjs_keeps_require_order() {
  for format in [OutputFormat::Esm, OutputFormat::Cjs] {
    let with_cjs_m2 = TempBundle::build(
      "dynamic-defer-same-chunk-cjs",
      &[
        ("m3.js", "globalThis.__initLog.push('m3'); export const v = 3;"),
        (
          "m1.cjs",
          "globalThis.__initLog.push('m1-start'); require('./m3.js'); globalThis.__initLog.push('m1-end'); exports.v = 1;",
        ),
        ("m2.cjs", "globalThis.__initLog.push('m2'); exports.v = 2;"),
        (
          "main.js",
          "import './m1.cjs'; import './m3.js'; import './m2.cjs'; globalThis.__initLog.push('main'); export const get = () => import.defer('./m1.cjs'); export const result = true;",
        ),
      ],
      &["main", "m2.cjs", "m3"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    let expected_cjs_m2 = if matches!(format, OutputFormat::Esm) {
      json!(["m1-start", "m3", "m1-end", "m2", "main"])
    } else {
      json!(["m2", "m1-start", "m3", "m1-end", "main"])
    };
    assert_eq!(
      with_cjs_m2.run_eager("main.js"),
      json!({ "result": true, "log": expected_cjs_m2 }),
      "m2.cjs format={format:?}",
    );

    let with_esm_m2 = TempBundle::build(
      "dynamic-defer-same-chunk-cjs-esm-m2",
      &[
        ("m3.js", "globalThis.__initLog.push('m3'); export const v = 3;"),
        (
          "m1.cjs",
          "globalThis.__initLog.push('m1-start'); require('./m3.js'); globalThis.__initLog.push('m1-end'); exports.v = 1;",
        ),
        ("m2.js", "globalThis.__initLog.push('m2'); export const v = 2;"),
        (
          "main.js",
          "import './m1.cjs'; import './m3.js'; import './m2.js'; globalThis.__initLog.push('main'); export const get = () => import.defer('./m1.cjs'); export const result = true;",
        ),
      ],
      &["main", "m2", "m3"],
      BundlerOptions { format: Some(format), ..Default::default() },
    )
    .await;
    assert_eq!(
      with_esm_m2.run_eager("main.js"),
      json!({ "result": true, "log": ["m2", "m1-start", "m3", "m1-end", "main"] }),
      "m2.js format={format:?}",
    );
  }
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
async fn lazy_host_init_declined_many_candidates_and_disjoint_roots() {
  // Issue #12230 shape: one non-leaf root (`shared.js`) fans out to candidate importers around a
  // stayed import (`before.js`). `use1` hoists ahead of `setup`, while `use2..` stay blocked.
  const K: usize = 16;
  let mut files: Vec<(String, String)> = (0..K)
    .flat_map(|i| {
      [
        (
          format!("feature{i}.js"),
          format!("globalThis.__initLog.push('f{i}'); export const value = {i};"),
        ),
        (
          format!("use{i}.js"),
          format!(
            "import {{ value }} from './feature{i}.js'; globalThis.__initLog.push('u{i}'); export const v = value;"
          ),
        ),
      ]
    })
    .collect();
  let mut shared = vec![
    "import './use0.js';".to_string(),
    "import './use1.js';".to_string(),
    "import './before.js';".to_string(),
  ];
  shared.extend((2..K).map(|i| format!("import './use{i}.js';")));
  shared.push("globalThis.__initLog.push('shared');".to_string());
  files.extend([
    ("setup.js".into(), "globalThis.__initLog.push('setup'); export const ready = true;".into()),
    ("setup_entry.js".into(), "export { ready } from './setup.js';".into()),
    (
      "before.js".into(),
      format!(
        "import {{ ready }} from './setup.js'; import {{ value }} from './feature{}.js'; globalThis.__initLog.push('before'); export const b = [ready, value];",
        K - 1,
      ),
    ),
    ("shared.js".into(), shared.join("\n")),
    ("a.js".into(), "import './shared.js'; export const result = 'a';".into()),
    ("b.js".into(), "import './shared.js'; export const result = 'b';".into()),
    (
      "defer.js".into(),
      format!(
        "{}\nexport const read = () => [{}];",
        (0..K)
          .map(|i| format!("import defer * as f{i} from './feature{i}.js';"))
          .collect::<Vec<_>>()
          .join("\n"),
        (0..K).map(|i| format!("f{i}.value")).collect::<Vec<_>>().join(", "),
      ),
    ),
  ]);
  let file_refs: Vec<(&str, &str)> = files.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

  let bundle = TempBundle::build(
    "declined-many-candidates",
    &file_refs,
    &["defer", "setup_entry", "a", "b"],
    BundlerOptions { format: Some(OutputFormat::Esm), ..Default::default() },
  )
  .await;
  assert_eq!(bundle.init_files(), vec!["feature1.init.js"]);
  let expected_log: Vec<String> = ["f0", "f1", "setup", "u0", "u1"]
    .into_iter()
    .map(str::to_string)
    .chain([format!("f{}", K - 1), "before".into()])
    .chain((2..(K - 1)).flat_map(|i| [format!("f{i}"), format!("u{i}")]))
    .chain([format!("u{}", K - 1), "shared".into()])
    .collect();
  assert_eq!(bundle.run_eager("a.js"), json!({ "result": "a", "log": expected_log }));
  assert_eq!(
    bundle.run_defer("defer.js"),
    json!({
      "atLoad": [],
      "value": (0..K).collect::<Vec<_>>(),
      "log": (0..K).map(|i| format!("f{i}")).collect::<Vec<_>>(),
    }),
  );

  // Two disjoint non-leaf roots (`r1 -> m1`, `r2 -> m2`) in one common chunk: `r1` misses `m2`
  // and walks to completion, so `m1`'s stayed `f1` must still block `m2`'s declined init of `f2`.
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
  assert_eq!(disjoint_bundle.init_files(), vec!["f0.init.js"]);
  assert_eq!(
    disjoint_bundle.run_eager("entry_a.js"),
    json!({
      "result": ["f0", ["setup", "f1"], "f2"],
      "log": ["f0", "setup", "r0", "f1", "m1", "r1", "f2", "m2", "r2", "entry_a"],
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
    let expected_init_files = if preserve_modules {
      vec!["_virtual/a.init.js", "_virtual/b.init.js"]
    } else {
      vec!["a.init.js", "b.init.js"]
    };
    assert_eq!(bundle.init_files(), expected_init_files, "preserve_modules={preserve_modules}");
    assert_eq!(
      bundle.run_node(
        "eager.js",
        "globalThis.__useGate = true;",
        "console.log(JSON.stringify({ result: mod.result, log: globalThis.__initLog }));",
      ),
      json!({ "result": [1, 2, 1], "log": ["ext-start", "a", "ext-end", "b", "later", "eager"] }),
    );
    // Only the external starts at load. The entry facade for b runs its body on
    // a direct import, while later imports the implementation for deferred access.
    let expected_defer = json!({ "atLoad": ["ext-start", "ext-end"], "value": [2, 1], "log": ["ext-start", "ext-end", "a", "b", "later"] });
    assert_eq!(
      bundle.run_node(
        "defer.js",
        "globalThis.__useGate = false;",
        "const atLoad = [...globalThis.__initLog]; const value = mod.read(); console.log(JSON.stringify({ atLoad, value, log: globalThis.__initLog }));",
      ),
      expected_defer,
    );
  }

  // Both initializers also stay in order with a deferred external under default treeshake.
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
  assert_eq!(defer_ext_bundle.init_files(), vec!["_virtual/a.init.js", "_virtual/b.init.js"]);
}

#[tokio::test]
async fn unused_external_import_defer_esm() {
  // Default (`dce-only`) and `minify: true`: unused `import defer` of a side-effectful external
  // stays in `esm` output so its top-level `await` still runs, with no bare `import "ext"`.
  for minify in [RawMinifyOptions::DeadCodeEliminationOnly, RawMinifyOptions::Bool(true)] {
    let bundle = TempBundle::build(
      "unused-ext-defer",
      &[("main.js", "import defer * as ns from 'ext';\nexport const ok = 1;\n")],
      &["main"],
      BundlerOptions {
        external: Some(IsExternal::from(vec!["ext".to_string()])),
        minify: Some(minify),
        ..Default::default()
      },
    )
    .await;
    let code = &bundle.assets["main.js"];
    assert!(code.contains("import defer"), "expected import defer to stay: {code}");
    assert!(code.contains("\"ext\""), "expected external specifier to stay: {code}");
    assert!(!code.contains("import\"ext\"") && !code.contains("import \"ext\""), "{code}");
  }

  // Name deconfliction + `inlineConst: true`: unused `import defer` in a dependency keeps the
  // dependency alive and deconflicts its namespace binding against same-chunk declarations.
  let conflict_bundle = TempBundle::build(
    "unused-ext-defer-conflict",
    &[
      ("dep.js", "import defer * as ns from 'ext';\nexport const value = 1;\n"),
      ("main.js", "import { value } from './dep.js';\nconst ns = value;\nexport { ns };\n"),
    ],
    &["main"],
    BundlerOptions {
      external: Some(IsExternal::from(vec!["ext".to_string()])),
      optimization: Some(rolldown::OptimizationOption {
        inline_const: Some(rolldown::InlineConstOption::Bool(true)),
        ..Default::default()
      }),
      ..Default::default()
    },
  )
  .await;
  let conflict_code = &conflict_bundle.assets["main.js"];
  assert!(
    conflict_code.contains("import defer * as ns$1 from \"ext\";"),
    "expected deconflicted unused import defer: {conflict_code}"
  );
  assert!(conflict_code.contains("const ns = 1;"), "{conflict_code}");

  // `treeshake: false` keeps an unused external `import defer` even for a side-effect-free builtin
  // and through default `dce-only`.
  let no_treeshake_bundle = TempBundle::build(
    "unused-ext-defer-no-treeshake",
    &[("main.js", "import defer * as fs from 'node:fs';\nexport const ok = 1;\n")],
    &["main"],
    BundlerOptions {
      external: Some(IsExternal::from(vec!["node:fs".to_string()])),
      treeshake: TreeshakeOptions::Boolean(false),
      ..Default::default()
    },
  )
  .await;
  assert!(
    no_treeshake_bundle.assets["main.js"].contains("import defer * as fs from \"node:fs\";"),
    "{}",
    no_treeshake_bundle.assets["main.js"]
  );

  // Control 1: a side-effect-free external leaves the output under tree shaking.
  let pure_bundle = TempBundle::build(
    "unused-ext-defer-pure",
    &[("main.js", "import defer * as ns from 'ext';\nexport const ok = 1;\n")],
    &["main"],
    BundlerOptions {
      external: Some(IsExternal::from(vec!["ext".to_string()])),
      treeshake: TreeshakeOptions::Option(rolldown::InnerOptions {
        module_side_effects: ModuleSideEffects::Boolean(false),
        ..Default::default()
      }),
      ..Default::default()
    },
  )
  .await;
  let pure_code = &pure_bundle.assets["main.js"];
  assert!(!pure_code.contains("\"ext\"") && !pure_code.contains("import defer"), "{pure_code}");

  // Control 2: `cjs` output does not pull in deferred namespace helpers or `require("ext")`.
  let cjs_bundle = TempBundle::build(
    "unused-ext-defer-cjs",
    &[("main.js", "import defer * as ns from 'ext';\nexport const ok = 1;\n")],
    &["main"],
    BundlerOptions {
      format: Some(OutputFormat::Cjs),
      external: Some(IsExternal::from(vec!["ext".to_string()])),
      ..Default::default()
    },
  )
  .await;
  let cjs_code = &cjs_bundle.assets["main.js"];
  assert!(!cjs_code.contains("\"ext\"") && !cjs_code.contains("require("), "{cjs_code}");
  assert!(!cjs_code.contains("__deferNsCached"), "{cjs_code}");

  // Control 3: bundled modules with `treeshake: false` do not materialize `__deferNs`.
  let bundled_bundle = TempBundle::build(
    "unused-bundled-defer-no-treeshake",
    &[
      ("dep.js", "export const x = 1;\n"),
      ("main.js", "import defer * as ns from './dep.js';\nexport const ok = 1;\n"),
    ],
    &["main"],
    BundlerOptions { treeshake: TreeshakeOptions::Boolean(false), ..Default::default() },
  )
  .await;
  assert!(
    !bundled_bundle.assets["main.js"].contains("__deferNs"),
    "{}",
    bundled_bundle.assets["main.js"]
  );
}

const STRICT_DEFER_MODES: &[(&str, bool, bool)] =
  &[("inline", true, false), ("strict", false, false), ("strict-on-demand", false, true)];

fn strict_defer_options(
  inline: bool,
  on_demand_wrapping: bool,
  preserve_entry_signatures: Option<PreserveEntrySignatures>,
  side_effects_false_pattern: Option<&str>,
) -> BundlerOptions {
  BundlerOptions {
    preserve_entry_signatures,
    strict_execution_order: Some(true),
    treeshake: side_effects_false_pattern.map_or_else(TreeshakeOptions::default, |pattern| {
      TreeshakeOptions::Option(rolldown_common::InnerOptions {
        module_side_effects: ModuleSideEffects::Rules(vec![ModuleSideEffectsRule {
          test: Some(rolldown_utils::js_regex::HybridRegex::new(pattern).unwrap()),
          external: None,
          side_effects: false,
        }]),
        ..Default::default()
      })
    }),
    experimental: Some(ExperimentalOptions {
      on_demand_wrapping: Some(on_demand_wrapping),
      ..Default::default()
    }),
    code_splitting: inline.then(|| {
      CodeSplittingMode::Advanced(ManualCodeSplittingOptions {
        experimental_inline_common_chunks: Some(InlineCommonChunksOptions {
          max_size: Some(24.0 * 1024.0),
          max_duplicated_size: None,
          exclude: None,
        }),
        ..Default::default()
      })
    }),
    ..Default::default()
  }
}

#[tokio::test]
async fn strict_execution_order_reexport_barrel_defer() {
  // Exact `@nkzw/core/random.js` reproduction with `preserveEntrySignatures: false` (#12388):
  // `random-impl.js` is side-effect-free (`IndependentInitialization`), so without
  // `deferred_initializer_required_modules`, `random.js` becomes a consumer-local route and
  // panics when `inlineChunks` references `init_random` across chunks.
  let files = [
    (
      "random-impl.js",
      "const marker = { tag: 'random' };\nfunction random(min, max) { return (this === undefined ? 'unbound:' : 'bound:') + (min + max); }\nexport { random as t, marker as m };\n",
    ),
    (
      "random.js",
      "import { t as random, m as marker } from './random-impl.js';\nexport { random as default, marker };\n",
    ),
    (
      "eager.js",
      "import random, { marker } from './random.js';\nglobalThis.__eager = { value: random(1, 6), marker };\n",
    ),
    (
      "deferred.js",
      "import defer * as random from './random.js';\nglobalThis.__roll = () => ({ value: random.default(1, 6), marker: random.marker });\n",
    ),
  ];
  let expected = json!({
    "v1": "unbound:7", "v2": "unbound:7",
    "eager": "unbound:7", "sameRead": true, "sameEager": true,
  });
  let summary = "console.log(JSON.stringify({ v1: r1.value, v2: r2.value, eager: globalThis.__eager.value, sameRead: r1.marker === r2.marker, sameEager: r1.marker === globalThis.__eager.marker }));";

  for &(name, inline, on_demand) in STRICT_DEFER_MODES {
    let bundle = TempBundle::build(
      &format!("reexport-barrel-defer-{name}"),
      &files,
      &["eager", "deferred"],
      strict_defer_options(inline, on_demand, Some(PreserveEntrySignatures::False), None),
    )
    .await;
    if inline {
      assert!(!bundle.assets.contains_key("random.js"), "expected inlined record ({name})");
    }
    let defer_first = bundle.run_node(
      "deferred.js",
      "",
      &format!("const r1 = globalThis.__roll(), r2 = globalThis.__roll(); await import('./eager.js'); {summary}"),
    );
    assert_eq!(defer_first, expected, "deferred-first ({name})");

    let eager_first = bundle.run_node(
      "eager.js",
      "",
      &format!("await import('./deferred.js'); const r1 = globalThis.__roll(), r2 = globalThis.__roll(); {summary}"),
    );
    assert_eq!(eager_first, expected, "eager-first ({name})");
  }
}

#[tokio::test]
async fn strict_execution_order_reexport_barrel_defer_nested_and_demand() {
  // 1. Nested and star re-exports across side-effect-free ESM and `sideEffects: false` CJS
  // barrels under a deferred target, skipping an unrelated side-effectful sibling.
  let nested_files = [
    ("leaf-esm.js", "export const esmObj = { k: 'esm' };"),
    (
      "leaf-cjs.cjs",
      "globalThis.__initLog.push('leaf-cjs'); module.exports = { cjsObj: { k: 'cjs' } };",
    ),
    (
      "leaf-named-cjs.cjs",
      "globalThis.__initLog.push('leaf-named-cjs'); module.exports = { namedObj: { k: 'named-cjs' } };",
    ),
    ("unused-cjs.cjs", "globalThis.__initLog.push('unused-cjs'); module.exports = { unused: 99 };"),
    ("inner-esm.js", "export * from './leaf-esm.js';"),
    ("inner-cjs.js", "export { cjsObj } from './leaf-cjs.cjs';"),
    (
      "inner-named-cjs.js",
      "export { namedObj } from './leaf-named-cjs.cjs'; export { unused } from './unused-cjs.cjs';",
    ),
    (
      "outer-barrel.js",
      "export * from './inner-esm.js'; export * from './inner-cjs.js'; export { namedObj } from './inner-named-cjs.js';",
    ),
    (
      "main.js",
      "import defer * as ns from './outer-barrel.js'; globalThis.__initLog.push('main'); export const read = () => ({ esm: ns.esmObj, cjs: ns.cjsObj, named: ns.namedObj });",
    ),
  ];
  for (name, on_demand) in [("strict", false), ("on-demand", true)] {
    let bundle = TempBundle::build(
      &format!("nested-star-reexport-barrel-defer-{name}"),
      &nested_files,
      &["main"],
      strict_defer_options(false, on_demand, None, Some("inner-(?:cjs|named-cjs)\\.js$")),
    )
    .await;
    let result = bundle.run_node(
      "main.js",
      "",
      "const before = [...globalThis.__initLog], r1 = mod.read(), r2 = mod.read(); \
       console.log(JSON.stringify({ before, after: globalThis.__initLog, esm: r1.esm.k, cjs: r1.cjs.k, named: r1.named.k, same: r1.esm === r2.esm && r1.cjs === r2.cjs && r1.named === r2.named }));",
    );
    assert_eq!(
      result,
      json!({ "before": ["main"], "after": ["main", "leaf-cjs", "leaf-named-cjs"], "esm": "esm", "cjs": "cjs", "named": "named-cjs", "same": true }),
      "nested star ({name})"
    );
  }

  // 2. Escaping deferred namespace, `import.defer()`, and readiness-tracked shared barrel
  // (`ReadyForSyncExecution` re-entry throws `TypeError`).
  let demand_files = [
    (
      "shared-cjs.cjs",
      "globalThis.__initLog.push('shared-cjs'); globalThis.__onSharedEval?.(); module.exports = { value: 42 };",
    ),
    ("shared-barrel.js", "export { value } from './shared-cjs.cjs';"),
    ("target.js", "export { value } from './shared-barrel.js';"),
    ("dyn-target.js", "export { value } from './shared-barrel.js';"),
    ("eager.js", "import { value } from './shared-barrel.js'; export const eagerValue = value;"),
    (
      "deferred.js",
      "import defer * as ns from './target.js'; export const exportedNs = ns; export const loadDynamic = () => import.defer('./dyn-target.js');",
    ),
  ];
  for &(name, inline, on_demand) in STRICT_DEFER_MODES {
    let bundle = TempBundle::build(
      &format!("deferred-demand-shapes-{name}"),
      &demand_files,
      &["eager", "deferred"],
      strict_defer_options(inline, on_demand, Some(PreserveEntrySignatures::ExportsOnly), None),
    )
    .await;
    let defer_first = bundle.run_node(
      "deferred.js",
      "",
      "const atLoad = [...globalThis.__initLog]; \
       const escaped = mod.exportedNs.value; \
       const dynNs = await mod.loadDynamic(); \
       const eager = await import('./eager.js'); \
       console.log(JSON.stringify({ atLoad, escaped, dyn: dynNs.value, eager: eager.eagerValue, log: globalThis.__initLog }));",
    );
    assert_eq!(
      defer_first,
      json!({ "atLoad": [], "escaped": 42, "dyn": 42, "eager": 42, "log": ["shared-cjs"] }),
      "deferred demand shapes defer-first ({name})"
    );

    let reentry = bundle.run_node(
      "deferred.js",
      "",
      "const atLoad = [...globalThis.__initLog]; let err = null; \
       globalThis.__onSharedEval = () => { try { void mod.exportedNs.value; } catch (e) { err = e.name; } }; \
       const eager = await import('./eager.js'), dynNs = await mod.loadDynamic(); \
       console.log(JSON.stringify({ atLoad, err, eager: eager.eagerValue, escaped: mod.exportedNs.value, dyn: dynNs.value, log: globalThis.__initLog }));",
    );
    assert_eq!(
      reentry,
      json!({ "atLoad": [], "err": "TypeError", "eager": 42, "escaped": 42, "dyn": 42, "log": ["shared-cjs"] }),
      "deferred demand shapes reentry ({name})"
    );
  }
}

#[tokio::test]
async fn strict_execution_order_treeshaken_defer_preserves_lazy_barrels() {
  // Tree-shaken `import defer` inside a barrel or targeting a shared barrel must preserve
  // consumer-local routing for both CJS and independent ESM re-exports.
  let lazy_cjs = [
    ("lazy-a.cjs", "globalThis.__initLog.push('lazy-a'); module.exports = { a: 1 };"),
    ("lazy-b.cjs", "globalThis.__initLog.push('lazy-b'); module.exports = { b: 2 };"),
  ];
  let dead_in_barrel: Vec<(&str, &str)> = [
    lazy_cjs.as_slice(),
    &[
      ("dead-defer.js", "export const unused = 1;"),
      ("barrel.js", "import defer * as dead from './dead-defer.js'; export { a } from './lazy-a.cjs'; export { b } from './lazy-b.cjs';"),
      ("entry-a.js", "import { a } from './barrel.js'; export const result = a;"),
      ("entry-b.js", "import { b } from './barrel.js'; export const result = b;"),
    ],
  ]
  .concat();
  let dead_target: Vec<(&str, &str)> = [
    lazy_cjs.as_slice(),
    &[
      ("esm-a.js", "export const esmA = { tag: 'esm-a-marker' };"),
      ("esm-b.js", "export const esmB = { tag: 'esm-b-marker' };"),
      ("cjs-barrel.js", "export { a } from './lazy-a.cjs'; export { b } from './lazy-b.cjs';"),
      ("esm-barrel.js", "export { esmA } from './esm-a.js'; export { esmB } from './esm-b.js';"),
      ("dead-target.js", "import { a } from './cjs-barrel.js'; import { esmA } from './esm-barrel.js'; export const combined = [a, esmA];"),
      ("entry-a.js", "import defer * as dead from './dead-target.js'; import { a } from './cjs-barrel.js'; import { esmA } from './esm-barrel.js'; export const result = [a, esmA.tag];"),
      ("entry-b.js", "import { b } from './cjs-barrel.js'; import { esmB } from './esm-barrel.js'; export const result = [b, esmB.tag];"),
    ],
  ]
  .concat();

  let cases = [
    (
      "treeshaken-defer-in-barrel",
      dead_in_barrel.as_slice(),
      "barrel\\.js$",
      json!(1),
      json!(2),
      &["lazy-b"][..],
    ),
    (
      "treeshaken-defer-target-shared-barrel",
      dead_target.as_slice(),
      "(?:cjs-barrel|dead-target)\\.js$",
      json!([1, "esm-a-marker"]),
      json!([2, "esm-b-marker"]),
      &["lazy-b", "esm-b-marker"][..],
    ),
  ];

  for (case_name, files, pattern, expected_a, expected_b, forbidden) in cases {
    for &(mode, inline, on_demand) in STRICT_DEFER_MODES {
      let bundle = TempBundle::build(
        &format!("{case_name}-{mode}"),
        files,
        &["entry-a", "entry-b"],
        strict_defer_options(
          inline,
          on_demand,
          Some(PreserveEntrySignatures::ExportsOnly),
          Some(pattern),
        ),
      )
      .await;
      assert_eq!(
        bundle.run_eager("entry-a.js"),
        json!({ "result": expected_a, "log": ["lazy-a"] }),
        "{case_name} entry-a ({mode})"
      );
      assert_eq!(
        bundle.run_eager("entry-b.js"),
        json!({ "result": expected_b, "log": ["lazy-b"] }),
        "{case_name} entry-b ({mode})"
      );
      for marker in forbidden {
        assert!(
          !bundle.assets["entry-a.js"].contains(marker),
          "{case_name} entry-a pulled {marker} ({mode})"
        );
      }
    }
  }
}
