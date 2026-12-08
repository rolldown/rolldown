use rolldown::{BundlerOptions, DevModeOptions, ExperimentalOptions, InputItem};
use rolldown_plugin::Plugin;
use rolldown_testing::{manual_integration_test, test_config::TestMeta};

use super::query_variant_load_fallback::QueryVariantLoadFallback;

/// `dep.js` is used only through its variant `dep.js?split`, so it has no module of its own
/// (the case in rolldown#11970).
/// - Step 0 removes the import from `app.js` and deletes `dep.js`. The variant counts as
///   deleted with its file, so it is not fetched again. The update is a patch that re-runs
///   `app.js`.
#[tokio::test(flavor = "multi_thread")]
async fn delete_query_variant_only() {
  manual_integration_test!()
    .build(TestMeta::default())
    .run_with_plugins(
      BundlerOptions {
        input: Some(vec![InputItem {
          name: Some("main".to_string()),
          import: "./main.js".to_string(),
        }]),
        experimental: Some(ExperimentalOptions {
          dev_mode: Some(DevModeOptions::default()),
          ..Default::default()
        }),
        ..Default::default()
      },
      vec![Plugin::new_shared(QueryVariantLoadFallback)],
    )
    .await;
}
