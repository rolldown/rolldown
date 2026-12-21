use rolldown::{Bundler, BundlerOptions, InputItem};
use rolldown_common::ExperimentalOptions;

#[tokio::test(flavor = "multi_thread")]
async fn lazy_barrel_namespace_demand() {
  for (entry, needs_other) in [
    ("main.js", false),
    ("combined.js", false),
    ("call.js", true),
    ("escape.js", true),
    ("computed.js", true),
    ("export.js", true),
    ("eval.js", true),
  ] {
    let mut bundler = Bundler::new(BundlerOptions {
      cwd: Some(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/optimization/lazy_barrel").into(),
      ),
      input: Some(vec![InputItem { name: None, import: format!("./{entry}") }]),
      experimental: Some(ExperimentalOptions { lazy_barrel: Some(true), ..Default::default() }),
      ..Default::default()
    })
    .unwrap();
    bundler.generate().await.unwrap();
    let modules = bundler.module_infos();
    let loaded = |name: &str| modules.iter().any(|m| m.key().ends_with(name));
    assert!(loaded("used.js"), "{entry}");
    assert_eq!(loaded("default.js"), entry == "combined.js" || needs_other, "{entry}");
    assert_eq!(loaded("other.js"), needs_other, "{entry}");
  }
}
