use std::{
  io::Write,
  path::PathBuf,
  process::{Command, Stdio},
  sync::Arc,
};

use rolldown::{
  BundleOutput, Bundler, BundlerOptions, GlobalsOutputOption, InputItem, IsExternal,
  ModuleSideEffects, OutputFormat, TreeshakeOptions,
};
use rolldown_common::{InnerOptions, Output};
use rolldown_error::EventKind;
use rustc_hash::FxHashMap;

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.0);
  }
}

fn fixture_dir() -> PathBuf {
  PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/issues/11173_options"))
}

fn first_chunk_code(outputs: &[Output]) -> &str {
  outputs
    .iter()
    .find_map(|output| match output {
      Output::Chunk(chunk) => Some(chunk.code.as_str()),
      Output::Asset(_) => None,
    })
    .expect("expected a chunk output")
}

fn vue_globals_map() -> GlobalsOutputOption {
  let mut globals_map = FxHashMap::default();
  globals_map.insert("vue".to_string(), "Vue".to_string());
  GlobalsOutputOption::FxHashMap(globals_map)
}

async fn generate_vue_bundle(
  entry: &str,
  format: OutputFormat,
  globals: Option<GlobalsOutputOption>,
  configure: impl FnOnce(&mut BundlerOptions),
) -> BundleOutput {
  let mut options = BundlerOptions {
    cwd: Some(fixture_dir()),
    input: Some(vec![InputItem { name: Some("main".into()), import: entry.into() }]),
    external: Some(IsExternal::from(vec!["vue".into()])),
    format: Some(format),
    name: Some("Demo".into()),
    globals,
    ..Default::default()
  };
  configure(&mut options);
  let mut bundler = Bundler::new(options).expect("failed to create bundler");
  bundler.generate().await.expect("build should succeed")
}

fn assert_iife_no_require(format: OutputFormat, code: &str) {
  if matches!(format, OutputFormat::Iife) {
    assert!(!code.contains("require("), "IIFE must not call require():\n{code}");
  }
}

/// Runs `code` inside a fresh `node:vm` context with no `require` binding and asserts the
/// resulting `ctx.result` matches `expected_json`.
fn assert_runs_without_require(code: &str, ctx_setup_js: &str, expected_json: &str) {
  let runner = format!(
    "const assert = require('node:assert/strict');\n\
     const fs = require('node:fs');\n\
     const vm = require('node:vm');\n\
     const code = fs.readFileSync(0, 'utf8');\n\
     const ctx = ({ctx_setup_js});\n\
     ctx.globalThis = ctx;\n\
     vm.runInNewContext(code, ctx);\n\
     assert.deepEqual([...ctx.result], {expected_json});"
  );
  let mut child = Command::new("node")
    .args(["-e", &runner])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("failed to spawn node");
  child
    .stdin
    .take()
    .expect("stdin should be piped")
    .write_all(code.as_bytes())
    .expect("failed to write bundle code to node stdin");
  let output = child.wait_with_output().expect("failed to wait for node");
  assert!(
    output.status.success(),
    "node:vm execution without require failed:\nstdout:\n{}\nstderr:\n{}\ncode:\n{code}",
    String::from_utf8_lossy(&output.stdout),
    String::from_utf8_lossy(&output.stderr),
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn globals_fn_resolves_external_star_reexport() {
  for format in [OutputFormat::Iife, OutputFormat::Umd] {
    let globals_fn = GlobalsOutputOption::Fn(Arc::new(|id: &str| {
      let mapped = match id {
        "vue" => "CustomVue".to_string(),
        other => other.to_string(),
      };
      Box::pin(async move { Ok(mapped) })
    }));
    let output = generate_vue_bundle("./main.js", format, Some(globals_fn), |_| {}).await;
    assert!(
      output.warnings.is_empty(),
      "expected no warnings when globals fn resolves vue ({format:?}): {:?}",
      output.warnings
    );
    let code = first_chunk_code(&output.assets);
    assert!(
      code.contains("__reExport(demi_exports, vue)"),
      "expected __reExport to use wrapper param ({format:?}):\n{code}"
    );
    match format {
      OutputFormat::Iife => {
        assert_iife_no_require(format, code);
        assert!(code.contains("})(CustomVue);"), "IIFE should pass CustomVue:\n{code}");
      }
      OutputFormat::Umd => {
        assert!(code.contains("global.CustomVue"), "UMD should pass global.CustomVue:\n{code}");
        assert!(code.contains("define([\"vue\"]"), "UMD AMD should list vue:\n{code}");
      }
      _ => unreachable!(),
    }
    assert_runs_without_require(code, "{ CustomVue: { ref: (v) => v } }", "[1, true]");
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_globals_emits_warning_and_guesses_vue() {
  for format in [OutputFormat::Iife, OutputFormat::Umd] {
    let output = generate_vue_bundle("./main.js", format, None, |_| {}).await;
    assert!(
      output.warnings.iter().any(|w| matches!(w.kind(), EventKind::MissingGlobalName)),
      "expected MISSING_GLOBAL_NAME warning ({format:?}): {:?}",
      output.warnings
    );
    let code = first_chunk_code(&output.assets);
    assert!(
      code.contains("__reExport(demi_exports, vue)"),
      "expected __reExport to use guessed param ({format:?}):\n{code}"
    );
    assert_iife_no_require(format, code);
    assert_runs_without_require(code, "{ vue: { ref: (v) => v } }", "[1, true]");
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn external_live_bindings_false_and_side_effect_free() {
  for format in [OutputFormat::Iife, OutputFormat::Umd] {
    let output = generate_vue_bundle("./main.js", format, Some(vue_globals_map()), |options| {
      options.external_live_bindings = Some(false);
      options.treeshake = TreeshakeOptions::Option(InnerOptions {
        module_side_effects: ModuleSideEffects::Boolean(false),
        ..Default::default()
      });
    })
    .await;
    let code = first_chunk_code(&output.assets);
    assert!(
      code.contains("__reExport(demi_exports, vue)"),
      "expected __reExport to use wrapper param with externalLiveBindings:false ({format:?}):\n{code}"
    );
    if matches!(format, OutputFormat::Iife) {
      assert_iife_no_require(format, code);
      assert!(code.contains("})(Vue);"), "IIFE should pass Vue:\n{code}");
    } else {
      assert!(code.contains("global.Vue"), "UMD should pass global.Vue:\n{code}");
    }
    assert_runs_without_require(code, "{ Vue: { ref: (v) => v } }", "[1, true]");
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn default_import_interop_with_external_star_reexport() {
  for format in [OutputFormat::Iife, OutputFormat::Umd] {
    let output =
      generate_vue_bundle("./main_default.js", format, Some(vue_globals_map()), |_| {}).await;
    let code = first_chunk_code(&output.assets);
    assert!(
      code.contains("function(vue$1)"),
      "expected single raw factory parameter vue$1 without duplicates ({format:?}):\n{code}"
    );
    assert!(
      code.contains("let vue = __toESM(vue$1)"),
      "expected __toESM interop binding from raw parameter ({format:?}):\n{code}"
    );
    assert!(
      code.contains("__reExport(demi_exports, vue$1)"),
      "expected __reExport to copy from raw external parameter instead of __toESM wrapper ({format:?}):\n{code}"
    );
    assert_iife_no_require(format, code);
    assert_runs_without_require(
      code,
      "{ Vue: { tag: 'vue-default', ref: (v) => v } }",
      "['vue-default', 1, true]",
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn unresolved_global_vue_deconflicts_wrapper_param() {
  for format in [OutputFormat::Iife, OutputFormat::Umd] {
    let output =
      generate_vue_bundle("./main_global_conflict.js", format, Some(vue_globals_map()), |_| {})
        .await;
    let code = first_chunk_code(&output.assets);
    assert!(
      code.contains("function(vue$1)"),
      "expected wrapper parameter to deconflict to vue$1 ({format:?}):\n{code}"
    );
    assert!(
      code.contains("__reExport(demi_exports, vue$1)"),
      "expected __reExport to use deconflicted vue$1 parameter ({format:?}):\n{code}"
    );
    assert_iife_no_require(format, code);
    assert_runs_without_require(
      code,
      "{ Vue: { ref: (v) => v }, vue: 'raw-global-vue' }",
      "[1, true, 'raw-global-vue']",
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn default_import_and_unresolved_global_vue_deconflicts_wrapper_param() {
  for format in [OutputFormat::Iife, OutputFormat::Umd] {
    let output = generate_vue_bundle(
      "./main_default_global_conflict.js",
      format,
      Some(vue_globals_map()),
      |_| {},
    )
    .await;
    let code = first_chunk_code(&output.assets);
    assert!(
      code.contains("function(vue$2)"),
      "expected raw wrapper parameter to deconflict past global and interop binding ({format:?}):\n{code}"
    );
    assert!(
      code.contains("let vue$1 = __toESM(vue$2)"),
      "expected interop binding vue$1 from raw parameter vue$2 ({format:?}):\n{code}"
    );
    assert!(
      code.contains("__reExport(demi_exports, vue$2)"),
      "expected __reExport to use raw parameter vue$2 ({format:?}):\n{code}"
    );
    assert_iife_no_require(format, code);
    assert_runs_without_require(
      code,
      "{ Vue: { tag: 'vue-default', ref: (v) => v }, vue: 'raw-global-vue' }",
      "['vue-default', 1, true, 'raw-global-vue']",
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn mixed_mode_interop_and_external_star_reexport() {
  for format in [OutputFormat::Iife, OutputFormat::Umd] {
    let output =
      generate_vue_bundle("./main_mixed_mode.js", format, Some(vue_globals_map()), |_| {}).await;
    let code = first_chunk_code(&output.assets);
    assert!(
      code.contains("function(vue$4)"),
      "expected raw wrapper parameter vue$4 in mixed-mode ({format:?}):\n{code}"
    );
    assert!(
      code.contains("let vue$3 = __toESM(vue$4, 1)"),
      "expected node-mode interop binding from raw parameter ({format:?}):\n{code}"
    );
    assert!(
      code.contains("let vue = __toESM(vue$4)"),
      "expected non-node-mode interop binding from raw parameter ({format:?}):\n{code}"
    );
    assert!(
      code.contains("__reExport(demi_exports, vue$4)"),
      "expected __reExport to copy from raw parameter in mixed-mode ({format:?}):\n{code}"
    );
    assert_iife_no_require(format, code);
    assert_runs_without_require(
      code,
      "{ Vue: { __esModule: true, tag: 'raw', default: { tag: 'esm-default' } } }",
      "['raw', 'esm-default', 42, true]",
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn umd_loaded_via_real_node_cjs_require_sees_late_external_property() {
  let late_dir = PathBuf::from(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/rolldown/issues/11173_late_external_property"
  ));
  let mut bundler = Bundler::new(BundlerOptions {
    cwd: Some(late_dir),
    input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
    external: Some(IsExternal::from(vec!["vue".into()])),
    format: Some(OutputFormat::Umd),
    name: Some("Demo".into()),
    ..Default::default()
  })
  .expect("failed to create bundler");
  let output = bundler.generate().await.expect("build should succeed");
  let code = first_chunk_code(&output.assets);

  let temp_dir = TempDirGuard(std::env::temp_dir().join(format!(
    "rolldown-11173-umd-cjs-{}-{}",
    std::process::id(),
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
  )));
  let vue_dir = temp_dir.0.join("node_modules").join("vue");
  std::fs::create_dir_all(&vue_dir).expect("failed to create node_modules/vue");
  std::fs::write(vue_dir.join("index.js"), "module.exports = {};\n")
    .expect("failed to write vue mock");
  std::fs::write(temp_dir.0.join("bundle.cjs"), code).expect("failed to write umd bundle");

  let output = Command::new("node")
    .current_dir(&temp_dir.0)
    .args([
      "-e",
      "const assert = require('node:assert/strict'); require('./bundle.cjs'); assert.equal(globalThis.result, 42);",
    ])
    .output()
    .expect("failed to run node");
  assert!(
    output.status.success(),
    "real Node CJS require() of UMD bundle failed:\nstdout:\n{}\nstderr:\n{}\ncode:\n{code}",
    String::from_utf8_lossy(&output.stdout),
    String::from_utf8_lossy(&output.stderr),
  );
}
