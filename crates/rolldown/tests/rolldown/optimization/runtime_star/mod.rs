use std::{
  borrow::Cow,
  process::Command,
  sync::{Arc, Mutex},
};

use rolldown::{BundleOutput, Bundler, BundlerOptions, InputItem, OutputFormat, Platform};
use rolldown_common::{
  ExperimentalOptions, ImportAttributes, ModuleDefFormat, Output, ScanMode,
  side_effects::HookSideEffects,
};
use rolldown_plugin::{
  HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput,
  HookResolveIdReturn, HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
};
use rustc_hash::FxHashMap;

fn run_entry(output: &BundleOutput, format: OutputFormat) -> String {
  let code = output
    .assets
    .iter()
    .find_map(|asset| match asset {
      Output::Chunk(chunk) if chunk.is_entry => Some(&chunk.code),
      _ => None,
    })
    .unwrap();
  let input_type = match format {
    OutputFormat::Cjs => "--input-type=commonjs",
    _ => "--input-type=module",
  };
  let result = Command::new("node").args([input_type, "-e", code]).output().unwrap();
  assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
  String::from_utf8_lossy(&result.stdout).trim().to_string()
}

fn is_loaded(bundler: &Bundler, name: &str) -> bool {
  bundler.module_infos().iter().any(|module| module.key().ends_with(name))
}

/// A name that only a lookup on the namespace object can find needs the whole barrel. A name that
/// the barrel exports statically keeps the other records deferred.
#[tokio::test(flavor = "multi_thread")]
async fn lazy_barrel_runtime_star() {
  let sep = std::path::MAIN_SEPARATOR_STR;
  for (entry, expected, loads_other) in [
    ("external", sep, true),
    ("common", "common", true),
    ("cycle", sep, true),
    ("local", sep, true),
    ("nested", sep, true),
    ("constant", sep, true),
    ("opaque", sep, true),
    ("default", "undefined", true),
    ("common-first", "common", true),
    ("promoted", "promoted object", true),
    ("static", "leaf", false),
    ("static-first", "static", false),
    ("sibling", "static", false),
    ("unused", "leaf", false),
  ] {
    for format in [OutputFormat::Esm, OutputFormat::Cjs] {
      let mut bundler = Bundler::new(BundlerOptions {
        cwd: Some(
          concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rolldown/optimization/runtime_star").into(),
        ),
        input: Some(vec![InputItem { name: None, import: format!("./{entry}.js") }]),
        platform: Some(Platform::Node),
        format: Some(format),
        experimental: Some(ExperimentalOptions { lazy_barrel: Some(true), ..Default::default() }),
        ..Default::default()
      })
      .unwrap();
      let output =
        bundler.generate().await.unwrap_or_else(|err| panic!("{entry} {format:?}: {err:?}"));
      assert_eq!(is_loaded(&bundler, "other.js"), loads_other, "{entry} {format:?}");
      assert_eq!(run_entry(&output, format), expected, "{entry} {format:?}");
    }
  }
}

/// Serves `virtual:*` modules without side effects from a map that a test edits.
#[derive(Debug, Clone)]
struct VirtualModules(Arc<Mutex<FxHashMap<&'static str, &'static str>>>);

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
    Ok(args.specifier.starts_with("virtual:").then(|| HookResolveIdOutput {
      side_effects: Some(HookSideEffects::False),
      ..HookResolveIdOutput::from_id(args.specifier)
    }))
  }

  async fn load(&self, ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
    let (code, preloads) = {
      let modules = self.0.lock().unwrap();
      let Some(code) = modules.get(args.id) else { return Ok(None) };
      ((*code).into(), args.id == "virtual:entry" && modules.contains_key(PRELOADED))
    };
    if preloads {
      let format = ModuleDefFormat::Unknown;
      ctx.load(PRELOADED, ImportAttributes::default(), false, None, format, true, None).await?;
    }
    Ok(Some(HookLoadOutput { code, ..Default::default() }))
  }
}

/// Builds `modules`, then applies each edit with a partial scan of only the edited module. Checks
/// the output of each build, and whether it loaded `virtual:other`.
async fn assert_partial_scans(
  modules: &[(&'static str, &'static str)],
  first: (&str, bool),
  edits: &[(&'static str, &'static str, (&str, bool))],
) {
  let sources = Arc::new(Mutex::new(modules.iter().copied().collect::<FxHashMap<_, _>>()));
  let mut bundler = Bundler::with_plugins(
    BundlerOptions {
      input: Some(vec![InputItem { name: None, import: "virtual:entry".into() }]),
      platform: Some(Platform::Node),
      experimental: Some(ExperimentalOptions {
        lazy_barrel: Some(true),
        incremental_build: Some(true),
        ..Default::default()
      }),
      ..Default::default()
    },
    vec![Plugin::new_shared(VirtualModules(Arc::clone(&sources)))],
  )
  .unwrap();
  let output = bundler.incremental_generate(ScanMode::Full).await.unwrap();
  assert_eq!(
    (&*run_entry(&output, OutputFormat::Esm), is_loaded(&bundler, "virtual:other")),
    first
  );
  for &(id, code, expected) in edits {
    sources.lock().unwrap().insert(id, code);
    let changed = ScanMode::Partial(vec![id.into()]);
    let output = bundler.incremental_generate(changed).await.unwrap();
    let actual = run_entry(&output, OutputFormat::Esm);
    assert_eq!((&*actual, is_loaded(&bundler, "virtual:other")), expected, "{id}: {code}");
  }
}

const BARREL: &str = "export { other } from 'virtual:other'; export { x } from 'virtual:x'; \
                      export * from 'virtual:star';";
const MODULES: [(&str, &str); 5] = [
  ("virtual:entry", "import { sep } from 'virtual:barrel'; console.log(sep);"),
  ("virtual:barrel", BARREL),
  ("virtual:other", "export const other = 123;"),
  ("virtual:x", "export const x = 'x';"),
  ("virtual:star", "export const sep = 'static';"),
];
/// The plugin loads this module with `this.load`, but nothing imports it.
const PRELOADED: &str = "virtual:preloaded";
const RUNTIME_STAR: &str = "export * from 'node:path';";

/// The edit changes how the barrel resolves `sep`, but only the star target is read again. The
/// barrel itself comes from the last build.
#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_adds_runtime_star() {
  let sep = std::path::MAIN_SEPARATOR_STR;
  let edits = [("virtual:star", RUNTIME_STAR, (sep, true))];
  assert_partial_scans(&MODULES, ("static", false), &edits).await;
}

/// The barrel comes from the last build, where its star record was still deferred.
#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_resolves_deferred_runtime_star() {
  let mut modules = MODULES;
  modules[0].1 = "import { x } from 'virtual:barrel'; console.log(x);";
  modules[4].1 = RUNTIME_STAR;
  let edits = [(MODULES[0].0, MODULES[0].1, (std::path::MAIN_SEPARATOR_STR, true))];
  assert_partial_scans(&modules, ("x", false), &edits).await;
}

/// The loader still has the request for `sep`, but no import reads it any more.
#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_ignores_removed_import() {
  let edits = [
    ("virtual:entry", "import { x } from 'virtual:barrel'; console.log(x);", ("x", false)),
    ("virtual:star", RUNTIME_STAR, ("x", false)),
  ];
  assert_partial_scans(&MODULES, ("static", false), &edits).await;
}

/// As above, but the request came through a re-export that stays in the graph.
#[tokio::test(flavor = "multi_thread")]
async fn partial_scan_ignores_removed_import_of_reexport() {
  let mut modules = MODULES.to_vec();
  modules[0].1 = "import { sep } from 'virtual:outer'; console.log(sep);";
  modules.push((
    "virtual:outer",
    "export { x } from 'virtual:x'; export { sep } from 'virtual:barrel';",
  ));
  let edits = [
    ("virtual:entry", "import { x } from 'virtual:outer'; console.log(x);", ("x", false)),
    ("virtual:star", RUNTIME_STAR, ("x", false)),
  ];
  assert_partial_scans(&modules, ("static", false), &edits).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn preloaded_module_is_not_an_entry() {
  let mut modules = MODULES.to_vec();
  modules[0].1 = "console.log('entry');";
  modules[4].1 = RUNTIME_STAR;
  modules.push((PRELOADED, MODULES[0].1));
  assert_partial_scans(&modules, ("entry", false), &[]).await;
}
