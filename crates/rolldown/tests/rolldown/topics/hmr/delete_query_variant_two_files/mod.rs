use rolldown::{BundlerOptions, DevModeOptions, ExperimentalOptions, InputItem};
use rolldown_plugin::Plugin;
use rolldown_testing::{manual_integration_test, test_config::TestMeta};

use super::query_variant_load_fallback::QueryVariantLoadFallback;

/// Two files are deleted in one batch, like a route folder: `b.js`, and `a.js`, which `b.js`
/// uses through its variant `a.js?split`.
/// - Step 0 removes the import of `b.js` from `app.js` and deletes both files. `b.js` counts as
///   deleted for the delete of `a.js` too, so it is not fetched again. The update is a patch that
///   re-runs `app.js`.
#[tokio::test(flavor = "multi_thread")]
async fn delete_query_variant_two_files() {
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
