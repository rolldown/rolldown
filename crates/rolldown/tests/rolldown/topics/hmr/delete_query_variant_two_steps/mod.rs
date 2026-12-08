use rolldown::{BundlerOptions, DevModeOptions, ExperimentalOptions, InputItem};
use rolldown_plugin::Plugin;
use rolldown_testing::{manual_integration_test, test_config::TestMeta};

use super::query_variant_load_fallback::QueryVariantLoadFallback;

/// Two files of a route are deleted in two batches, as a watcher can report a folder delete.
/// `app.js` imports `route.js?split`, and `route.js` imports `form.js`.
/// - Step 0 removes the import from `app.js` and deletes `route.js`. The update is a patch that
///   re-runs `app.js`.
/// - Step 1 deletes `form.js`. Its importer `route.js?split` still counts as deleted from step 0,
///   so it is not fetched again, and the update has no error.
#[tokio::test(flavor = "multi_thread")]
async fn delete_query_variant_two_steps() {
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
