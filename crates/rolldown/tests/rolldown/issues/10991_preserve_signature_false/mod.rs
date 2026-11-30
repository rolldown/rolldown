use std::borrow::Cow;

use rolldown::{BundlerOptions, InputItem, PreserveEntrySignatures};
use rolldown_common::EmittedChunk;
use rolldown_plugin::{HookBuildStartArgs, HookUsage, Plugin, PluginContext};
use rolldown_testing::{manual_integration_test, test_config::TestMeta};

#[derive(Debug)]
struct EmitEntriesPlugin;

impl Plugin for EmitEntriesPlugin {
  fn name(&self) -> Cow<'static, str> {
    "emit-entries-plugin".into()
  }

  async fn build_start(
    &self,
    ctx: &PluginContext,
    _args: &HookBuildStartArgs<'_>,
  ) -> Result<(), anyhow::Error> {
    for name in ["top", "middle", "base"] {
      ctx.emit_chunk(EmittedChunk {
        id: format!("./{name}.js"),
        name: Some(name.into()),
        preserve_entry_signatures: (name == "middle").then_some(PreserveEntrySignatures::False),
        ..Default::default()
      })?;
    }
    Ok(())
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::BuildStart
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn emitted_entry_folds_when_sibling_reexport_dropped() {
  manual_integration_test!()
    .build(TestMeta::default())
    .run_with_plugins(
      BundlerOptions {
        input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
        ..Default::default()
      },
      vec![Plugin::new_shared(EmitEntriesPlugin)],
    )
    .await;
}
