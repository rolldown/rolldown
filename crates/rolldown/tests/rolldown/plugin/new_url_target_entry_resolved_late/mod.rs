use std::{borrow::Cow, time::Duration};

use rolldown::{Bundler, BundlerOptions, InputItem};
use rolldown_common::{ExperimentalOptions, Output};
use rolldown_plugin::{
  HookLoadArgs, HookLoadReturn, HookResolveIdArgs, HookResolveIdReturn, HookUsage, Plugin,
  PluginContext, SharedLoadPluginContext,
};
use tokio::sync::Notify;

const CWD: &str =
  concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/plugin/new_url_target_entry_resolved_late");

/// Holds the `./worker.js` entry until the `new URL()` in `main.js` loads `worker.js`. A fixed
/// loader never loads it before the entry resolves, so the timeout ends the wait.
#[derive(Debug, Default)]
struct DelayWorkerEntry {
  worker_loaded: Notify,
}

impl Plugin for DelayWorkerEntry {
  fn name(&self) -> Cow<'static, str> {
    "delay-worker-entry".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    if args.is_entry && args.specifier == "./worker.js" {
      let _ = tokio::time::timeout(Duration::from_millis(300), self.worker_loaded.notified()).await;
    }
    Ok(None)
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    if args.id.ends_with("worker.js") {
      self.worker_loaded.notify_one();
    }
    Ok(None)
  }
}

// A `new URL()` target that is also an entry loads as the entry, even when the entry resolves
// after the importer of the target is parsed.
#[tokio::test(flavor = "multi_thread")]
async fn new_url_target_entry_resolved_late() {
  let output = Bundler::with_plugins(
    BundlerOptions {
      input: Some(vec![
        InputItem { name: Some("main".into()), import: "./main.js".into() },
        InputItem { name: Some("worker".into()), import: "./worker.js".into() },
      ]),
      cwd: Some(CWD.into()),
      experimental: Some(ExperimentalOptions {
        resolve_new_url_to_asset: Some(true),
        ..Default::default()
      }),
      ..Default::default()
    },
    vec![Plugin::new_shared(DelayWorkerEntry::default())],
  )
  .unwrap()
  .generate()
  .await
  .unwrap();

  let chunk_code = |name: &str| {
    output
      .assets
      .iter()
      .find_map(|output| match output {
        Output::Chunk(chunk) if chunk.filename.as_str() == name => Some(chunk.code.as_str()),
        _ => None,
      })
      .unwrap_or_else(|| panic!("no chunk `{name}`"))
  };
  let main = chunk_code("main.js");
  assert!(main.contains("new URL(\"./worker.js\", import.meta.url)"), "{main}");
  let worker = chunk_code("worker.js");
  assert!(worker.contains("globalThis.workerExecuted = true"), "{worker}");
  assert!(
    !output.assets.iter().any(|output| matches!(output, Output::Asset(_))),
    "`worker.js` was emitted as an asset"
  );
}
