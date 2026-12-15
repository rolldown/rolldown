use rolldown::{BundlerOptions, InputItem, OutputFormat};
use rolldown_common::{
  CodeSplittingMode, ManualCodeSplittingOptions, MatchGroup, MatchGroupName, MatchGroupTest,
};
use rolldown_testing::{
  integration_test::NamedBundlerOptions, manual_integration_test, test_config::TestMeta,
};
use rolldown_utils::js_regex::HybridRegex;

#[tokio::test(flavor = "multi_thread")]
async fn allow_extension_cross_chunk_reexport_mixed_entry() {
  // Verifies emitted `AllowExtension` entries merged into `group` keep facades whenever `group`
  // cannot expose their exports (CJS, external, dynamic/competing `export *`, cross-chunk; #11767).
  let options = BundlerOptions {
    input: Some(vec![InputItem { name: Some("index".into()), import: "./index.js".into() }]),
    external: Some(
      vec![
        "node:path".to_string(),
        "ext_star".to_string(),
        "ext_then_left".to_string(),
        "ext_then_right".to_string(),
      ]
      .into(),
    ),
    code_splitting: Some(CodeSplittingMode::Advanced(ManualCodeSplittingOptions {
      include_dependencies_recursively: Some(false),
      groups: Some(vec![
        MatchGroup {
          name: MatchGroupName::Static("group".to_string()),
          test: Some(MatchGroupTest::Regex(HybridRegex::new("seg_").unwrap())),
          ..Default::default()
        },
        MatchGroup {
          name: MatchGroupName::Static("cjs".to_string()),
          test: Some(MatchGroupTest::Regex(HybridRegex::new("cjs_").unwrap())),
          ..Default::default()
        },
      ]),
      ..Default::default()
    })),
    ..Default::default()
  };
  let mut configs = super::cross_chunk_reexport_fixture::es_and_cjs(options.clone());
  configs.extend([
    NamedBundlerOptions {
      description: Some("strict-es".to_string()),
      options: BundlerOptions { strict_execution_order: Some(true), ..options.clone() },
      snapshot: None,
      config_name: Some("strict-es".to_string()),
      expect_execution_failure: None,
    },
    NamedBundlerOptions {
      description: Some("strict-cjs".to_string()),
      options: BundlerOptions {
        format: Some(OutputFormat::Cjs),
        strict_execution_order: Some(true),
        ..options
      },
      snapshot: None,
      config_name: Some("strict-cjs".to_string()),
      expect_execution_failure: None,
    },
  ]);
  manual_integration_test!()
    .build(TestMeta { expect_executed: true, snapshot: false, ..Default::default() })
    .run_multiple(
      configs,
      vec![super::cross_chunk_reexport_fixture::emit_chunks(&[
        "./seg_local.js",
        "./seg_pure.js",
        "./seg_star.js",
        "./seg_barrel.js",
        "./seg_barrel_named.js",
        "./seg_external.js",
        "./seg_external_named.js",
        "./seg_external_ns.js",
        "./seg_external_only.js",
        "./seg_ext_order.js",
        "./seg_ambiguous_then.js",
        "./seg_single_then.js",
        "./seg_mixed_star.js",
        "./seg_namespace.js",
        "./seg_named.js",
        "./seg_cjs_only.js",
        "./seg_commonjs.cjs",
      ])],
    )
    .await;
}
