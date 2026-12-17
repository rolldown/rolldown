use rolldown::{AssetFilenamesOutputOption, Bundler, BundlerOptions, InputItem, ModuleType};
use rolldown_common::Output;

/// Not in the `module_types/asset_escape` fixture: `\` is a path separator on Windows.
#[tokio::test(flavor = "multi_thread")]
async fn backslash_in_asset_path_is_escaped() {
  let cwd =
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/function/module_types/asset_escape");
  let mut bundler = Bundler::new(BundlerOptions {
    input: Some(vec![InputItem { name: None, import: "./main.js".to_string() }]),
    cwd: Some(cwd.into()),
    module_types: Some(std::iter::once((".txt".to_string(), ModuleType::Asset)).collect()),
    asset_filenames: Some(AssetFilenamesOutputOption::String(r"assets/[name]\n[extname]".into())),
    ..Default::default()
  })
  .unwrap();

  let output = bundler.generate().await.unwrap();
  let code = output
    .assets
    .iter()
    .find_map(|output| match output {
      Output::Chunk(chunk) => Some(&chunk.code),
      Output::Asset(_) => None,
    })
    .unwrap();

  assert!(code.contains(r#""./assets/foo\\n.txt""#), "unexpected asset path:\n{code}");
}
