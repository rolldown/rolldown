use std::{
  borrow::Cow,
  sync::{Arc, Mutex},
};

use arcstr::ArcStr;
use rolldown::{Bundler, BundlerOptions, ExperimentalOptions, InputItem, PreserveEntrySignatures};
use rolldown_common::{EmittedChunk, ScanMode, side_effects::HookSideEffects};
use rolldown_plugin::{
  HookGenerateBundleArgs, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookNoopReturn,
  HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn, HookTransformArgs,
  HookTransformReturn, HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
  SharedTransformPluginContext,
};

const ENTRY: &str = "virtual:entry";
const DEP: &str = "virtual:dep";
const EMITTED: &str = "virtual:emitted";
const ORPHAN: &str = "virtual:orphan";
const LAZY: &str = "virtual:lazy";
const THENABLE: &str = "virtual:thenable";

/// Serves `entry` and `orphan`. An entry that contains `EMIT` emits `virtual:emitted` in
/// `transform`, and `generateBundle` reads the file name of that chunk. `TWICE` emits it again
/// under another name.
#[derive(Debug, Clone, Default)]
struct VirtualModules {
  entry: Arc<Mutex<&'static str>>,
  orphan: Arc<Mutex<&'static str>>,
  reference_id: Arc<Mutex<Option<ArcStr>>>,
  emitted_file_name: Arc<Mutex<Option<Result<ArcStr, String>>>>,
}

impl Plugin for VirtualModules {
  fn name(&self) -> Cow<'static, str> {
    "virtual-modules".into()
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::ResolveId | HookUsage::Load | HookUsage::Transform | HookUsage::GenerateBundle
  }

  async fn resolve_id(
    &self,
    _ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
  ) -> HookResolveIdReturn {
    Ok([ENTRY, DEP, EMITTED, ORPHAN, LAZY, THENABLE].contains(&args.specifier).then(|| {
      HookResolveIdOutput {
        side_effects: (args.specifier == THENABLE).then_some(HookSideEffects::False),
        ..HookResolveIdOutput::from_id(args.specifier)
      }
    }))
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    let code = match args.id {
      ENTRY => *self.entry.lock().unwrap(),
      DEP => "export const foo = 'foo'; export function bar() { return this; }",
      EMITTED => "export const unused = 'unused'; console.log('emitted');",
      ORPHAN => *self.orphan.lock().unwrap(),
      LAZY => "import('virtual:dep').then((m) => console.log(m.bar));",
      THENABLE => "export function then(resolve) { resolve(); }",
      _ => return Ok(None),
    };
    Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }))
  }

  async fn transform(
    &self,
    ctx: SharedTransformPluginContext,
    args: &HookTransformArgs<'_>,
  ) -> HookTransformReturn {
    if args.id == ENTRY && args.code.contains("EMIT") {
      let reference_id = ctx.emit_chunk(EmittedChunk {
        id: EMITTED.to_string(),
        preserve_entry_signatures: Some(PreserveEntrySignatures::False),
        ..Default::default()
      })?;
      *self.reference_id.lock().unwrap() = Some(reference_id);
      if args.code.contains("TWICE") {
        ctx.emit_chunk(EmittedChunk {
          id: EMITTED.to_string(),
          name: Some("second".into()),
          ..Default::default()
        })?;
      }
    }
    Ok(None)
  }

  async fn generate_bundle(
    &self,
    ctx: &PluginContext,
    _args: &mut HookGenerateBundleArgs<'_>,
  ) -> HookNoopReturn {
    if let Some(reference_id) = self.reference_id.lock().unwrap().as_deref() {
      *self.emitted_file_name.lock().unwrap() =
        Some(ctx.get_file_name(reference_id).map_err(|err| err.to_string()));
    }
    Ok(())
  }
}

impl VirtualModules {
  fn set_sources(&self, (entry, orphan): (&'static str, &'static str)) {
    *self.entry.lock().unwrap() = entry;
    *self.orphan.lock().unwrap() = orphan;
  }
}

fn create_bundler(plugin: &VirtualModules) -> Bundler {
  Bundler::with_plugins(
    BundlerOptions {
      input: Some(vec![InputItem { name: None, import: ENTRY.to_string() }]),
      experimental: Some(ExperimentalOptions {
        incremental_build: Some(true),
        ..Default::default()
      }),
      ..Default::default()
    },
    vec![Plugin::new_shared(plugin.clone())],
  )
  .unwrap()
}

async fn generate(bundler: &mut Bundler, scan_mode: ScanMode<ArcStr>) -> Vec<(String, String)> {
  let output = bundler.incremental_generate(scan_mode).await.unwrap();
  let mut files = output
    .assets
    .iter()
    .map(|asset| {
      let content = String::from_utf8_lossy(asset.content_as_bytes()).into_owned();
      (asset.filename().to_string(), content)
    })
    .collect::<Vec<_>>();
  files.sort();
  files
}

/// Edits the entry from `before` to `after`, rebuilds it with a partial scan, and checks the
/// output against a full build of `after`.
async fn assert_partial_scan_matches_full_build(before: &'static str, after: &'static str) {
  assert_partial_scans_match_full_builds(&[(before, ""), (after, "")]).await;
}

/// Builds the first `(entry, orphan)` sources, then each next one with a partial scan of the
/// changed modules, and checks every partial scan against a full build of the same sources.
async fn assert_partial_scans_match_full_builds(steps: &[(&'static str, &'static str)]) {
  let incremental = VirtualModules::default();
  incremental.set_sources(steps[0]);
  let mut bundler = create_bundler(&incremental);
  generate(&mut bundler, ScanMode::Full).await;

  for window in steps.windows(2) {
    let &[before, after] = window else { unreachable!() };
    let mut changed = vec![];
    if before.0 != after.0 {
      changed.push(ENTRY.into());
    }
    if before.1 != after.1 {
      changed.push(ORPHAN.into());
    }
    incremental.set_sources(after);
    let partial_output = generate(&mut bundler, ScanMode::Partial(changed)).await;

    let full = VirtualModules::default();
    full.set_sources(after);
    let mut full_bundler = create_bundler(&full);
    let full_output = generate(&mut full_bundler, ScanMode::Full).await;

    bundler.assert_scan_state_parity_with(&full_bundler);
    assert_eq!(partial_output, full_output);
    assert_eq!(
      *incremental.emitted_file_name.lock().unwrap(),
      *full.emitted_file_name.lock().unwrap()
    );
  }
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_replaces_shared_dependency_importers() {
  assert_partial_scans_match_full_builds(&[
    ("import 'virtual:orphan'; import 'virtual:dep';", "import 'virtual:dep';"),
    ("import 'virtual:orphan'; import('virtual:dep');", "console.log('orphan');"),
    ("import 'virtual:orphan'; import 'virtual:dep';", "import 'virtual:dep';"),
  ])
  .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_updates_dynamic_import_usage() {
  assert_partial_scan_matches_full_build(
    "import('virtual:dep').then((m) => console.log(m.foo));",
    "import('virtual:dep').then((m) => console.log(m.bar));",
  )
  .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_keeps_chunks_emitted_in_transform() {
  assert_partial_scan_matches_full_build("console.log('entry');", "console.log('EMIT');").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_keeps_each_emitted_entry() {
  assert_partial_scan_matches_full_build("console.log('entry');", "console.log('EMIT TWICE');")
    .await;
}

/// The entry drops its import of the orphan, a rescan makes the orphan use `bar` of
/// `virtual:dep`, and the entry then imports the orphan again without a rescan of it.
async fn assert_usage_counts_only_while_reachable(orphan: &'static str) {
  let reads_foo = "import('virtual:dep').then((m) => console.log(m.foo));";
  let imports_orphan =
    "import 'virtual:orphan'; import('virtual:dep').then((m) => console.log(m.foo));";
  assert_partial_scans_match_full_builds(&[
    (imports_orphan, "console.log('orphan');"),
    (reads_foo, orphan),
    (imports_orphan, orphan),
  ])
  .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_ignores_dynamic_import_reads_of_orphans() {
  assert_usage_counts_only_while_reachable(
    "import('virtual:dep').then((m) => console.log(m.bar));",
  )
  .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_ignores_dynamic_import_calls_of_orphans() {
  assert_usage_counts_only_while_reachable("import('virtual:dep').then((m) => m.bar());").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_ignores_modules_reachable_only_from_orphans() {
  assert_usage_counts_only_while_reachable("import('virtual:lazy');").await;
}

/// A full build drops the entry's unused `import()` of a side-effect-free module that exports
/// `then`.
#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_ignores_thenable_imports_of_orphans() {
  let imports_orphan = "import 'virtual:orphan'; import('virtual:thenable');";
  let orphan = "import('virtual:thenable').then(console.log);";
  assert_partial_scans_match_full_builds(&[
    (imports_orphan, "console.log('orphan');"),
    ("import('virtual:thenable');", orphan),
    (imports_orphan, orphan),
  ])
  .await;
}
