use std::{
  borrow::Cow,
  sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
  },
};

use rolldown::{Bundler, BundlerOptions, ExperimentalOptions, InputItem};
use rolldown_common::ScanMode;
use rolldown_plugin::{
  HookCloseBundleArgs, HookLoadArgs, HookLoadReturn, HookNoopReturn, HookResolveIdArgs,
  HookResolveIdOutput, HookResolveIdReturn, HookUsage, Plugin, PluginContext,
  SharedLoadPluginContext,
};

const ENTRY: &str = "virtual:entry";

#[derive(Debug)]
struct FailingLoad {
  close_bundle_calls: Arc<AtomicUsize>,
}

impl Plugin for FailingLoad {
  fn name(&self) -> Cow<'static, str> {
    "failing-load".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load | HookUsage::CloseBundle
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    Ok((args.specifier == ENTRY).then(|| HookResolveIdOutput::from_id(ENTRY)))
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, _args: &HookLoadArgs<'_>) -> HookLoadReturn {
    Err(anyhow::anyhow!("load failed"))
  }

  async fn close_bundle(
    &self,
    _ctx: &PluginContext,
    _args: Option<&HookCloseBundleArgs<'_>>,
  ) -> HookNoopReturn {
    self.close_bundle_calls.fetch_add(1, Ordering::SeqCst);
    Ok(())
  }
}

fn create_bundler(incremental_build: bool) -> (Bundler, Arc<AtomicUsize>) {
  let close_bundle_calls = Arc::new(AtomicUsize::new(0));
  let bundler = Bundler::with_plugins(
    BundlerOptions {
      input: Some(vec![InputItem { name: None, import: ENTRY.to_string() }]),
      experimental: Some(ExperimentalOptions {
        incremental_build: Some(incremental_build),
        ..Default::default()
      }),
      ..Default::default()
    },
    vec![Plugin::new_shared(FailingLoad { close_bundle_calls: Arc::clone(&close_bundle_calls) })],
  )
  .unwrap();
  (bundler, close_bundle_calls)
}

#[tokio::test(flavor = "multi_thread")]
async fn close_bundle_runs_once_per_failed_build() {
  for incremental_build in [false, true] {
    let (mut bundler, close_bundle_calls) = create_bundler(incremental_build);

    assert!(bundler.generate().await.is_err(), "the first build fails");
    assert_eq!(close_bundle_calls.load(Ordering::SeqCst), 1);

    assert!(bundler.generate().await.is_err(), "the second build fails");
    assert_eq!(close_bundle_calls.load(Ordering::SeqCst), 2);

    bundler.close().await.unwrap();
    assert_eq!(close_bundle_calls.load(Ordering::SeqCst), 2, "incremental: {incremental_build}");
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn close_bundle_runs_once_after_failed_incremental_builds() {
  let (mut bundler, close_bundle_calls) = create_bundler(true);

  assert!(bundler.incremental_generate(ScanMode::Full).await.is_err(), "the first build fails");
  assert!(bundler.incremental_generate(ScanMode::Full).await.is_err(), "the second build fails");
  assert_eq!(close_bundle_calls.load(Ordering::SeqCst), 2);

  bundler.close().await.unwrap();
  assert_eq!(close_bundle_calls.load(Ordering::SeqCst), 2);
}
