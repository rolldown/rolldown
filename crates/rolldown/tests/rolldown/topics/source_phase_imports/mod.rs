mod written_marker_unloadable;

use std::{
  borrow::Cow,
  path::{Path, PathBuf},
  process::Command,
  sync::{Arc, Mutex},
};

use oxc::ast::{
  ast::{ExportDefaultDeclarationKind, Statement, StringLiteral},
  builder::AstBuilder,
};
use oxc::span::GetSpan;
use rolldown::{
  BundleOutput, Bundler, BundlerOptions, CodeSplittingMode, ExperimentalOptions, InputItem,
  OutputFormat, Platform, RawMinifyOptions, TreeshakeOptions, WasmSourcePhase,
};
use rolldown_common::{Output, OutputChunk};
use rolldown_error::{DiagnosticOptions, EventKind};
use rolldown_plugin::{
  HookGenerateBundleArgs, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookNoopReturn,
  HookRenderChunkArgs, HookRenderChunkReturn, HookTransformArgs, HookTransformAstArgs,
  HookTransformAstReturn, HookTransformOutput, HookTransformReturn, HookUsage, Plugin,
  PluginContext, SharedLoadPluginContext, SharedTransformPluginContext,
};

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

#[derive(Debug)]
enum WasmTestPlugin {
  Load,
  Transform,
  TransformAst,
  RecordDynamicImports(Arc<Mutex<(Vec<String>, Vec<String>)>>),
}

impl Plugin for WasmTestPlugin {
  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("wasm-source-test")
  }
  fn register_hook_usage(&self) -> HookUsage {
    match self {
      Self::Load => HookUsage::Load,
      Self::Transform => HookUsage::Transform,
      Self::TransformAst => HookUsage::TransformAst,
      Self::RecordDynamicImports(_) => HookUsage::RenderChunk | HookUsage::GenerateBundle,
    }
  }
  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    if matches!(self, Self::Load) && args.source_phase && args.raw_id.ends_with("add.wasm") {
      return Ok(Some(HookLoadOutput {
        code: "export default 'from-custom-load';\n".into(),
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
    if matches!(self, Self::Transform) && args.source_phase && args.raw_id.ends_with("add.wasm") {
      return Ok(Some(HookTransformOutput {
        code: Some(format!("globalThis.__transformed = true;\n{}", args.code)),
        ..Default::default()
      }));
    }
    Ok(None)
  }
  async fn transform_ast(
    &self,
    _ctx: &PluginContext,
    mut args: HookTransformAstArgs<'_>,
  ) -> HookTransformAstReturn {
    if matches!(self, Self::TransformAst) && args.id.ends_with("add.wasm?phase=source") {
      // SAFETY: `fields.allocator` is the program's own arena.
      unsafe { args.ast.program_cell_mut() }.with_mut(|fields| {
        let builder = AstBuilder::from_program(fields.allocator, fields.program);
        let Statement::ExportDefaultDeclaration(export) = &mut fields.program.body[1] else {
          panic!("expected builtin default-import wrapper");
        };
        export.declaration = ExportDefaultDeclarationKind::StringLiteral(StringLiteral::boxed(
          export.declaration.span(),
          "ast override",
          None,
          &builder,
        ));
      });
    }
    Ok(args.ast)
  }
  async fn render_chunk(
    &self,
    _ctx: &PluginContext,
    args: &HookRenderChunkArgs<'_>,
  ) -> HookRenderChunkReturn {
    if let Self::RecordDynamicImports(observed) = self
      && args.chunk.is_entry
    {
      observed.lock().unwrap().0 =
        args.chunk.dynamic_imports.iter().map(ToString::to_string).collect();
    }
    Ok(None)
  }
  async fn generate_bundle(
    &self,
    _ctx: &PluginContext,
    args: &mut HookGenerateBundleArgs<'_>,
  ) -> HookNoopReturn {
    if let Self::RecordDynamicImports(observed) = self
      && let Some(Output::Chunk(chunk)) =
        args.bundle.iter().find(|o| matches!(o, Output::Chunk(c) if c.is_entry))
    {
      let imports: Vec<String> = chunk.dynamic_imports.iter().map(ToString::to_string).collect();
      observed.lock().unwrap().1 = imports;
    }
    Ok(())
  }
}

fn output_chunks(output: &BundleOutput) -> Vec<&OutputChunk> {
  output
    .assets
    .iter()
    .filter_map(|a| match a {
      Output::Chunk(c) => Some(c.as_ref()),
      Output::Asset(_) => None,
    })
    .collect()
}

fn run_node_esm(dist: &Path, script: &str, label: &str) {
  std::fs::write(dist.join("package.json"), "{\"type\":\"module\"}\n").unwrap();
  let code = format!("import assert from 'node:assert/strict'; {script}");
  let output =
    Command::new("node").current_dir(dist).args(["--input-type=module", "-e", &code]).output();
  let output = output.unwrap();
  assert!(output.status.success(), "{label} failed:\n{}", String::from_utf8_lossy(&output.stderr));
}

async fn bundle_wasm_case(
  cwd: &Path,
  dist: Option<&Path>,
  entry: &str,
  strategy: WasmSourcePhase,
  plugin: Option<WasmTestPlugin>,
  configure: impl FnOnce(&mut BundlerOptions),
) -> BundleOutput {
  let mut opts = BundlerOptions {
    cwd: Some(cwd.to_path_buf()),
    dir: dist.map(|d| d.to_string_lossy().into_owned()),
    format: Some(OutputFormat::Esm),
    input: Some(vec![InputItem { name: Some("main".into()), import: entry.into() }]),
    experimental: Some(ExperimentalOptions {
      wasm_source_phase: Some(strategy),
      ..Default::default()
    }),
    ..Default::default()
  };
  configure(&mut opts);
  let plugins = plugin.map(Plugin::new_shared).into_iter().collect();
  let mut bundler = Bundler::with_plugins(opts, plugins).unwrap();
  if dist.is_some() { bundler.write().await.unwrap() } else { bundler.generate().await.unwrap() }
}

// `preserve` and `default-import` render `import.source()` directly against the emitted `.wasm`
// asset (`import.source("./assets/...")` / `import("./assets/...").then((m) => m.default)`) with
// no extra wrapper chunk, keeping compilation lazy also when `codeSplitting: false`, while user
// `load` / `transform` / `transform_ast` overrides stay on the normal module path.
#[tokio::test(flavor = "multi_thread")]
async fn wasm_dynamic_preserve_and_default_import() {
  struct TempDir(PathBuf);
  impl Drop for TempDir {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.0);
    }
  }

  let dir = std::env::temp_dir()
    .join(format!("rolldown-source-phase-dynamic-direct-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let _guard = TempDir(dir.clone());

  std::fs::write(dir.join("add.wasm"), include_bytes!("wasm_dynamic/add.wasm")).unwrap();
  // Valid Wasm header (`\0asm` v1) + corrupt body: eager compilation fails on import while lazy
  // compilation only rejects when the dynamic call runs.
  std::fs::write(dir.join("bad.wasm"), b"\0asm\x01\0\0\0\xff\xff").unwrap();
  for (file, contents) in [
    (
      "main.js",
      "globalThis.__mainRan = true;\nexport const loadWasm = () => import.source('./add.wasm');\nexport const loadBad = () => import.source('./bad.wasm');\n",
    ),
    (
      "cross_main.js",
      "export const loadAdd = () => import.source(/* webpackIgnore: true */ './add.wasm');\nexport const loadLazy = () => import('./cross_lazy.js');\n",
    ),
    ("cross_lazy.js", "import source wasm from './add.wasm';\nexport { wasm };\n"),
    ("bare_unused.js", "import.source('./bad.wasm');\n"),
  ] {
    std::fs::write(dir.join(file), contents).unwrap();
  }
  let cwd = dunce::canonicalize(&dir).unwrap();

  // 1. Direct dynamic form, `dynamicImports` hooks, and lazy compilation (`codeSplitting` on/off).
  for (strategy, add_expr, bad_prefix) in [
    (
      WasmSourcePhase::Preserve,
      "import.source(\"./assets/add-DkMAU0Nf.wasm\")",
      "import.source(\"./assets/bad-",
    ),
    (
      WasmSourcePhase::DefaultImport,
      "import(\"./assets/add-DkMAU0Nf.wasm\").then((m) => m.default)",
      "import(\"./assets/bad-",
    ),
  ] {
    for code_splitting in [true, false] {
      let dist = cwd.join(format!("dist-{}-{code_splitting}", strategy.as_str()));
      let observed = Arc::new(Mutex::new((Vec::new(), Vec::new())));
      let output = bundle_wasm_case(
        &cwd,
        Some(&dist),
        "./main.js",
        strategy,
        Some(WasmTestPlugin::RecordDynamicImports(Arc::clone(&observed))),
        |o| o.code_splitting = Some(CodeSplittingMode::Bool(code_splitting)),
      )
      .await;

      let chunks = output_chunks(&output);
      assert_eq!(chunks.len(), 1, "no extra chunk for {strategy:?} split={code_splitting}");
      let mut expected_assets: Vec<String> = output
        .assets
        .iter()
        .filter_map(|a| match a {
          Output::Asset(asset) => Some(asset.filename.to_string()),
          Output::Chunk(_) => None,
        })
        .collect();
      expected_assets.sort();
      assert_eq!(expected_assets.len(), 2);
      assert!(expected_assets.iter().any(|p| p == "assets/add-DkMAU0Nf.wasm"));
      assert!(expected_assets.iter().any(|p| p.starts_with("assets/bad-")));

      let (render_chunk, generate_bundle) = observed.lock().unwrap().clone();
      let returned: Vec<String> =
        chunks[0].dynamic_imports.iter().map(ToString::to_string).collect();
      for list in [&returned, &render_chunk, &generate_bundle] {
        assert_eq!(
          *list,
          Vec::<String>::new(),
          "dynamicImports must not list wasm assets or placeholders ({strategy:?} split={code_splitting})"
        );
      }

      let code = &chunks[0].code;
      assert!(code.contains(add_expr) && code.contains(bad_prefix), "{strategy:?}:\n{code}");
      assert!(!code.contains("import source ") && !code.contains("import wasm "), "\n{code}");
      assert!(!code.contains("__esmMin"), "\n{code}");

      if strategy == WasmSourcePhase::Preserve {
        run_node_esm(
          &dist,
          "const mod = await import('./main.js'); assert.equal(globalThis.__mainRan, true); const m = await mod.loadWasm(); assert.ok(m instanceof WebAssembly.Module); assert.equal((await WebAssembly.instantiate(m)).exports.add(2, 3), 5); await assert.rejects(() => mod.loadBad(), WebAssembly.CompileError);",
          &format!("preserve split={code_splitting}"),
        );
      }
    }
  }

  // 2. Cross-chunk static + dynamic: no extra wasm chunk, same `WebAssembly.Module` identity.
  let dist = cwd.join("dist-cross");
  let output =
    bundle_wasm_case(&cwd, Some(&dist), "./cross_main.js", WasmSourcePhase::Preserve, None, |_| {})
      .await;
  let chunks = output_chunks(&output);
  assert_eq!(chunks.len(), 2);
  let main_chunk = chunks.iter().find(|c| c.filename == "main.js").unwrap();
  assert!(
    main_chunk
      .code
      .contains("import.source(\n\t/* webpackIgnore: true */\n\t\"./assets/add-DkMAU0Nf.wasm\"\n)")
  );
  run_node_esm(
    &dist,
    "import { loadAdd, loadLazy } from './main.js'; assert.equal(await loadAdd(), (await loadLazy()).wasm);",
    "cross-chunk preserve",
  );

  // 3. Nested entry directory resolves chunk-relative `../assets/...` path.
  let dist = cwd.join("dist-nested");
  let output =
    bundle_wasm_case(&cwd, Some(&dist), "./main.js", WasmSourcePhase::Preserve, None, |o| {
      o.entry_filenames = Some("nested/[name].js".to_string().into());
      o.code_splitting = Some(CodeSplittingMode::Bool(false));
    })
    .await;
  let chunks = output_chunks(&output);
  assert_eq!(chunks.len(), 1);
  assert!(chunks[0].code.contains("import.source(\"../assets/add-DkMAU0Nf.wasm\")"));
  run_node_esm(
    &dist,
    "const mod = await import('./nested/main.js'); assert.equal(globalThis.__mainRan, true); assert.equal((await WebAssembly.instantiate(await mod.loadWasm())).exports.add(4, 5), 9); await assert.rejects(() => mod.loadBad(), WebAssembly.CompileError);",
    "nested preserve",
  );

  // 4. `treeshake: false` + `minify: true` keeps bare `import.source()` without hoisting.
  let output =
    bundle_wasm_case(&cwd, None, "./bare_unused.js", WasmSourcePhase::Preserve, None, |o| {
      o.code_splitting = Some(CodeSplittingMode::Bool(false));
      o.treeshake = TreeshakeOptions::Boolean(false);
      o.minify = Some(RawMinifyOptions::Bool(true));
    })
    .await;
  let code = &output_chunks(&output)[0].code;
  assert!(code.contains("import.source(") && code.contains("./assets/bad-"), "\n{code}");
  assert!(!code.contains("import source "), "\n{code}");

  // 5. Control cases: user `load`, `transform`, and `transform_ast` overrides are not bypassed.
  let ast_script =
    "import { loadWasm } from './main.js'; assert.equal(await loadWasm(), 'ast override');";
  for (name, plugin, strategy, code_splitting, expected_chunks, script) in [
    (
      "load",
      WasmTestPlugin::Load,
      WasmSourcePhase::Preserve,
      false,
      1,
      "import { loadWasm } from './main.js'; assert.equal(await loadWasm(), 'from-custom-load');",
    ),
    (
      "transform",
      WasmTestPlugin::Transform,
      WasmSourcePhase::Preserve,
      true,
      2,
      "import { loadWasm } from './main.js'; assert.equal(globalThis.__transformed, undefined); const m = await loadWasm(); assert.equal(globalThis.__transformed, true); assert.ok(m instanceof WebAssembly.Module);",
    ),
    (
      "transform-ast-split",
      WasmTestPlugin::TransformAst,
      WasmSourcePhase::DefaultImport,
      true,
      2,
      ast_script,
    ),
    (
      "transform-ast-nosplit",
      WasmTestPlugin::TransformAst,
      WasmSourcePhase::DefaultImport,
      false,
      1,
      ast_script,
    ),
  ] {
    let dist = cwd.join(format!("dist-override-{name}"));
    let output = bundle_wasm_case(&cwd, Some(&dist), "./main.js", strategy, Some(plugin), |o| {
      o.code_splitting = Some(CodeSplittingMode::Bool(code_splitting));
    })
    .await;
    assert_eq!(output_chunks(&output).len(), expected_chunks, "override {name}");
    run_node_esm(&dist, script, &format!("override {name}"));
  }
}

// Same-chunk `preserve` / `default-import` dynamic calls reuse the hoisted static import binding
// (`import source wasm$1` / `import wasm$1`, deconflicted from shadowed locals) so sibling TLA
// under `default-import` and `strictExecutionOrder: true` under `preserve` both work regardless
// of `codeSplitting`.
#[tokio::test(flavor = "multi_thread")]
async fn wasm_same_chunk_reuses_hoisted_import_binding() {
  struct TempDir(PathBuf);
  impl Drop for TempDir {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.0);
    }
  }

  let dir = std::env::temp_dir()
    .join(format!("rolldown-source-phase-same-chunk-hoisted-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let _guard = TempDir(dir.clone());

  std::fs::write(dir.join("add.wasm"), include_bytes!("wasm_dynamic/add.wasm")).unwrap();
  std::fs::write(
    dir.join("early.js"),
    "export const early = import.source('./add.wasm');\nawait Promise.resolve();\n",
  )
  .unwrap();
  std::fs::write(
    dir.join("main.js"),
    "import { early } from './early.js';\nimport source addMod from './add.wasm';\nexport const loadShadowed = (wasm) => [wasm, import.source('./add.wasm')];\nexport { early, addMod };\n",
  )
  .unwrap();
  let cwd = dunce::canonicalize(&dir).unwrap();

  for code_splitting in [true, false] {
    for strict_execution_order in [false, true] {
      for (strategy, import_decl, forbidden_dynamic) in [
        (
          WasmSourcePhase::DefaultImport,
          "import wasm$1 from \"./assets/add-DkMAU0Nf.wasm\";",
          "import(\"./assets/add-",
        ),
        (
          WasmSourcePhase::Preserve,
          "import source wasm$1 from \"./assets/add-DkMAU0Nf.wasm\";",
          "import.source(",
        ),
      ] {
        let dist =
          cwd.join(format!("dist-{}-{code_splitting}-{strict_execution_order}", strategy.as_str()));
        let output = bundle_wasm_case(&cwd, Some(&dist), "./main.js", strategy, None, |o| {
          o.code_splitting = Some(CodeSplittingMode::Bool(code_splitting));
          o.strict_execution_order = Some(strict_execution_order);
        })
        .await;
        let chunks = output_chunks(&output);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].dynamic_imports.len(), 0);
        let code = &chunks[0].code;
        assert!(code.contains(import_decl), "{strategy:?}:\n{code}");
        assert!(code.contains("Promise.resolve().then(() => wasm$1)"), "{strategy:?}:\n{code}");
        assert!(!code.contains("Promise.resolve().then(() => add_default)"), "\n{code}");
        assert!(!code.contains(forbidden_dynamic), "{strategy:?}:\n{code}");
        if strategy == WasmSourcePhase::Preserve {
          run_node_esm(
            &dist,
            "const mod = await import('./main.js'); assert.equal(await mod.early, mod.addMod); const [arg, p] = mod.loadShadowed('x'); assert.equal(arg, 'x'); assert.equal(await p, mod.addMod); assert.equal((await WebAssembly.instantiate(mod.addMod)).exports.add(1, 2), 3);",
            &format!("same-chunk preserve split={code_splitting} strict={strict_execution_order}"),
          );
        }
      }
    }
  }
}
