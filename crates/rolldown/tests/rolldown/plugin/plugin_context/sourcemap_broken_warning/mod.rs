use std::borrow::Cow;

use rolldown::{Bundler, BundlerOptions, InputItem, SourceMapType};
use rolldown_plugin::{HookTransformOutputMap, HookUsage, Plugin};

/// A plugin whose `transform` hook returns code without providing a sourcemap.
/// `output_map` controls whether the result has `map: Omitted` (which triggers
/// `SOURCEMAP_BROKEN` when sourcemap output is enabled) or `map: Null` (which
/// always suppresses the warning). `mutate` controls whether the returned code
/// differs from the input — `SOURCEMAP_BROKEN` fires either way, since Rollup
/// keys off whether a map was provided, not whether the code changed.
#[derive(Debug)]
struct NoMapTransformPlugin {
  output_map: fn() -> HookTransformOutputMap,
  mutate: bool,
}

impl Plugin for NoMapTransformPlugin {
  fn name(&self) -> Cow<'static, str> {
    "no-map-transform".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Transform
  }

  async fn transform(
    &self,
    _ctx: rolldown_plugin::SharedTransformPluginContext,
    args: &rolldown_plugin::HookTransformArgs<'_>,
  ) -> rolldown_plugin::HookTransformReturn {
    // Only transform the entry module, not rolldown's internal runtime module,
    // so each test produces exactly one `SOURCEMAP_BROKEN` warning.
    if !args.id.ends_with("entry.js") {
      return Ok(None);
    }
    let code = if self.mutate {
      args.code.replace("'hello world'", "'hello from plugin'")
    } else {
      args.code.to_string()
    };
    Ok(Some(rolldown_plugin::HookTransformOutput {
      code: Some(code),
      map: (self.output_map)(),
      ..Default::default()
    }))
  }
}

/// A plugin whose `renderChunk` hook returns code without providing a sourcemap.
/// `output_map` controls the result's `map` field the same way as
/// [`NoMapTransformPlugin`].
#[derive(Debug)]
struct NoMapRenderChunkPlugin {
  output_map: fn() -> HookTransformOutputMap,
}

impl Plugin for NoMapRenderChunkPlugin {
  fn name(&self) -> Cow<'static, str> {
    "no-map-render-chunk".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::RenderChunk
  }

  async fn render_chunk(
    &self,
    _ctx: &rolldown_plugin::PluginContext,
    args: &rolldown_plugin::HookRenderChunkArgs<'_>,
  ) -> rolldown_plugin::HookRenderChunkReturn {
    Ok(Some(rolldown_plugin::HookRenderChunkOutput {
      code: format!("{}\n// rendered by plugin", args.code),
      map: (self.output_map)(),
      source_type: None,
    }))
  }
}

/// A captured `SOURCEMAP_BROKEN` warning: `(plugin, message, id)`.
type CapturedWarning = (Option<String>, String, Option<String>);

/// Builds `entry.js` with `plugin` and returns the `SOURCEMAP_BROKEN` warnings
/// collected into `BundleOutput::warnings`. `sourcemap` controls whether
/// sourcemap output is enabled.
async fn run(
  sourcemap: Option<SourceMapType>,
  plugin: impl Plugin + 'static,
) -> Vec<CapturedWarning> {
  let mut bundler = Bundler::with_plugins(
    BundlerOptions {
      input: Some(vec![InputItem {
        name: Some("entry".to_string()),
        import: "./entry.js".to_string(),
      }]),
      cwd: Some(
        concat!(
          env!("CARGO_MANIFEST_DIR"),
          "/tests/rolldown/plugin/plugin_context/sourcemap_broken_warning"
        )
        .into(),
      ),
      sourcemap,
      ..Default::default()
    },
    vec![Plugin::new_shared(plugin)],
  )
  .expect("failed to create bundler");

  let output = bundler.generate().await.expect("build should succeed");
  output
    .warnings
    .iter()
    .filter(|warning| warning.kind().to_string() == "SOURCEMAP_BROKEN")
    .map(|warning| (warning.plugin(), warning.to_string(), warning.id()))
    .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn omitted_map_emits_sourcemap_broken_warning() {
  let warnings = Box::pin(run(
    Some(SourceMapType::File),
    NoMapTransformPlugin { output_map: || HookTransformOutputMap::Omitted, mutate: true },
  ))
  .await;
  assert_eq!(warnings.len(), 1, "exactly one SOURCEMAP_BROKEN warning must be emitted");
  let (plugin, message, id) = &warnings[0];
  assert_eq!(plugin.as_deref(), Some("no-map-transform"));
  assert!(
    message.contains("didn't generate a sourcemap"),
    "warning message should mention the missing sourcemap, got: {message}"
  );
  // The transform warning carries the id of the transformed module.
  assert!(
    id.as_deref().is_some_and(|id| id.ends_with("entry.js")),
    "transform SOURCEMAP_BROKEN warning should carry the module id, got: {id:?}"
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn omitted_map_emits_warning_even_when_code_unchanged() {
  // Rollup emits `SOURCEMAP_BROKEN` whenever a transform hook returns code without
  // a sourcemap, even if the returned code is identical to the input (see Rollup's
  // `transform-without-sourcemap-render-chunk` fixture).
  let warnings = Box::pin(run(
    Some(SourceMapType::File),
    NoMapTransformPlugin { output_map: || HookTransformOutputMap::Omitted, mutate: false },
  ))
  .await;
  assert_eq!(
    warnings.len(),
    1,
    "SOURCEMAP_BROKEN warning must be emitted when map is Omitted, even if code is unchanged"
  );
  assert_eq!(warnings[0].0.as_deref(), Some("no-map-transform"));
}

#[tokio::test(flavor = "multi_thread")]
async fn null_map_suppresses_sourcemap_broken_warning() {
  let warnings = Box::pin(run(
    Some(SourceMapType::File),
    NoMapTransformPlugin { output_map: || HookTransformOutputMap::Null, mutate: true },
  ))
  .await;
  assert!(warnings.is_empty(), "SOURCEMAP_BROKEN warning must not be emitted when map is Null");
}

#[tokio::test(flavor = "multi_thread")]
async fn omitted_map_without_sourcemap_suppresses_warning() {
  let warnings = Box::pin(run(
    None,
    NoMapTransformPlugin { output_map: || HookTransformOutputMap::Omitted, mutate: true },
  ))
  .await;
  assert!(
    warnings.is_empty(),
    "SOURCEMAP_BROKEN warning must not be emitted when sourcemap output is disabled, \
     mirroring Rollup which only inspects the sourcemap chain while collapsing sourcemaps"
  );
}

/// Mirrors Vite's `vite:build-html` plugin: a transform rewrites a module's
/// body into a pure `import` (side-effect-only) so the module contributes no
/// code to any final chunk. Rollup does NOT emit `SOURCEMAP_BROKEN` in that
/// case because its warning fires during chunk sourcemap collapse, and a
/// module whose body never reaches a chunk is never walked.
#[derive(Debug)]
struct RewriteToImportOnly;

impl Plugin for RewriteToImportOnly {
  fn name(&self) -> Cow<'static, str> {
    "rewrite-to-import-only".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Transform
  }

  async fn transform(
    &self,
    _ctx: rolldown_plugin::SharedTransformPluginContext,
    args: &rolldown_plugin::HookTransformArgs<'_>,
  ) -> rolldown_plugin::HookTransformReturn {
    if !args.id.ends_with("entry.js") {
      return Ok(None);
    }
    Ok(Some(rolldown_plugin::HookTransformOutput {
      code: Some("import './reexport-target.js';".to_string()),
      // Map omitted on purpose: Rollup pushes `{ missing: true }` into the
      // chain here. We push `SourcemapChainElement::Omitted` and rely on the
      // chunk-render-time check to skip the warning because the rewritten
      // entry has no body left to contribute to the chunk.
      map: HookTransformOutputMap::Omitted,
      ..Default::default()
    }))
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn omitted_map_suppressed_when_module_contributes_no_code_to_chunk() {
  let mut bundler = Bundler::with_plugins(
    BundlerOptions {
      input: Some(vec![InputItem {
        name: Some("entry".to_string()),
        import: "./entry.js".to_string(),
      }]),
      cwd: Some(
        concat!(
          env!("CARGO_MANIFEST_DIR"),
          "/tests/rolldown/plugin/plugin_context/sourcemap_broken_warning"
        )
        .into(),
      ),
      sourcemap: Some(SourceMapType::File),
      ..Default::default()
    },
    vec![Plugin::new_shared(RewriteToImportOnly)],
  )
  .expect("failed to create bundler");

  let output = bundler.generate().await.expect("build should succeed");
  let warnings: Vec<_> =
    output.warnings.iter().filter(|w| w.kind().to_string() == "SOURCEMAP_BROKEN").collect();
  assert!(
    warnings.is_empty(),
    "SOURCEMAP_BROKEN must not fire when the transformed module's code does not reach a chunk \
     (matches Rollup, where `collapseSourcemaps` only walks chains of modules in the chunk's \
     `usedModules`). Got: {warnings:?}"
  );
}

#[tokio::test(flavor = "multi_thread")]
async fn render_chunk_omitted_map_emits_sourcemap_broken_warning() {
  let warnings = Box::pin(run(
    Some(SourceMapType::File),
    NoMapRenderChunkPlugin { output_map: || HookTransformOutputMap::Omitted },
  ))
  .await;
  assert_eq!(warnings.len(), 1, "exactly one SOURCEMAP_BROKEN warning must be emitted");
  let (plugin, message, id) = &warnings[0];
  assert_eq!(plugin.as_deref(), Some("no-map-render-chunk"));
  assert!(
    message.contains("didn't generate a sourcemap"),
    "warning message should mention the missing sourcemap, got: {message}"
  );
  // `renderChunk` operates on a chunk, not a module, so it carries no id.
  assert_eq!(*id, None, "renderChunk SOURCEMAP_BROKEN warning must not carry an `id`");
}

#[tokio::test(flavor = "multi_thread")]
async fn render_chunk_null_map_suppresses_sourcemap_broken_warning() {
  let warnings = Box::pin(run(
    Some(SourceMapType::File),
    NoMapRenderChunkPlugin { output_map: || HookTransformOutputMap::Null },
  ))
  .await;
  assert!(warnings.is_empty(), "renderChunk returning `map: null` must suppress SOURCEMAP_BROKEN");
}

#[tokio::test(flavor = "multi_thread")]
async fn render_chunk_omitted_map_without_sourcemap_suppresses_warning() {
  let warnings =
    Box::pin(run(None, NoMapRenderChunkPlugin { output_map: || HookTransformOutputMap::Omitted }))
      .await;
  assert!(
    warnings.is_empty(),
    "renderChunk SOURCEMAP_BROKEN must not be emitted when sourcemap output is disabled"
  );
}
