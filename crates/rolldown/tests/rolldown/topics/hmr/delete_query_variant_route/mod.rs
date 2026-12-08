use rolldown::{BundlerOptions, DevModeOptions, ExperimentalOptions, InputItem};
use rolldown_plugin::Plugin;
use rolldown_testing::{manual_integration_test, test_config::TestMeta};

use super::query_variant_load_fallback::QueryVariantLoadFallback;

/// A route that is loaded through its `?split` variant is renamed, like in TanStack Router
/// (rolldown#11970).
/// - `settings.js?split` is loaded from `settings.js`, which it registers with `addWatchFile`.
/// - Step 0 switches `routes.js` from `settings.js` to `about.js` and deletes `settings.js`. The
///   variant counts as deleted with its file, so it is not fetched again. The update is a patch
///   that re-runs `routes.js`.
#[tokio::test(flavor = "multi_thread")]
async fn delete_query_variant_route() {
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
