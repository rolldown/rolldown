use std::borrow::Cow;

use rolldown::{Bundler, BundlerOptions, ExperimentalOptions, InputItem};
use rolldown_common::{
  InlineConstConfig, InlineConstMode, InlineConstOption, OptimizationOption, ScanMode,
};
use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput,
  HookResolveIdReturn, HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
};

const ENTRY: &str = "virtual:entry";
const CONSTANT: &str = "virtual:constant";
const FOLDED: &str = "virtual:folded";

/// Serves the entry, a constant, and `dependency`, which folds that constant into a string.
#[derive(Debug)]
struct VirtualModules {
  dependency: &'static str,
}

impl Plugin for VirtualModules {
  fn name(&self) -> Cow<'static, str> {
    "virtual-modules".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    Ok(
      [ENTRY, CONSTANT, FOLDED]
        .contains(&args.specifier)
        .then(|| HookResolveIdOutput::from_id(args.specifier)),
    )
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    let code = match args.id {
      ENTRY => "import { value } from 'virtual:folded'; console.log(value);",
      CONSTANT => "export const K = 'k';",
      FOLDED => self.dependency,
      _ => return Ok(None),
    };
    Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }))
  }
}

/// The incremental cache shares its ASTs with each build. A link pass that allocates in the
/// arena of a shared AST leaves the memory in the cache, so the cache grows on every rebuild.
async fn assert_rebuilds_keep_arena_size(dependency: &'static str, inline_const_pass: u32) {
  let mut bundler = Bundler::with_plugins(
    BundlerOptions {
      input: Some(vec![InputItem { name: None, import: ENTRY.to_string() }]),
      optimization: Some(OptimizationOption {
        inline_const: Some(InlineConstOption::Config(InlineConstConfig {
          mode: Some(InlineConstMode::Smart),
          pass: inline_const_pass,
        })),
        ..Default::default()
      }),
      experimental: Some(ExperimentalOptions {
        incremental_build: Some(true),
        ..Default::default()
      }),
      ..Default::default()
    },
    vec![Plugin::new_shared(VirtualModules { dependency })],
  )
  .unwrap();
  bundler.incremental_generate(ScanMode::Full).await.unwrap();
  let after_full_build = bundler.cached_ast_arena_bytes();
  for _ in 0..3 {
    bundler.incremental_generate(ScanMode::Partial(vec![ENTRY.into()])).await.unwrap();
    assert_eq!(bundler.cached_ast_arena_bytes(), after_full_build);
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn cross_module_constant_folding() {
  assert_rebuilds_keep_arena_size(
    "import { K } from 'virtual:constant'; export const value = K + '-suffix';",
    2,
  )
  .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn constant_branch_pruning() {
  assert_rebuilds_keep_arena_size(
    "import { K } from 'virtual:constant'; export let value = 1; if (K.toUpperCase()) value = K;",
    1,
  )
  .await;
}
