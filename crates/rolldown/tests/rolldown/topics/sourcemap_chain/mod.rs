//! A build that is not incremental composes each run of consecutive transform maps before the
//! link stage, and drops the sourcemap chains after every module is rendered. An incremental
//! build keeps the chains as they are, and a partial rebuild reuses the chain of an unchanged
//! module. All these builds must emit the same maps.
//!
//! `main.js` is loaded with a map and then goes through three transforms, so its chain is
//! `Load`, `Transform`, `Transform`, `Transform`. `dep.js` has three `Transform` elements.

use std::{borrow::Cow, path::PathBuf, sync::Arc};

use arcstr::ArcStr;
use rolldown::{Bundler, BundlerOptions, ExperimentalOptions, InputItem, SourceMapType};
use rolldown_common::{Output, ScanMode};
use rolldown_error::BuildResult;
use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookTransformArgs, HookTransformOutput,
  HookTransformReturn, HookUsage, Plugin, SharedLoadPluginContext, SharedTransformPluginContext,
};
use rolldown_sourcemap::SourceMap;

fn fixture_dir() -> PathBuf {
  PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/topics/sourcemap_chain"))
}

fn is_fixture_module(id: &str) -> bool {
  id.ends_with("main.js") || id.ends_with("dep.js")
}

/// Prepends `line` to `code`, and returns the new code with a map back to `code`.
fn prepend(code: &str, id: &str, line: String) -> (String, SourceMap) {
  let mut magic_string = string_wizard::MagicString::new(code);
  magic_string.prepend(line);
  let map = magic_string.source_map(string_wizard::SourceMapOptions {
    include_content: true,
    source: Arc::from(id),
    hires: string_wizard::Hires::Boundary,
  });
  (magic_string.to_string(), map)
}

/// Loads `main.js` with a map, so the chain of `main.js` starts with a `Load` element.
#[derive(Debug)]
struct LoadWithMap;

impl Plugin for LoadWithMap {
  fn name(&self) -> Cow<'static, str> {
    "load-with-map".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Load
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    if !args.id.ends_with("main.js") {
      return Ok(None);
    }
    let code = std::fs::read_to_string(args.id)?;
    let (code, map) = prepend(&code, args.id, "globalThis.loaded = true;\n".to_string());
    Ok(Some(HookLoadOutput { code: code.into(), map: Some(map), ..Default::default() }))
  }
}

/// Prepends a line to each fixture module and returns a map.
#[derive(Debug)]
struct PrependTransform(&'static str);

impl Plugin for PrependTransform {
  fn name(&self) -> Cow<'static, str> {
    self.0.into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Transform
  }

  async fn transform(
    &self,
    _ctx: SharedTransformPluginContext,
    args: &HookTransformArgs<'_>,
  ) -> HookTransformReturn {
    if !is_fixture_module(args.id) {
      return Ok(None);
    }
    let (code, map) = prepend(args.code, args.id, format!("globalThis.{} = true;\n", self.0));
    Ok(Some(HookTransformOutput { code: Some(code), map: map.into(), ..Default::default() }))
  }
}

fn bundler(incremental_build: bool) -> Bundler {
  Bundler::with_plugins(
    BundlerOptions {
      cwd: Some(fixture_dir()),
      input: Some(vec![InputItem { name: Some("main".into()), import: "./main.js".into() }]),
      sourcemap: Some(SourceMapType::File),
      experimental: Some(ExperimentalOptions {
        incremental_build: Some(incremental_build),
        ..Default::default()
      }),
      ..Default::default()
    },
    vec![
      Plugin::new_shared(LoadWithMap),
      Plugin::new_shared(PrependTransform("first")),
      Plugin::new_shared(PrependTransform("second")),
      Plugin::new_shared(PrependTransform("third")),
    ],
  )
  .expect("failed to create bundler")
}

/// The code and the map JSON of the only chunk.
fn code_and_map(output: BuildResult<rolldown::BundleOutput>) -> (String, String) {
  let output = output.expect("build should succeed");
  let chunks: Vec<_> = output
    .assets
    .iter()
    .filter_map(|output| match output {
      Output::Chunk(chunk) => Some(chunk),
      Output::Asset(_) => None,
    })
    .collect();
  assert_eq!(chunks.len(), 1, "should emit one chunk");
  let map = chunks[0].map.as_ref().expect("should emit a map");
  (chunks[0].code.clone(), map.to_json_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn collapsed_chains_give_the_same_maps_as_full_chains() {
  let mut collapsing = bundler(false);
  let first = code_and_map(Box::pin(collapsing.generate()).await);
  // The first build dropped its chains. The second build scans the modules again.
  let second = code_and_map(Box::pin(collapsing.generate()).await);
  let mut incremental = bundler(true);
  let full = code_and_map(Box::pin(incremental.generate()).await);
  // The partial rebuild scans `main.js` again and takes `dep.js` and its chain from the cache.
  let main_id = ArcStr::from(fixture_dir().join("main.js").to_str().unwrap());
  let rebuilt = code_and_map(
    Box::pin(incremental.incremental_generate(ScanMode::Partial(vec![main_id]))).await,
  );

  assert_eq!(first, full);
  assert_eq!(second, full);
  assert_eq!(rebuilt, full);
}
