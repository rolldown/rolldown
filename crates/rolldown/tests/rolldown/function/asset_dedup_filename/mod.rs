use std::{
  borrow::Cow,
  sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
  },
};

use arcstr::ArcStr;
use rolldown::{
  AssetFilenamesOutputOption, Bundler, BundlerOptions, DevModeOptions, ExperimentalOptions,
  InputItem,
};
use rolldown_common::{EmittedAsset, Output, OutputAsset};
use rolldown_plugin::{
  __inner::SharedPluginable, HookRenderChunkArgs, HookRenderChunkReturn, HookTransformArgs,
  HookTransformReturn, HookUsage, Plugin, PluginContext, SharedTransformPluginContext,
};

/// Identical content shared by every deduplicated asset; only the name varies.
const SHARED_SOURCE: &str = "shared";

/// One `this.emitFile({ type: 'asset' })` call.
#[derive(Debug, Default)]
struct Emit {
  name: Option<String>,
  original_file_name: Option<String>,
  file_name: Option<String>,
  source: String,
}

impl Emit {
  /// A deduplicated asset: shared content, no explicit file name.
  fn dedup(name: &str) -> Self {
    Self { name: Some(name.into()), source: SHARED_SOURCE.into(), ..Default::default() }
  }

  /// An asset with an explicit file name, which is never deduplicated.
  fn explicit(file_name: &str) -> Self {
    Self { file_name: Some(file_name.into()), source: SHARED_SOURCE.into(), ..Default::default() }
  }

  /// An asset whose content differs from the deduplicated ones.
  fn distinct(name: &str, source: &str) -> Self {
    Self { name: Some(name.into()), source: source.into(), ..Default::default() }
  }

  fn with_original(mut self, original_file_name: &str) -> Self {
    self.original_file_name = Some(original_file_name.into());
    self
  }

  fn to_emitted(&self) -> EmittedAsset {
    EmittedAsset {
      name: self.name.clone(),
      original_file_name: self.original_file_name.clone(),
      file_name: self.file_name.clone().map(ArcStr::from),
      source: self.source.clone().into(),
      ..Default::default()
    }
  }
}

/// Emits the configured assets from `build_start`. When `concurrent`, the emits
/// run on parallel threads, exercising the deduplication race the fix closes.
#[derive(Debug)]
struct EmitPlugin {
  emits: Vec<Emit>,
  concurrent: bool,
}

impl Plugin for EmitPlugin {
  fn name(&self) -> Cow<'static, str> {
    "emit".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::BuildStart
  }

  async fn build_start(
    &self,
    ctx: &PluginContext,
    _args: &rolldown_plugin::HookBuildStartArgs<'_>,
  ) -> rolldown_plugin::HookNoopReturn {
    if self.concurrent {
      std::thread::scope(|scope| {
        for emit in &self.emits {
          scope.spawn(move || {
            ctx.emit_file(emit.to_emitted(), None, None).expect("emit_file failed");
          });
        }
      });
    } else {
      for emit in &self.emits {
        ctx.emit_file(emit.to_emitted(), None, None)?;
      }
    }
    Ok(())
  }
}

/// Emits the configured assets from `build_start` and ignores emit errors, like a plugin that
/// catches the error `this.emitFile` throws. `failed` counts the ignored errors.
#[derive(Debug)]
struct EmitIgnoringErrorsPlugin {
  emits: Vec<Emit>,
  failed: Arc<AtomicUsize>,
}

impl Plugin for EmitIgnoringErrorsPlugin {
  fn name(&self) -> Cow<'static, str> {
    "emit-ignoring-errors".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::BuildStart
  }

  async fn build_start(
    &self,
    ctx: &PluginContext,
    _args: &rolldown_plugin::HookBuildStartArgs<'_>,
  ) -> rolldown_plugin::HookNoopReturn {
    for emit in &self.emits {
      if ctx.emit_file(emit.to_emitted(), None, None).is_err() {
        self.failed.fetch_add(1, Ordering::Relaxed);
      }
    }
    Ok(())
  }
}

/// Emits the configured assets from `render_chunk`, i.e. during the output phase,
/// exercising the first-emitted-wins path that keeps `get_file_name` stable for Vite.
#[derive(Debug)]
struct RenderChunkEmitPlugin {
  emits: Vec<Emit>,
}

impl Plugin for RenderChunkEmitPlugin {
  fn name(&self) -> Cow<'static, str> {
    "render-chunk-emit".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::RenderChunk
  }

  async fn render_chunk(
    &self,
    ctx: &PluginContext,
    _args: &HookRenderChunkArgs<'_>,
  ) -> HookRenderChunkReturn {
    for emit in &self.emits {
      ctx.emit_file(emit.to_emitted(), None, None)?;
    }
    Ok(None)
  }
}

/// Emits the configured assets from `build_end`, the last build-phase hook. It runs after the
/// module loader is torn down but is still the build phase, so dedup keeps shortest-name-wins.
#[derive(Debug)]
struct BuildEndEmitPlugin {
  emits: Vec<Emit>,
}

impl Plugin for BuildEndEmitPlugin {
  fn name(&self) -> Cow<'static, str> {
    "build-end-emit".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::BuildEnd
  }

  async fn build_end(
    &self,
    ctx: &PluginContext,
    _args: Option<&rolldown_plugin::HookBuildEndArgs<'_>>,
  ) -> rolldown_plugin::HookNoopReturn {
    for emit in &self.emits {
      ctx.emit_file(emit.to_emitted(), None, None)?;
    }
    Ok(())
  }
}

/// Emits `build_emits` from `build_start` (build phase) and `render_emits` from `render_chunk`
/// (output phase), to exercise cross-phase deduplication of same-source assets.
#[derive(Debug)]
struct CrossPhaseEmitPlugin {
  build_emits: Vec<Emit>,
  render_emits: Vec<Emit>,
}

impl Plugin for CrossPhaseEmitPlugin {
  fn name(&self) -> Cow<'static, str> {
    "cross-phase-emit".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::BuildStart | HookUsage::RenderChunk
  }

  async fn build_start(
    &self,
    ctx: &PluginContext,
    _args: &rolldown_plugin::HookBuildStartArgs<'_>,
  ) -> rolldown_plugin::HookNoopReturn {
    for emit in &self.build_emits {
      ctx.emit_file(emit.to_emitted(), None, None)?;
    }
    Ok(())
  }

  async fn render_chunk(
    &self,
    ctx: &PluginContext,
    _args: &HookRenderChunkArgs<'_>,
  ) -> HookRenderChunkReturn {
    for emit in &self.render_emits {
      ctx.emit_file(emit.to_emitted(), None, None)?;
    }
    Ok(None)
  }
}

/// Bundles a dummy entry with `plugin` and returns the emitted output assets.
async fn bundle(plugin: SharedPluginable) -> Vec<Arc<OutputAsset>> {
  bundle_with_asset_filenames(plugin, "assets/[name]-[hash][extname]").await
}

async fn bundle_with_asset_filenames(
  plugin: SharedPluginable,
  asset_filenames: &str,
) -> Vec<Arc<OutputAsset>> {
  bundle_with_options(plugin, asset_filenames, false).await
}

async fn bundle_in_dev_mode(
  plugin: SharedPluginable,
  asset_filenames: &str,
) -> Vec<Arc<OutputAsset>> {
  bundle_with_options(plugin, asset_filenames, true).await
}

async fn bundle_with_options(
  plugin: SharedPluginable,
  asset_filenames: &str,
  dev_mode: bool,
) -> Vec<Arc<OutputAsset>> {
  generate_outputs(plugin, asset_filenames, dev_mode)
    .await
    .into_iter()
    .filter_map(|output| match output {
      Output::Asset(asset) => Some(asset),
      Output::Chunk(_) => None,
    })
    .collect()
}

async fn generate_outputs(
  plugin: SharedPluginable,
  asset_filenames: &str,
  dev_mode: bool,
) -> Vec<Output> {
  let mut bundler = Bundler::with_plugins(
    BundlerOptions {
      input: Some(vec![InputItem {
        name: Some("entry".to_string()),
        import: "./entry.js".to_string(),
      }]),
      cwd: Some(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/function/asset_dedup_filename").into(),
      ),
      asset_filenames: Some(AssetFilenamesOutputOption::String(asset_filenames.into())),
      experimental: dev_mode.then(|| ExperimentalOptions {
        dev_mode: Some(DevModeOptions::default()),
        ..Default::default()
      }),
      ..Default::default()
    },
    vec![plugin],
  )
  .expect("failed to create bundler");

  bundler.generate().await.expect("build should succeed").assets
}

#[tokio::test(flavor = "multi_thread")]
async fn entry_avoids_explicit_asset_name_that_differs_only_in_case() {
  let plugin =
    Plugin::new_shared(EmitPlugin { emits: vec![Emit::explicit("ENTRY.js")], concurrent: false });
  let outputs = generate_outputs(plugin, "[name][extname]", false).await;
  assert!(outputs.iter().any(|o| matches!(o, Output::Asset(a) if a.filename == "ENTRY.js")));
  assert!(outputs.iter().any(|o| matches!(o, Output::Chunk(c) if c.filename == "entry2.js")));
}

async fn emit_assets(emits: Vec<Emit>) -> Vec<Arc<OutputAsset>> {
  bundle(Plugin::new_shared(EmitPlugin { emits, concurrent: false })).await
}

async fn emit_assets_concurrently(emits: Vec<Emit>) -> Vec<Arc<OutputAsset>> {
  bundle(Plugin::new_shared(EmitPlugin { emits, concurrent: true })).await
}

async fn emit_assets_in_render_chunk(emits: Vec<Emit>) -> Vec<Arc<OutputAsset>> {
  bundle(Plugin::new_shared(RenderChunkEmitPlugin { emits })).await
}

async fn emit_assets_in_build_end(emits: Vec<Emit>) -> Vec<Arc<OutputAsset>> {
  bundle(Plugin::new_shared(BuildEndEmitPlugin { emits })).await
}

/// The surviving file name must be deterministic across emission orders and is
/// the shortest name (ties broken lexicographically), matching Rollup: `z.txt`
/// wins over the longer, lexicographically-first `aaaa.txt`.
#[tokio::test(flavor = "multi_thread")]
async fn dedup_survivor_is_shortest_name_regardless_of_emission_order() {
  let forward = emit_assets(vec![Emit::dedup("aaaa.txt"), Emit::dedup("z.txt")]).await;
  let reversed = emit_assets(vec![Emit::dedup("z.txt"), Emit::dedup("aaaa.txt")]).await;

  assert_eq!(forward.len(), 1, "identical content deduplicates into one asset");
  assert_eq!(forward[0].filename, reversed[0].filename, "survivor must be order-independent");
  assert!(
    forward[0].filename.starts_with("assets/z-"),
    "shortest name must win, got: {}",
    forward[0].filename
  );
}

/// The shortest name wins even when it is not the lexicographically-first one.
#[tokio::test(flavor = "multi_thread")]
async fn dedup_survivor_prefers_shortest_over_lexicographic() {
  let a =
    emit_assets(vec![Emit::dedup("zz.txt"), Emit::dedup("m.txt"), Emit::dedup("aaa.txt")]).await;
  let b =
    emit_assets(vec![Emit::dedup("aaa.txt"), Emit::dedup("zz.txt"), Emit::dedup("m.txt")]).await;

  assert_eq!(a[0].filename, b[0].filename, "survivor must be order-independent");
  assert!(
    a[0].filename.starts_with("assets/m-"),
    "shortest name `m.txt` must beat lexicographically-first `aaa.txt`, got: {}",
    a[0].filename
  );
}

/// Every duplicate's `name` and `original_file_name` is collected onto the single
/// surviving asset, each sorted deterministically.
#[tokio::test(flavor = "multi_thread")]
async fn dedup_collects_names_and_original_file_names() {
  let assets = emit_assets(vec![
    Emit::dedup("b.txt").with_original("src/b.txt"),
    Emit::dedup("a.txt").with_original("src/a.txt"),
    Emit::dedup("cc.txt").with_original("src/cc.txt"),
  ])
  .await;

  assert_eq!(assets.len(), 1, "identical content deduplicates into one asset");
  let names: Vec<&str> = assets[0].names.iter().map(String::as_str).collect();
  let original: Vec<&str> = assets[0].original_file_names.iter().map(String::as_str).collect();
  assert_eq!(names, ["a.txt", "b.txt", "cc.txt"], "names sorted shortest-then-lexicographic");
  assert_eq!(original, ["src/a.txt", "src/b.txt", "src/cc.txt"], "original file names sorted");
  assert!(assets[0].filename.starts_with("assets/a-"), "filename derived from the winning name");
}

/// Assets with an explicit `file_name` are never deduplicated and keep their name
/// verbatim, even with identical content.
#[tokio::test(flavor = "multi_thread")]
async fn explicit_file_name_skips_deduplication() {
  let mut assets = emit_assets(vec![Emit::explicit("foo.txt"), Emit::explicit("bar.txt")]).await;

  assets.sort_by(|a, b| a.filename.cmp(&b.filename));
  let filenames: Vec<&str> = assets.iter().map(|asset| asset.filename.as_str()).collect();
  assert_eq!(
    filenames,
    ["bar.txt", "foo.txt"],
    "explicit file names bypass dedup and stay verbatim"
  );
}

/// Concurrent deduplication must not drop any duplicate's metadata: the emitter
/// inserts the asset while holding the source-hash shard lock, so a concurrent
/// duplicate always finds it. Every emitted name must survive.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_dedup_keeps_every_name() {
  const COUNT: usize = 32;
  let emits = (0..COUNT).map(|i| Emit::dedup(&format!("name{i:02}.txt"))).collect();
  let assets = emit_assets_concurrently(emits).await;

  assert_eq!(assets.len(), 1, "identical content deduplicates into one asset");
  assert_eq!(assets[0].names.len(), COUNT, "no concurrently-emitted name may be lost");
}

/// In the output phase a duplicate must not change the survivor filename, even a shorter one,
/// so a name already read via `get_file_name` and cached by a consumer (Vite) stays valid.
/// This is the vitejs/vite#22856 fix. Contrast with the build-phase shortest-wins tests above.
#[tokio::test(flavor = "multi_thread")]
async fn output_phase_keeps_first_emitted_name_not_shortest() {
  // Emit the longer name first, then a strictly shorter one, during renderChunk.
  let assets =
    emit_assets_in_render_chunk(vec![Emit::dedup("aaaa.txt"), Emit::dedup("z.txt")]).await;

  assert_eq!(assets.len(), 1, "identical content deduplicates into one asset");
  assert!(
    assets[0].filename.starts_with("assets/aaaa-"),
    "first emitted name must win in the output phase and never be mutated to the shorter one, got: {}",
    assets[0].filename
  );
  // Every duplicate's name is still collected on the survivor.
  let names: Vec<&str> = assets[0].names.iter().map(String::as_str).collect();
  assert_eq!(
    names,
    ["z.txt", "aaaa.txt"],
    "all names collected, sorted shortest-then-lexicographic"
  );
}

/// `buildEnd` is the last build-phase hook, so its emissions still get shortest-name dedup.
/// Emitting the shorter name second must still win, unlike the output-phase test above.
#[tokio::test(flavor = "multi_thread")]
async fn build_end_emissions_still_use_shortest_name() {
  let assets = emit_assets_in_build_end(vec![Emit::dedup("aaaa.txt"), Emit::dedup("z.txt")]).await;

  assert_eq!(assets.len(), 1, "identical content deduplicates into one asset");
  assert!(
    assets[0].filename.starts_with("assets/z-"),
    "buildEnd is still the build phase, so the shortest name must win, got: {}",
    assets[0].filename
  );
}

/// The real vitejs/vite#22856 shape: an asset emitted in the build phase, then a shorter
/// same-source duplicate in renderChunk. The build-phase name may already be cached by a
/// consumer, so the shorter output-phase name must not win or mutate the survivor.
#[tokio::test(flavor = "multi_thread")]
async fn build_then_output_phase_duplicate_keeps_build_name() {
  let assets = bundle(Plugin::new_shared(CrossPhaseEmitPlugin {
    build_emits: vec![Emit::dedup("aaaa.txt")],
    render_emits: vec![Emit::dedup("z.txt")],
  }))
  .await;

  assert_eq!(assets.len(), 1, "identical content deduplicates into one asset");
  assert!(
    assets[0].filename.starts_with("assets/aaaa-"),
    "the build-phase name must survive; a shorter output-phase duplicate must not mutate it, got: {}",
    assets[0].filename
  );
  let names: Vec<&str> = assets[0].names.iter().map(String::as_str).collect();
  assert_eq!(names, ["z.txt", "aaaa.txt"], "both names collected on the survivor");
}

/// rolldown#11395: with a template that has no `[name]`, re-picking the shorter name renders the
/// same filename. It must not collide with its own reservation and gain a `2` suffix, which made
/// the filename depend on which `load` hook emitted first.
#[tokio::test(flavor = "multi_thread")]
async fn repicked_name_without_name_placeholder_keeps_filename() {
  let emit = |emits| {
    bundle_with_asset_filenames(
      Plugin::new_shared(EmitPlugin { emits, concurrent: false }),
      "assets/[hash][extname]",
    )
  };
  let longer_first = emit(vec![Emit::dedup("long-name.svg"), Emit::dedup("a.svg")]).await;
  let shorter_first = emit(vec![Emit::dedup("a.svg"), Emit::dedup("long-name.svg")]).await;

  assert_eq!(longer_first.len(), 1, "identical content deduplicates into one asset");
  assert_eq!(
    longer_first[0].filename, shorter_first[0].filename,
    "filename must not depend on emission order"
  );
}

/// rolldown#11395: re-picking a different filename must release the abandoned one, so a later
/// asset with different content can take it without a suffix.
#[tokio::test(flavor = "multi_thread")]
async fn repicked_name_releases_abandoned_filename() {
  let mut assets = bundle_with_asset_filenames(
    Plugin::new_shared(EmitPlugin {
      emits: vec![
        Emit::dedup("long-name.svg"),
        Emit::dedup("a.svg"),
        Emit::distinct("long-name.svg", "other"),
      ],
      concurrent: false,
    }),
    "assets/[name][extname]",
  )
  .await;

  assets.sort_by(|a, b| a.filename.cmp(&b.filename));
  let filenames: Vec<&str> = assets.iter().map(|asset| asset.filename.as_str()).collect();
  assert_eq!(filenames, ["assets/a.svg", "assets/long-name.svg"]);
}

/// A re-pick whose shorter name fails to render must keep the current filename reserved, so a
/// later asset with that name and different content still gets a suffix.
#[tokio::test(flavor = "multi_thread")]
async fn failed_repick_keeps_current_filename_reserved() {
  let failed = Arc::new(AtomicUsize::new(0));
  let mut assets = bundle_with_asset_filenames(
    Plugin::new_shared(EmitIgnoringErrorsPlugin {
      failed: Arc::clone(&failed),
      emits: vec![
        Emit::dedup("long-name-asset.svg"),
        // Shorter, but it normalizes to `../a`, which the template rejects.
        Emit::dedup("x/../../a.svg"),
        Emit::distinct("long-name-asset.svg", "other"),
      ],
    }),
    "assets/[name][extname]",
  )
  .await;

  assert_eq!(failed.load(Ordering::Relaxed), 1, "only the re-pick to `x/../../a.svg` fails");
  assets.sort_by(|a, b| a.filename.cmp(&b.filename));
  let filenames: Vec<&str> = assets.iter().map(|asset| asset.filename.as_str()).collect();
  assert_eq!(filenames, ["assets/long-name-asset.svg", "assets/long-name-asset2.svg"]);
}

/// In the `transform` of `entry.js`, emits each of `emits` in order and reads its file name with
/// `get_file_name`, like Vite's bundled dev does for `new URL(..., import.meta.url)`.
/// `read_file_names` keeps every name it read.
#[derive(Debug)]
struct ReadNamesInTransformPlugin {
  emits: Vec<Emit>,
  read_file_names: Arc<Mutex<Vec<ArcStr>>>,
}

impl Plugin for ReadNamesInTransformPlugin {
  fn name(&self) -> Cow<'static, str> {
    "read-names-in-transform".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Transform
  }

  async fn transform(
    &self,
    ctx: SharedTransformPluginContext,
    args: &HookTransformArgs<'_>,
  ) -> HookTransformReturn {
    if !args.id.ends_with("entry.js") {
      return Ok(None);
    }
    for emit in &self.emits {
      let reference_id = ctx.emit_file(emit.to_emitted(), None, None)?;
      let file_name = ctx.get_file_name(&reference_id)?;
      self.read_file_names.lock().unwrap().push(file_name);
    }
    Ok(None)
  }
}

/// Emits and reads `emits` in dev mode. Returns each output file name with the names collected on
/// it, sorted, and the names the plugin read.
async fn emit_and_read_in_dev_mode(
  emits: Vec<Emit>,
  asset_filenames: &str,
) -> (Vec<(String, Vec<String>)>, Vec<ArcStr>) {
  let read_file_names = Arc::new(Mutex::new(Vec::new()));
  let assets = bundle_in_dev_mode(
    Plugin::new_shared(ReadNamesInTransformPlugin {
      emits,
      read_file_names: Arc::clone(&read_file_names),
    }),
    asset_filenames,
  )
  .await;
  let mut files: Vec<_> =
    assets.iter().map(|asset| (asset.filename.to_string(), asset.names.clone())).collect();
  files.sort_unstable();
  let read_file_names = read_file_names.lock().unwrap().clone();
  (files, read_file_names)
}

/// In dev mode a shorter same-content emit after a read gets a file of its own, so the name the
/// plugin read is still served.
#[tokio::test(flavor = "multi_thread")]
async fn dev_mode_keeps_a_read_name_served() {
  let (files, read_file_names) = emit_and_read_in_dev_mode(
    vec![Emit::dedup("long-name.css"), Emit::dedup("a.css")],
    "assets/[name]-[hash][extname]",
  )
  .await;

  for read in &read_file_names {
    assert!(
      files.iter().any(|(filename, _)| filename == read.as_str()),
      "the plugin read {read}, but the output has {files:?}"
    );
  }
  assert_eq!(read_file_names.len(), 2);
  assert!(read_file_names[0].starts_with("assets/long-name-"));
  assert!(read_file_names[1].starts_with("assets/a-"));
}

/// In dev mode each file name depends only on its own name and content, so both emit orders give
/// the same files and every read name is served.
#[tokio::test(flavor = "multi_thread")]
async fn dev_mode_files_do_not_depend_on_emit_order() {
  let template = "assets/[name][extname]";
  let (forward, forward_read) =
    emit_and_read_in_dev_mode(vec![Emit::dedup("long-name.css"), Emit::dedup("a.css")], template)
      .await;
  let (reversed, reversed_read) =
    emit_and_read_in_dev_mode(vec![Emit::dedup("a.css"), Emit::dedup("long-name.css")], template)
      .await;

  let expected = [
    ("assets/a.css".to_string(), vec!["a.css".to_string()]),
    ("assets/long-name.css".to_string(), vec!["long-name.css".to_string()]),
  ];
  assert_eq!(forward, expected);
  assert_eq!(reversed, expected);
  assert_eq!(forward_read, ["assets/long-name.css", "assets/a.css"]);
  assert_eq!(reversed_read, ["assets/a.css", "assets/long-name.css"]);
}

/// In dev mode emits with the same content and the same name share one file.
#[tokio::test(flavor = "multi_thread")]
async fn dev_mode_shares_a_file_for_the_same_content_and_name() {
  let (files, read_file_names) = emit_and_read_in_dev_mode(
    vec![Emit::dedup("a.css"), Emit::dedup("long-name.css"), Emit::dedup("a.css")],
    "assets/[name][extname]",
  )
  .await;

  assert_eq!(
    files,
    [
      ("assets/a.css".to_string(), vec!["a.css".to_string(), "a.css".to_string()]),
      ("assets/long-name.css".to_string(), vec!["long-name.css".to_string()]),
    ]
  );
  assert_eq!(read_file_names, ["assets/a.css", "assets/long-name.css", "assets/a.css"]);
}

/// In dev mode, same-content emits with different names share one file when the template has no
/// `[name]`, because they render the same file name.
#[tokio::test(flavor = "multi_thread")]
async fn dev_mode_shares_a_file_when_the_template_has_no_name() {
  let (files, read_file_names) = emit_and_read_in_dev_mode(
    vec![Emit::dedup("long-name.svg"), Emit::dedup("a.svg")],
    "assets/[hash][extname]",
  )
  .await;

  assert_eq!(files.len(), 1, "one file for one content: {files:?}");
  assert_eq!(read_file_names, [files[0].0.as_str(), files[0].0.as_str()]);
}

/// In dev mode, same-content names that differ only in letter case render two file names that
/// collide without case, so the later emit gets a suffix. Every name read is still served.
#[tokio::test(flavor = "multi_thread")]
async fn dev_mode_gives_a_suffix_to_a_name_that_differs_only_in_case() {
  let (files, read_file_names) = emit_and_read_in_dev_mode(
    vec![Emit::dedup("Logo.svg"), Emit::dedup("logo.svg")],
    "assets/[name]-[hash][extname]",
  )
  .await;

  assert_eq!(files.len(), 2, "{files:?}");
  assert!(read_file_names[0].starts_with("assets/Logo-"), "{read_file_names:?}");
  assert!(read_file_names[1].starts_with("assets/logo-"), "{read_file_names:?}");
  assert!(read_file_names[1].ends_with("2.svg"), "{read_file_names:?}");
  for read in &read_file_names {
    assert!(files.iter().any(|(filename, _)| filename == read.as_str()), "{files:?}");
  }
}
