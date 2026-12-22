use rolldown::{BundlerOptions, DevModeOptions, ExperimentalOptions, InputItem};
use rolldown_plugin::Plugin;
use rolldown_testing::{manual_integration_test, test_config::TestMeta};

use super::query_variant_load_fallback::QueryVariantLoadFallback;

/// The variant of a deleted file is still imported.
/// - Step 0 deletes `dep.js`. The update starts from `app.js`, which still imports
///   `./dep.js?split`, so it fails with an error that names the import.
/// - Step 1 creates `dep.js` again. The update recovers.
#[tokio::test(flavor = "multi_thread")]
async fn delete_query_variant_still_imported() {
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
