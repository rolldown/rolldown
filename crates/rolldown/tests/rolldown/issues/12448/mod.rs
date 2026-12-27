use rolldown::{BundlerOptions, InputItem};
use rolldown_testing::{manual_integration_test, test_config::TestMeta};

// A package installed outside the cwd, like in the global virtual store of pnpm, shows only its
// path from the last `node_modules` in the output.
#[tokio::test(flavor = "multi_thread")]
async fn install_path_outside_cwd() {
  manual_integration_test!()
    .build(TestMeta::default())
    .run(BundlerOptions {
      input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
      cwd: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/issues/12448/app").into()),
      ..Default::default()
    })
    .await;
}
