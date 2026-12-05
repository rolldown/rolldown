use std::{
  borrow::Cow,
  sync::{Arc, Mutex},
};

use arcstr::ArcStr;
use rolldown::{Bundler, BundlerOptions, ExperimentalOptions, InputItem, PreserveEntrySignatures};
use rolldown_common::{EmittedChunk, ScanMode};
use rolldown_plugin::{
  HookGenerateBundleArgs, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookNoopReturn,
  HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn, HookTransformArgs,
  HookTransformReturn, HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
  SharedTransformPluginContext,
};

const ENTRY: &str = "virtual:entry";
const DEP: &str = "virtual:dep";
const EMITTED: &str = "virtual:emitted";

/// Serves `entry`. An entry that contains `EMIT` emits `virtual:emitted` in `transform`, and
/// `generateBundle` reads the file name of that chunk. `TWICE` emits it again under another name.
#[derive(Debug, Clone, Default)]
struct VirtualModules {
  entry: Arc<Mutex<&'static str>>,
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
    Ok(
      [ENTRY, DEP, EMITTED]
        .contains(&args.specifier)
        .then(|| HookResolveIdOutput::from_id(args.specifier)),
    )
  }

  async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    let code = match args.id {
      ENTRY => *self.entry.lock().unwrap(),
      DEP => "export const foo = 'foo'; export const bar = 'bar';",
      EMITTED => "export const unused = 'unused'; console.log('emitted');",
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
  let incremental = VirtualModules::default();
  *incremental.entry.lock().unwrap() = before;
  let mut bundler = create_bundler(&incremental);
  generate(&mut bundler, ScanMode::Full).await;
  *incremental.entry.lock().unwrap() = after;
  let partial_output = generate(&mut bundler, ScanMode::Partial(vec![ENTRY.into()])).await;

  let full = VirtualModules::default();
  *full.entry.lock().unwrap() = after;
  let mut full_bundler = create_bundler(&full);
  let full_output = generate(&mut full_bundler, ScanMode::Full).await;

  bundler.assert_scan_state_parity_with(&full_bundler);
  assert_eq!(partial_output, full_output);
  assert_eq!(
    *incremental.emitted_file_name.lock().unwrap(),
    *full.emitted_file_name.lock().unwrap()
  );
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
