use std::borrow::Cow;

use rolldown::{BundlerOptions, InputItem};
use rolldown_common::EmittedChunk;
use rolldown_plugin::{HookBuildStartArgs, HookUsage, Plugin, PluginContext};
use rolldown_testing::{manual_integration_test, test_config::TestMeta};

#[derive(Debug)]
struct EmitA;

impl Plugin for EmitA {
  fn name(&self) -> Cow<'static, str> {
    "emit-a".into()
  }

  async fn build_start(
    &self,
    ctx: &PluginContext,
    _args: &HookBuildStartArgs<'_>,
  ) -> Result<(), anyhow::Error> {
    ctx.emit_chunk(EmittedChunk {
      id: "./a.js".to_string(),
      file_name: Some("a.js".into()),
      ..Default::default()
    })?;
    Ok(())
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::BuildStart
  }
}

// `a.js`, `b.js` and `c.js` form a cycle, and `main.js` calls `import('./c.js')` before
// `import('./b.js')`. A host can load the emitted chunk of `a.js` before that, so these calls do
// not tell which entry loads first, and the walk keeps its order: `c.js`, `a.js`, `b.js`.
#[tokio::test(flavor = "multi_thread")]
async fn emitted_entry_in_cycle_keeps_walk_order() {
  manual_integration_test!()
    .build(TestMeta::default())
    .run_with_plugins(
      BundlerOptions {
        input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
        ..Default::default()
      },
      vec![Plugin::new_shared(EmitA)],
    )
    .await;
}
