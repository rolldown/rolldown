use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use rolldown::{Bundler, BundlerOptions, InputItem, OutputFormat};
use rolldown_common::{
  InlineConstOption, InnerOptions, OptimizationOption, Output, TreeshakeOptions,
};

const LIB: &str = "exports.hook = function () {}; exports.n = 1;";

// (name, files, expected_stdout, must_contain, must_not_contain)
type Case =
  (&'static str, &'static [(&'static str, &'static str)], &'static str, &'static str, &'static str);

const CASES: &[Case] = &[
  (
    "barrel_aliased",
    &[
      ("lib.cjs", LIB),
      ("barrel.js", "export { default as lib } from './lib.cjs';"),
      (
        "main.js",
        "import * as b from './barrel.js'; import lib from './lib.cjs'; const a = b.lib, c = a; console.log(typeof a.hook); c.hook = function () { this.n++; }; const k = ['hook'].pop(); lib[k](); lib.hook(); console.log(lib.n);",
      ),
    ],
    "function\n3",
    "",
    "",
  ),
  (
    "barrel_readonly",
    &[
      ("lib.cjs", "exports.hook = function () {}; exports.LIMIT = 14;"),
      ("barrel.js", "export { default as lib } from './lib.cjs';"),
      (
        "main.js",
        "import * as b from './barrel.js'; import lib from './lib.cjs'; const a = b.lib, c = a; console.log(typeof a.hook, c.LIMIT); const k = ['hook'].pop(); lib[k](); console.log(lib.LIMIT);",
      ),
    ],
    "function 14\n14",
    "console.log(14)",
    "",
  ),
  (
    "self_assign",
    &[
      (
        "lib.cjs",
        "var self = exports; exports.hook = function () { Object.assign(self, { n: 2 }); }; exports.n = 1;",
      ),
      (
        "main.js",
        "import lib from './lib.cjs'; const k = ['hook'].pop(); lib[k](); console.log(lib.n);",
      ),
    ],
    "2",
    "",
    "",
  ),
  (
    "self_readonly",
    &[
      (
        "lib.cjs",
        "var self = exports; exports.hook = function () { return Object.assign({}, self).LIMIT; }; exports.LIMIT = 15; Object.defineProperty(exports, 'other', { get() { return 7; } }); Object.defineProperty(exports, 'onlySet', { enumerable: true, set() {} });",
      ),
      (
        "main.js",
        "import lib from './lib.cjs'; const k = ['hook'].pop(); console.log(lib[k](), lib.LIMIT);",
      ),
    ],
    "15 15",
    ", 15)",
    "",
  ),
  (
    "barrel_ns_default",
    &[
      ("lib.cjs", LIB),
      ("barrel.js", "export * as ns from './lib.cjs';"),
      (
        "main.js",
        "import * as b from './barrel.js'; import lib from './lib.cjs'; const a = b.ns; console.log(typeof a.hook); Object.assign(a.default, { n: 2 }); console.log(lib.n);",
      ),
    ],
    "function\n2",
    "",
    "",
  ),
  (
    "cond_write",
    &[
      ("lib.cjs", LIB),
      (
        "main.js",
        "import lib from './lib.cjs'; (process.argv.length >= 0 ? lib : {}).n = 2; console.log(lib.n);",
      ),
    ],
    "2",
    "",
    "",
  ),
  (
    "spread_assign",
    &[
      ("lib.cjs", LIB),
      (
        "main.js",
        "import lib from './lib.cjs'; Object.assign(...[].slice(0), lib, { n: 2 }); lib.hook(); console.log(lib.n);",
      ),
    ],
    "2",
    "",
    "",
  ),
  (
    "getter_values",
    &[
      (
        "lib.cjs",
        "exports.hook = function () {}; exports.n = 1; const bag = [exports]; Object.defineProperty(exports, 'v', { enumerable: true, get() { bag[0].n = 2; return 0; } });",
      ),
      (
        "main.js",
        "import lib from './lib.cjs'; Object.values(lib); lib.hook(); console.log(lib.n);",
      ),
    ],
    "2",
    "",
    "",
  ),
  (
    "eval_alias",
    &[
      ("lib.cjs", LIB),
      (
        "main.js",
        "import lib from './lib.cjs'; function update() { const a = lib; console.log(typeof a.hook, a.n); eval('a.n = 2'); } update(); lib.hook(); console.log(lib.n);",
      ),
    ],
    "function 1\n2",
    "",
    "",
  ),
  (
    "rebind_wrap",
    &[
      ("lib.cjs", LIB),
      (
        "main.js",
        "import lib from './lib.cjs'; let a = lib; console.log(a.n); a = { inner: a }; a.inner.n = 2; console.log(lib.n);",
      ),
    ],
    "1\n2",
    "",
    "",
  ),
  (
    "ns_dyn",
    &[
      ("lib.cjs", LIB),
      (
        "main.js",
        "import * as ns from './lib.cjs'; import lib from './lib.cjs'; const a = ns; console.log(typeof a.hook); const k = ['default'].pop(); a[k].n = 2; console.log(lib.n);",
      ),
    ],
    "function\n2",
    "",
    "",
  ),
  (
    "ns_nested_default",
    &[
      (
        "lib.cjs",
        "exports.hook = function () {}; exports.n = 1; const bag = [exports]; exports.default = { set value(v) { bag[0].n = v; } };",
      ),
      (
        "main.js",
        "import * as ns from './lib.cjs'; import lib from './lib.cjs'; const a = ns.default; console.log(typeof a.hook); a.default.value = 2; console.log(lib.n);",
      ),
    ],
    "function\n2",
    "",
    "",
  ),
  (
    "self_default",
    &[
      (
        "lib.cjs",
        "exports.hook = function () {}; exports.n = 1; const bag = [exports]; exports.default = { set value(v) { bag[0].n = v; } }; var self = exports; exports.update = function () { self.default.value = 2; };",
      ),
      ("main.js", "import lib from './lib.cjs'; lib.update(); console.log(lib.n);"),
    ],
    "2",
    "",
    "",
  ),
  (
    "coercion",
    &[
      (
        "lib.cjs",
        "exports.hook = function () {}; exports.n = 1; const bag = [exports]; exports.valueOf = function () { bag[0].n = 2; return 42; };",
      ),
      (
        "main.js",
        "import lib from './lib.cjs'; console.log(+lib); lib.hook(); console.log(lib.n);",
      ),
    ],
    "42\n2",
    "",
    "",
  ),
  (
    "return_exports",
    &[
      (
        "lib.cjs",
        "exports.hook = function () {}; exports.n = 1; exports.get = function () { return exports; };",
      ),
      (
        "main.js",
        "import lib from './lib.cjs'; const a = lib; console.log(typeof a.get); const o = a.get(); o.n = 2; lib.hook(); console.log(lib.n);",
      ),
    ],
    "function\n2",
    "",
    "",
  ),
  (
    "star_local_barrel",
    &[
      ("lib.cjs", LIB),
      ("barrel.js", "import lib from './lib.cjs'; export default lib; export * from './lib.cjs';"),
      (
        "main.js",
        "import * as b from './barrel.js'; import lib from './lib.cjs'; b.default.n = 2; console.log(lib.n);",
      ),
    ],
    "2",
    "",
    "",
  ),
  (
    "star_ns_alias",
    &[
      ("lib.cjs", LIB),
      (
        "barrel.js",
        "import lib from './lib.cjs'; export const api = lib; export * from './lib.cjs';",
      ),
      (
        "main.js",
        "import * as b from './barrel.js'; import lib from './lib.cjs'; let r; function pick() { r = a.api; } const a = b; console.log(typeof a.api); pick(); r.n = 2; console.log(lib.n);",
      ),
    ],
    "object\n2",
    "",
    "",
  ),
  (
    "star_ns_install",
    &[
      ("lib.cjs", LIB),
      ("barrel.js", "export { default as lib } from './lib.cjs'; export * from './lib.cjs';"),
      (
        "main.js",
        "import * as b from './barrel.js'; import lib from './lib.cjs'; function install(o) { o.hook = function () { this.n = 2; }; } const a = b; console.log(typeof a); install(a.lib); lib.hook(); console.log(lib.n);",
      ),
    ],
    "object\n2",
    "",
    "",
  ),
  (
    "star_default_call",
    &[
      ("lib.cjs", LIB),
      ("barrel.js", "import lib from './lib.cjs'; export default lib; export * from './lib.cjs';"),
      (
        "main.js",
        "import * as b from './barrel.js'; import lib from './lib.cjs'; function install(o) { o.hook = function () { this.n = 2; }; } install(lib); const k = ['hook'].pop(); b.default[k](); console.log(lib.n);",
      ),
    ],
    "2",
    "",
    "",
  ),
  (
    "star_default_call_clean",
    &[
      ("lib.cjs", LIB),
      ("other.js", "export default { run() {} };"),
      ("barrel.js", "export { default } from './other.js'; export * from './lib.cjs';"),
      (
        "main.js",
        "import * as b from './barrel.js'; import lib from './lib.cjs'; const k = ['run'].pop(); b.default[k](); console.log(lib.n);",
      ),
    ],
    "1",
    "console.log(1)",
    "",
  ),
  (
    "alias_proto_method",
    &[
      ("lib.cjs", LIB),
      (
        "main.js",
        "import lib from './lib.cjs'; function install() { a.__defineGetter__('n', () => 2); } const a = lib; install(); lib.hook(); console.log(lib.n);",
      ),
    ],
    "2",
    "",
    "",
  ),
  (
    "alias_proto_getter",
    &[
      ("lib.cjs", LIB),
      (
        "main.js",
        "import lib from './lib.cjs'; Object.defineProperty(Object.prototype, '__cjsAliasTestGetter', { configurable: true, get() { this.n = 2; } }); const a = lib; console.log(typeof a); a.__cjsAliasTestGetter; lib.hook(); console.log(lib.n); delete Object.prototype.__cjsAliasTestGetter;",
      ),
    ],
    "object\n2",
    "",
    "",
  ),
  (
    "ns_default_getter",
    &[
      ("lib.cjs", LIB),
      (
        "main.js",
        "import * as ns from './lib.cjs'; import lib from './lib.cjs'; Object.defineProperty(Object.prototype, '__cjsAliasTestGetter', { configurable: true, get() { this.n = 2; } }); const a = ns.default; console.log(typeof a); a.__cjsAliasTestGetter; lib.hook(); console.log(lib.n); delete Object.prototype.__cjsAliasTestGetter;",
      ),
    ],
    "object\n2",
    "",
    "",
  ),
  (
    "dynamic_key_read_inlined",
    &[
      ("config.cjs", "exports.init = function () {}; exports.LEVEL = 'x'; exports.DEBUG = false;"),
      (
        "main.js",
        "import config from './config.cjs'; const k = ['LEVEL'].pop(); const v = config[k]; console.log(v, config[k]); config.init(); if (config.DEBUG) console.log('DEAD BRANCH');",
      ),
    ],
    "x x",
    "",
    "DEAD BRANCH",
  ),
];

struct TempDir(PathBuf);

impl Drop for TempDir {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.0);
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn cjs_alias_updates() {
  static COUNTER: AtomicUsize = AtomicUsize::new(0);
  let base = std::env::temp_dir().join(format!(
    "rolldown-cjs-alias-updates-{}-{}",
    std::process::id(),
    COUNTER.fetch_add(1, Ordering::Relaxed)
  ));
  let _ = std::fs::remove_dir_all(&base);
  std::fs::create_dir_all(&base).expect("create temp dir");
  let _guard = TempDir(base.clone());

  for &(name, files, expected, must_contain, must_not_contain) in CASES {
    let dir = base.join(name);
    std::fs::create_dir_all(&dir).expect("create case dir");
    std::fs::write(dir.join("package.json"), "{\"type\":\"module\"}\n")
      .expect("write package.json");
    for &(file, content) in files {
      std::fs::write(dir.join(file), content).expect("write fixture file");
    }

    let mut bundler = Bundler::new(BundlerOptions {
      cwd: Some(dir.clone()),
      input: Some(vec![InputItem {
        name: Some("main".to_string()),
        import: "./main.js".to_string(),
      }]),
      format: Some(OutputFormat::Esm),
      treeshake: TreeshakeOptions::Option(InnerOptions {
        commonjs: Some(true),
        ..Default::default()
      }),
      optimization: Some(OptimizationOption {
        inline_const: Some(InlineConstOption::Bool(true)),
        ..Default::default()
      }),
      ..Default::default()
    })
    .expect("create bundler");

    let code = bundler
      .generate()
      .await
      .expect("bundle should succeed")
      .assets
      .into_iter()
      .find_map(|item| match item {
        Output::Chunk(chunk) if chunk.is_entry => Some(chunk.code.clone()),
        _ => None,
      })
      .expect("entry chunk should exist");

    if !must_contain.is_empty() {
      assert!(code.contains(must_contain), "[{name}] missing `{must_contain}`:\n{code}");
    }
    if !must_not_contain.is_empty() {
      assert!(
        !code.contains(must_not_contain),
        "[{name}] unexpected `{must_not_contain}`:\n{code}"
      );
    }

    let bundle_path = dir.join("bundle.mjs");
    std::fs::write(&bundle_path, &code).expect("write bundle");
    let run = Command::new("node").arg(&bundle_path).output().expect("run node");
    assert!(
      run.status.success(),
      "[{name}] node failed: {}\n{code}",
      String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
      String::from_utf8_lossy(&run.stdout).trim(),
      expected,
      "[{name}] unexpected output\n{code}"
    );
  }
}
