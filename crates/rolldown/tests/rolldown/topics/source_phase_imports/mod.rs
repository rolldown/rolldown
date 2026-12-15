mod written_marker_unloadable;

use std::path::PathBuf;

use rolldown::{Bundler, BundlerOptions, ExperimentalOptions, InputItem, Platform};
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
