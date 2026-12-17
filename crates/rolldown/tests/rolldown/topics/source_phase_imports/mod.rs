mod written_marker_unloadable;

use std::{path::PathBuf, process::Command};

use rolldown::{
  Bundler, BundlerOptions, ExperimentalOptions, InputItem, OutputFormat, Platform, WasmSourcePhase,
};
use rolldown_error::{DiagnosticOptions, EventKind};

// `INEFFECTIVE_DYNAMIC_IMPORT` strips the derived `?phase=source` marker so the warning and its
// `log.id` name the raw file, while keeping import attributes and any written `?phase=source` query.
#[tokio::test(flavor = "multi_thread")]
async fn ineffective_dynamic_import_strips_source_phase_marker() {
  struct TempDir(PathBuf);
  impl Drop for TempDir {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.0);
    }
  }

  let dir = std::env::temp_dir()
    .join(format!("rolldown-source-phase-ineffective-dynamic-import-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let _guard = TempDir(dir.clone());

  std::fs::write(dir.join("add.wasm"), b"\0asm\x01\0\0\0").unwrap();
  std::fs::write(dir.join("data.json"), "{\"a\":1}\n").unwrap();
  std::fs::write(
    dir.join("main.js"),
    r"
import source a from './add.wasm';
import source b from './add.wasm' with { type: 'x' };
import source c from './add.wasm?phase=source';
import d from './data.json' with { type: 'json' };
export { a, b, c, d };
export const loadA = () => import.source('./add.wasm');
export const loadB = () => import.source('./add.wasm', { with: { type: 'x' } });
export const loadC = () => import.source('./add.wasm?phase=source');
export const loadD = () => import('./data.json', { with: { type: 'json' } });
",
  )
  .unwrap();

  let cwd = dunce::canonicalize(&dir).unwrap();
  let output = Bundler::new(BundlerOptions {
    cwd: Some(cwd.clone()),
    platform: Some(Platform::Node),
    input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
    experimental: Some(ExperimentalOptions { import_attributes: Some(true), ..Default::default() }),
    ..Default::default()
  })
  .unwrap()
  .generate()
  .await
  .unwrap();

  let opts = DiagnosticOptions { cwd: cwd.clone() };
  let mut actual: Vec<(Option<String>, String)> = output
    .warnings
    .iter()
    .filter(|w| matches!(w.kind(), EventKind::IneffectiveDynamicImport))
    .map(|w| (w.id(), w.to_diagnostic_with(&opts).to_string()))
    .collect();
  actual.sort();

  let mut expected: Vec<(Option<String>, String)> = [
    "add.wasm",
    "add.wasm?attributes=%7B%22type%22%3A%22x%22%7D",
    "add.wasm?phase=source",
    "data.json?attributes=%7B%22type%22%3A%22json%22%7D",
  ]
  .into_iter()
  .map(|rel| {
    let full = cwd.join(rel).to_string_lossy().into_owned();
    let msg = format!(
      "[INEFFECTIVE_DYNAMIC_IMPORT] {rel} is dynamically imported by main.js but also statically imported by main.js, dynamic import will not move module into another chunk.\n"
    );
    (Some(full), msg)
  })
  .collect();
  expected.sort();

  assert_eq!(actual, expected);
}

// `fetch` and `fs` must pass the WebAssembly ESM integration compile options so `.wasm` modules
// importing `wasm:js-string` builtins and `wasm:js/string-constants` globals work identically to
// native `import source` / `preserve`, while regular `.wasm` modules keep working unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn wasm_js_string_builtins() {
  // Minimal Wasm module:
  // (module
  //   (import "wasm:js-string" "length" (func $length (param externref) (result i32)))
  //   (import "wasm:js/string-constants" "hello" (global $hello externref))
  //   (func (export "len") (param externref) (result i32)
  //     local.get 0
  //     call $length)
  //   (func (export "getHello") (result externref)
  //     global.get $hello))
  const STRING_BUILTINS_WASM: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic + version 1
    0x01, 0x0a, 0x02, // type section: 2 types
    0x60, 0x01, 0x6f, 0x01, 0x7f, // (param externref) -> (result i32)
    0x60, 0x00, 0x01, 0x6f, // () -> (result externref)
    0x02, 0x3b, 0x02, // import section: 2 imports
    0x0e, b'w', b'a', b's', b'm', b':', b'j', b's', b'-', b's', b't', b'r', b'i', b'n', b'g', 0x06,
    b'l', b'e', b'n', b'g', b't', b'h', 0x00, 0x00, // func type 0
    0x18, b'w', b'a', b's', b'm', b':', b'j', b's', b'/', b's', b't', b'r', b'i', b'n', b'g', b'-',
    b'c', b'o', b'n', b's', b't', b'a', b'n', b't', b's', 0x05, b'h', b'e', b'l', b'l', b'o', 0x03,
    0x6f, 0x00, // global externref immut
    0x03, 0x03, 0x02, 0x00, 0x01, // function section
    0x07, 0x12, 0x02, // export section
    0x03, b'l', b'e', b'n', 0x00, 0x01, // "len" -> func 1
    0x08, b'g', b'e', b't', b'H', b'e', b'l', b'l', b'o', 0x00, 0x02, // "getHello" -> func 2
    0x0a, 0x0d, 0x02, // code section
    0x06, 0x00, 0x20, 0x00, 0x10, 0x00, 0x0b, // local.get 0; call 0; end
    0x04, 0x00, 0x23, 0x00, 0x0b, // global.get 0; end
  ];
  const ADD_WASM: &[u8] = include_bytes!("wasm_fs/add.wasm");

  struct TempDir(PathBuf);
  impl Drop for TempDir {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.0);
    }
  }

  let dir =
    std::env::temp_dir().join(format!("rolldown-source-phase-js-string-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let _guard = TempDir(dir.clone());

  std::fs::write(dir.join("string_builtins.wasm"), STRING_BUILTINS_WASM).unwrap();
  std::fs::write(dir.join("add.wasm"), ADD_WASM).unwrap();
  std::fs::write(
    dir.join("main.js"),
    "import source strMod from './string_builtins.wasm';\nimport source addMod from './add.wasm';\nexport { strMod, addMod };\n",
  )
  .unwrap();

  let cwd = dunce::canonicalize(&dir).unwrap();
  let cases = [
    ("fs-esm", Platform::Node, WasmSourcePhase::Fs, OutputFormat::Esm, None),
    ("fs-cjs", Platform::Node, WasmSourcePhase::Fs, OutputFormat::Cjs, None),
    (
      "fetch-esm-streaming",
      Platform::Browser,
      WasmSourcePhase::Fetch,
      OutputFormat::Esm,
      Some("application/wasm"),
    ),
    (
      "fetch-esm-fallback",
      Platform::Browser,
      WasmSourcePhase::Fetch,
      OutputFormat::Esm,
      Some("application/octet-stream"),
    ),
    ("preserve-esm", Platform::Node, WasmSourcePhase::Preserve, OutputFormat::Esm, None),
  ];

  for (name, platform, strategy, format, fetch_content_type) in cases {
    let dist_dir = cwd.join(format!("dist-{name}"));
    Bundler::new(BundlerOptions {
      cwd: Some(cwd.clone()),
      dir: Some(dist_dir.to_string_lossy().into_owned()),
      platform: Some(platform),
      format: Some(format),
      input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
      experimental: Some(ExperimentalOptions {
        wasm_source_phase: Some(strategy),
        ..Default::default()
      }),
      ..Default::default()
    })
    .unwrap()
    .write()
    .await
    .unwrap();

    let pkg_type = if matches!(format, OutputFormat::Cjs) { "commonjs" } else { "module" };
    std::fs::write(dist_dir.join("package.json"), format!("{{\"type\":\"{pkg_type}\"}}\n"))
      .unwrap();

    let fetch_setup = if let Some(content_type) = fetch_content_type {
      format!(
        r"
      import {{ readFileSync }} from 'node:fs';
      globalThis.fetch = async (url) => new Response(readFileSync(new URL(url)), {{
        headers: {{ 'content-type': '{content_type}' }},
      }});
      "
      )
    } else {
      String::new()
    };
    let script = format!(
      r"
      import assert from 'node:assert/strict';
      {fetch_setup}
      const {{ strMod, addMod }} = await import('./main.js');
      assert.ok(strMod instanceof WebAssembly.Module);
      assert.deepEqual(WebAssembly.Module.imports(strMod), []);
      const strInstance = await WebAssembly.instantiate(strMod);
      assert.equal(strInstance.exports.len('hello'), 5);
      assert.equal(strInstance.exports.getHello(), 'hello');
      assert.ok(addMod instanceof WebAssembly.Module);
      assert.equal((await WebAssembly.instantiate(addMod)).exports.add(1, 2), 3);
      "
    );

    let output = Command::new("node")
      .current_dir(&dist_dir)
      .args(["--input-type=module", "-e", &script])
      .output()
      .unwrap();
    assert!(
      output.status.success(),
      "case `{name}` failed (status {:?})\nstdout:\n{}\nstderr:\n{}",
      output.status.code(),
      String::from_utf8_lossy(&output.stdout),
      String::from_utf8_lossy(&output.stderr),
    );
  }
}
