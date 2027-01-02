use std::borrow::Cow;

use rolldown::{Bundler, BundlerOptions, InputItem};
use rolldown_common::{
  ExperimentalOptions, Output, TreeshakeOptions, side_effects::HookSideEffects,
};
use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput,
  HookResolveIdReturn, HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
};

#[derive(Debug)]
struct Modules;

impl Plugin for Modules {
  fn name(&self) -> Cow<'static, str> {
    "modules".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    Ok(Some(HookResolveIdOutput::from_id(args.specifier)))
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    let (code, side_effects) = match args.id {
      "named.js" => ("import { a } from 'barrel.js'; console.log(a);", None),
      "namespace.js" => ("import * as ns from 'barrel.js'; console.log(ns.a);", None),
      // With `treeshake: false`, only a plugin hook can mark a module as side-effect-free.
      "barrel.js" => (
        "export { a } from 'a.js'; import { b } from 'b.js'; console.log(b);",
        Some(HookSideEffects::False),
      ),
      "a.js" => ("export const a = 'A';", None),
      "b.js" => ("export const b = 'B';", None),
      _ => return Ok(None),
    };
    Ok(Some(HookLoadOutput { code: code.into(), side_effects, ..Default::default() }))
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn keeps_imports_of_the_barrel_body() {
  for entry in ["named.js", "namespace.js"] {
    let mut bundler = Bundler::with_plugins(
      BundlerOptions {
        input: Some(vec![InputItem { name: None, import: entry.to_string() }]),
        treeshake: TreeshakeOptions::Boolean(false),
        experimental: Some(ExperimentalOptions { lazy_barrel: Some(true), ..Default::default() }),
        ..Default::default()
      },
      vec![Plugin::new_shared(Modules)],
    )
    .unwrap();
    let output = bundler.generate().await.unwrap_or_else(|err| panic!("{entry}: {err:?}"));
    let Some(Output::Chunk(chunk)) = output.assets.first() else {
      panic!("{entry}: expected a chunk");
    };
    assert!(chunk.code.contains(r#"console.log("B")"#), "{entry}:\n{}", chunk.code);
  }
}
