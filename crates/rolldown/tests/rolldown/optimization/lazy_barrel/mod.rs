use rolldown::{Bundler, BundlerOptions, InputItem, Platform};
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
    let bundler = bundle(entry).await;
    let modules = bundler.module_infos();
    let loaded = |name: &str| modules.iter().any(|m| m.key().ends_with(name));
    assert!(loaded("used.js"), "{entry}");
    assert_eq!(loaded("default.js"), entry == "combined.js" || needs_other, "{entry}");
    assert_eq!(loaded("other.js"), needs_other, "{entry}");
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_barrel_external_star_namespace() {
  for (entry, needs_other) in [
    ("star.js", true),
    ("nested-star.js", true),
    ("star-mixed.js", true),
    ("star-named.js", false),
    ("reexported-star-name.js", true),
  ] {
    let bundler = bundle(entry).await;
    assert_eq!(
      bundler.module_infos().iter().any(|m| m.key().ends_with("other.js")),
      needs_other,
      "{entry}"
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn lazy_barrel_resolved_namespace_reads() {
  for (entry, needs_other) in [
    ("read-reexported.js", false),
    ("read-reexported-import.js", false),
    ("read-esm-stars.js", false),
    ("read-ambiguous-stars.js", true),
    ("read-reexported-star.js", true),
    ("read-own-beside-star.js", true),
    ("call-reexported.js", true),
    ("escape-reexported.js", true),
    ("late-escape.js", true),
  ] {
    let bundler = bundle(entry).await;
    assert_eq!(
      bundler.module_infos().iter().any(|m| m.key().ends_with("other.js")),
      needs_other,
      "{entry}"
    );
  }
}

async fn bundle(entry: &str) -> Bundler {
  let mut bundler = Bundler::new(BundlerOptions {
    cwd: Some(
      concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/optimization/lazy_barrel").into(),
    ),
    input: Some(vec![InputItem { name: None, import: format!("./{entry}") }]),
    platform: Some(Platform::Node),
    experimental: Some(ExperimentalOptions { lazy_barrel: Some(true), ..Default::default() }),
    ..Default::default()
  })
  .unwrap();
  bundler.generate().await.unwrap_or_else(|err| panic!("{entry}: {err:?}"));
  bundler
}
