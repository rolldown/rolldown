use std::{borrow::Cow, fs};

use rolldown::{BundlerOptions, DevModeOptions, ExperimentalOptions, InputItem};
use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookUsage, Plugin, SharedLoadPluginContext,
};
use rolldown_testing::{manual_integration_test, test_config::TestMeta};

/// Gives the code of `dep.js` from its `load` hook, without `addWatchFile`. The harness checks
/// that the edited `dep.js` is watched, and the HMR step must show the new code.
#[derive(Debug)]
struct LoadDepPlugin;

impl Plugin for LoadDepPlugin {
  fn name(&self) -> Cow<'static, str> {
    "LoadDepPlugin".into()
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    if !args.id.ends_with("dep.js") {
      return Ok(None);
    }
    let code = fs::read_to_string(args.id)?;
    Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }))
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Load
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn load_hook_file() {
  manual_integration_test!()
    .build(TestMeta { expect_executed: false, ..Default::default() })
    .run_with_plugins(
      BundlerOptions {
        input: Some(vec![InputItem {
          name: Some("entry".to_string()),
          import: "./entry.js".to_string(),
        }]),
        experimental: Some(ExperimentalOptions {
          dev_mode: Some(DevModeOptions::default()),
          ..Default::default()
        }),
        ..Default::default()
      },
      vec![Plugin::new_shared(LoadDepPlugin)],
    )
    .await;
}
