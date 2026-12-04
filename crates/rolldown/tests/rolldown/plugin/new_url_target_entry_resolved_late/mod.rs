use std::{borrow::Cow, sync::Arc, time::Duration};

use rolldown::{Bundler, BundlerOptions, InputItem};
use rolldown_common::{ExperimentalOptions, ModuleInfo, NormalModule, Output};
use rolldown_plugin::{
  HookNoopReturn, HookResolveIdArgs, HookResolveIdReturn, HookUsage, Plugin, PluginContext,
};
use tokio::sync::Notify;

const CWD: &str =
  concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/plugin/new_url_target_entry_resolved_late");

/// Holds the `./worker.js` entry until `main.js`, which has the `new URL()` of `worker.js`, is
/// parsed.
#[derive(Debug, Default)]
struct DelayWorkerEntry {
  main_parsed: Notify,
}

impl Plugin for DelayWorkerEntry {
  fn name(&self) -> Cow<'static, str> {
    "delay-worker-entry".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::ModuleParsed
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    if args.is_entry && args.specifier == "./worker.js" {
      let _ = tokio::time::timeout(Duration::from_secs(10), self.main_parsed.notified()).await;
    }
    Ok(None)
  }

  async fn module_parsed(
    &self,
    _ctx: &PluginContext,
    module_info: Arc<ModuleInfo>,
    _normal_module: &NormalModule,
  ) -> HookNoopReturn {
    if module_info.id.ends_with("main.js") {
      self.main_parsed.notify_one();
    }
    Ok(())
  }
}

// A `new URL()` target that is also an entry keeps its code in the entry chunk, and the URL
// points to a copy of the file, also when the entry resolves after the importer is parsed.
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
  let worker = chunk_code("worker.js");
  assert!(worker.contains("globalThis.workerExecuted = true"), "{worker}");
  let asset = output
    .assets
    .iter()
    .find_map(|output| match output {
      Output::Asset(asset) => Some(asset),
      Output::Chunk(_) => None,
    })
    .expect("`worker.js` was not copied as an asset");
  assert_eq!(asset.source.as_bytes(), std::fs::read(format!("{CWD}/worker.js")).unwrap());
  let main = chunk_code("main.js");
  assert!(main.contains(&format!("new URL(\"{}\", import.meta.url)", asset.filename)), "{main}");
}
