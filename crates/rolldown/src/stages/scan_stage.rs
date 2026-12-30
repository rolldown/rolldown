use std::{sync::Arc, thread};

use arcstr::ArcStr;
use dashmap::DashMap;
use oxc::span::Span;
use oxc_index::IndexVec;
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use rolldown_common::SourceMapGenMsg;
use rolldown_common::{
  EntryPoint, FileEmitter, FlatOptions, HybridIndexVec, Module, ModuleId, ModuleIdx,
  ModuleLoaderMsg, ModuleTable, PreserveEntrySignatures, ResolvedId, RuntimeModuleBrief, ScanMode,
  StmtInfos, SymbolRefDb, WatchPath, side_effects::HookSideEffects,
};
use rolldown_ecmascript::EcmaAst;
use rolldown_error::{BuildDiagnostic, BuildResult};
use rolldown_fs::FileSystem;
use rolldown_plugin::{PluginDriver, SharedPluginDriver};
use rolldown_utils::indexmap::FxIndexSet;
use rustc_hash::{FxHashMap, FxHashSet};
use sugar_path::SugarPath;

use crate::{
  SharedOptions, SharedResolver,
  module_loader::{
    ModuleLoader,
    module_loader::{ModuleLoaderOutput, VisitState},
  },
  persistent_cache::SharedPersistentScanCache,
  type_alias::{IndexEcmaAst, IndexStmtInfos},
  types::scan_stage_cache::ScanStageCache,
};

type SourcemapChannel =
  (Option<std::sync::mpsc::Sender<SourceMapGenMsg>>, Option<thread::JoinHandle<()>>);

/// Gives `FileEmitter::emit_chunk` the sender of a scan's loader while the scan runs. Dropping it
/// clears the sender, also when `buildStart` or the fetch fails, panics or is cancelled.
struct FileEmitterSender<'a>(&'a FileEmitter);

impl<'a> FileEmitterSender<'a> {
  fn set(
    file_emitter: &'a FileEmitter,
    tx: futures::channel::mpsc::UnboundedSender<ModuleLoaderMsg>,
  ) -> anyhow::Result<Self> {
    file_emitter.set_context_load_modules_tx(Some(tx))?;
    Ok(Self(file_emitter))
  }
}

impl Drop for FileEmitterSender<'_> {
  fn drop(&mut self) {
    // It fails only when a panic poisoned the lock, and then `emit_chunk` cannot read it either.
    let _ = self.0.set_context_load_modules_tx(None);
  }
}

pub struct ScanStage<Fs: FileSystem + Clone + 'static> {
  options: SharedOptions,
  plugin_driver: SharedPluginDriver,
  fs: Fs,
  resolver: SharedResolver<Fs>,
  persistent_cache: Option<SharedPersistentScanCache>,
}

#[derive(Debug)]
pub struct NormalizedScanStageOutput {
  pub module_table: ModuleTable,
  pub index_ecma_ast: IndexEcmaAst,
  /// Per-module `StmtInfos` side table, parallel to `module_table.modules`.
  /// External modules get an empty `StmtInfos::new()` placeholder. Routed
  /// directly into `LinkStage.stmt_infos` instead of living on `EcmaView`.
  pub stmt_infos: IndexStmtInfos,
  pub entry_points: Vec<EntryPoint>,
  pub symbol_ref_db: SymbolRefDb,
  pub runtime: RuntimeModuleBrief,
  pub warnings: Vec<BuildDiagnostic>,
  pub overrode_preserve_entry_signature_map: FxHashMap<ModuleIdx, PreserveEntrySignatures>,
  /// Modules with static deferred requests lowered by an async-order fallback. Chunking
  /// checks whether their independent async dependencies can start in the eager layout.
  pub async_fallback_importers: Vec<ModuleIdx>,
  pub entry_point_to_reference_ids: FxHashMap<EntryPoint, Vec<ArcStr>>,
  pub flat_options: FlatOptions,
  pub user_defined_entry_modules: FxHashSet<ModuleIdx>,
  pub tla_module_count: usize,
  pub tla_keyword_span_map: FxHashMap<ModuleIdx, Span>,
}

impl NormalizedScanStageOutput {
  /// Make a snapshot of the current ScanStage, skipping clone some fields that is immutable in
  /// following stage
  pub fn make_copy(&self) -> Self {
    Self {
      module_table: self.module_table.clone(),
      index_ecma_ast: {
        let iter = self.index_ecma_ast.raw.par_iter();

        let index_ecma_ast = iter
          .map(|ast| ast.as_ref().map(rolldown_ecmascript::EcmaAst::clone_with_another_arena))
          .collect::<Vec<_>>();
        IndexVec::from_vec(index_ecma_ast)
      },
      stmt_infos: self.stmt_infos.clone(),
      entry_points: self.entry_points.clone(),
      symbol_ref_db: self.symbol_ref_db.clone_without_scoping(),
      runtime: self.runtime.clone(),
      warnings: vec![],
      overrode_preserve_entry_signature_map: self.overrode_preserve_entry_signature_map.clone(),
      async_fallback_importers: self.async_fallback_importers.clone(),
      entry_point_to_reference_ids: self.entry_point_to_reference_ids.clone(),
      flat_options: self.flat_options,
      user_defined_entry_modules: self.user_defined_entry_modules.clone(),
      tla_module_count: self.tla_module_count,
      tla_keyword_span_map: self.tla_keyword_span_map.clone(),
    }
  }
}

impl TryFrom<ScanStageOutput> for NormalizedScanStageOutput {
  type Error = &'static str;

  fn try_from(value: ScanStageOutput) -> Result<Self, Self::Error> {
    let module_table = match value.module_table {
      HybridIndexVec::IndexVec(modules) => ModuleTable { modules },
      HybridIndexVec::Map(_) => return Err("module_table must be normalized to IndexVec first"),
    };

    let index_ecma_ast = match value.index_ecma_ast {
      HybridIndexVec::IndexVec(ast) => ast,
      HybridIndexVec::Map(_) => return Err("index_ecma_ast must be normalized to IndexVec first"),
    };

    let stmt_infos = match value.stmt_infos {
      HybridIndexVec::IndexVec(stmt_infos) => stmt_infos,
      HybridIndexVec::Map(_) => return Err("stmt_infos must be normalized to IndexVec first"),
    };

    Ok(Self {
      module_table,
      index_ecma_ast,
      stmt_infos,
      entry_points: value.entry_points,
      symbol_ref_db: value.symbol_ref_db,
      runtime: value.runtime,
      warnings: value.warnings,
      overrode_preserve_entry_signature_map: value.overrode_preserve_entry_signature_map,
      async_fallback_importers: Vec::new(),
      entry_point_to_reference_ids: value.entry_point_to_reference_ids,
      flat_options: value.flat_options,
      user_defined_entry_modules: value.user_defined_entry_modules,
      tla_module_count: value.tla_module_count,
      tla_keyword_span_map: value.tla_keyword_span_map,
    })
  }
}

#[derive(Debug)]
pub struct ScanStageOutput {
  pub module_table: HybridIndexVec<ModuleIdx, Module>,
  pub index_ecma_ast: HybridIndexVec<ModuleIdx, Option<EcmaAst>>,
  pub stmt_infos: HybridIndexVec<ModuleIdx, StmtInfos>,
  pub entry_points: Vec<EntryPoint>,
  pub symbol_ref_db: SymbolRefDb,
  pub runtime: RuntimeModuleBrief,
  pub warnings: Vec<BuildDiagnostic>,
  pub overrode_preserve_entry_signature_map: FxHashMap<ModuleIdx, PreserveEntrySignatures>,
  pub entry_point_to_reference_ids: FxHashMap<EntryPoint, Vec<ArcStr>>,
  pub flat_options: FlatOptions,
  pub user_defined_entry_modules: FxHashSet<ModuleIdx>,
  pub tla_module_count: usize,
  pub tla_keyword_span_map: FxHashMap<ModuleIdx, Span>,
}

impl<Fs: FileSystem + Clone + 'static> ScanStage<Fs> {
  pub fn new(
    options: SharedOptions,
    plugin_driver: SharedPluginDriver,
    fs: Fs,
    resolver: SharedResolver<Fs>,
    persistent_cache: Option<SharedPersistentScanCache>,
  ) -> Self {
    Self { options, plugin_driver, fs, resolver, persistent_cache }
  }

  #[tracing::instrument(target = "devtool", level = "debug", skip_all)]
  pub async fn scan(
    &self,
    mode: ScanMode<ArcStr>,
    cache: &mut ScanStageCache,
    scan_warnings_mode: crate::ScanWarningsMode,
    failed_scan_warnings: &mut Vec<BuildDiagnostic>,
  ) -> BuildResult<ScanStageOutput> {
    let fetch_mode = match mode {
      ScanMode::Full => ScanMode::Full,
      ScanMode::Partial(changed_ids) => {
        let resolved_ids = changed_resolved_ids(&changed_ids, cache, &self.plugin_driver);
        if let Err(err) = self.reset_changed_modules(&resolved_ids, &cache.pending_rescans).await {
          // `fetch_modules` has not taken the changed modules yet. Queue them for the next scan,
          // as a failed fetch does (`ModuleLoader::revert_partial_scan`).
          for resolved_id in resolved_ids {
            if cache.pending_rescans.iter().all(|queued| queued.id != resolved_id.id) {
              cache.pending_rescans.push(resolved_id);
            }
          }
          return Err(err);
        }
        ScanMode::Partial(resolved_ids)
      }
    };
    let (tx_clone, handler) = self.create_sourcemap_channel();

    let cache_session = match &self.persistent_cache {
      Some(persistent_cache) => {
        Some(persistent_cache.start_scan(&self.fs, fetch_mode.is_full(), &self.options).await)
      }
      None => None,
    };

    let mut module_loader = ModuleLoader::new(
      self.fs.clone(),
      Arc::clone(&self.options),
      Arc::clone(&self.resolver),
      Arc::clone(&self.plugin_driver),
      cache,
      fetch_mode.is_full(),
      tx_clone,
      cache_session.clone(),
    )?;
    module_loader.set_scan_warnings_mode(scan_warnings_mode);

    // For `pluginContext.emitFile` with `type: chunk`, support it at buildStart hook.
    let _file_emitter_sender = FileEmitterSender::set(
      &self.plugin_driver.file_emitter,
      module_loader.shared_context.tx.clone(),
    )?;

    self.plugin_driver.build_start(&self.options).await?;

    let fetch_result = module_loader.fetch_modules(fetch_mode).await;
    // The results saved by modules that finished are valid also when the scan failed.
    if let Some(cache_session) = &cache_session {
      cache_session.finish(&self.fs).await;
    }
    failed_scan_warnings.append(&mut module_loader.take_failed_scan_warnings());
    let module_loader_output = fetch_result?;

    if let Some(handler) = handler {
      // The maps already sit in each module's sourcemap chain, in plugin
      // order. Joining only makes sure they are all generated.
      handler.join().expect("SourceMapGen: sourcemap worker thread panicked");
    }

    Ok(module_loader_output.into())
  }

  /// Resets the changed modules to the module options of the resolution that created them, before
  /// `buildStart` runs. `getModuleInfo` in `buildStart` then shows these start values, not the
  /// ones that the last fetch set, such as in the HMR stage of the same change. `fetch_modules`
  /// resets them again after `buildStart`.
  /// See internal-docs/module-meta-and-side-effects/design.md.
  async fn reset_changed_modules(
    &self,
    changed: &[ResolvedId],
    pending_rescans: &[ResolvedId],
  ) -> BuildResult<()> {
    let resolved_ids = || changed.iter().chain(pending_rescans);
    if resolved_ids().next().is_none() {
      return Ok(());
    }
    if let Some(reset_js_module_options) = &self.options.reset_js_module_options {
      let module_ids = resolved_ids().map(|resolved_id| resolved_id.id.to_string());
      reset_js_module_options.call(Some(module_ids.collect())).await?;
    }
    for resolved_id in resolved_ids() {
      self.plugin_driver.module_side_effects_overrides.remove(resolved_id.id.as_str());
      self.plugin_driver.set_module_info_side_effects(
        &resolved_id.id,
        resolved_id.side_effects.map(HookSideEffects::declared),
      );
    }
    Ok(())
  }

  fn create_sourcemap_channel(&self) -> SourcemapChannel {
    // Gated on the target, not the scheduler flavor: the drainer is an OS
    // thread, so it cannot starve the executor that feeds it, even on
    // `CurrentThread`. Both wasm builds generate maps inline; see
    // `can_spawn_os_threads` for why the threaded one does too.
    if !rolldown_utils::futures::can_spawn_os_threads() {
      return (None, None);
    }

    if self.options.is_sourcemap_enabled() {
      let (tx, rx) = std::sync::mpsc::channel::<SourceMapGenMsg>();
      // Dedicated OS thread, never a runtime `spawn_blocking`: a drainer that
      // took this consumer inline would block in `rx.recv()` forever, leaving
      // the module tasks that feed the channel unpolled -> deadlock.
      let handler = thread::spawn(move || {
        while let Ok(msg) = rx.recv() {
          match msg {
            SourceMapGenMsg::MagicString(pending) => {
              // Generates the map now, off the JS thread, so it's ready at render time.
              pending.get();
            }
            SourceMapGenMsg::Terminate => {
              break;
            }
          }
        }
      });
      (Some(tx), Some(handler))
    } else {
      (None, None)
    }
  }
}

/// Returns every `ModuleIdx` whose `transform_dependencies` contain a non-empty ancestor of any
/// path in `changed_ids`, in deterministic `(stable_id, idx)` order.
pub fn transform_dependency_owners(
  changed_ids: &[ArcStr],
  transform_dependencies: &DashMap<ModuleIdx, FxHashSet<WatchPath>>,
  snapshot: &NormalizedScanStageOutput,
) -> Vec<ModuleIdx> {
  if changed_ids.is_empty() || transform_dependencies.is_empty() {
    return Vec::new();
  }
  let mut changed_paths = FxHashSet::default();
  for changed_id in changed_ids {
    let path = std::path::Path::new(changed_id.as_str());
    changed_paths.extend(path.ancestors().filter(|p| !p.as_os_str().is_empty()));
  }
  if changed_paths.is_empty() {
    return Vec::new();
  }
  let mut owners = transform_dependencies
    .iter()
    .filter(|entry| entry.value().iter().any(|dep| changed_paths.contains(dep.as_path())))
    .filter_map(|entry| {
      let idx = *entry.key();
      snapshot.module_table.modules.get(idx).map(|module| (idx, module.stable_id()))
    })
    .collect::<Vec<_>>();
  // The order of the concurrent map must not decide the order of the hooks.
  owners.sort_unstable_by_key(|&(idx, stable_id)| (stable_id, idx));
  owners.into_iter().map(|(idx, _)| idx).collect()
}

/// The resolutions that created the changed modules. A partial scan fetches each changed module
/// again from the resolution that created it, as an HMR update does, so no `resolveId` hook runs
/// again. A `resolveId` hook gets a specifier, not a resolved id, so calling it with the id of the
/// module can resolve to another module, for example for a virtual module. A changed file can
/// also be a transform dependency of other modules, such as an input sourcemap, whether or not
/// it is itself a module in the graph.
///
/// A changed external module is not fetched, because it has no hooks to run. It is marked as
/// invalidated, so the first resolution of its id in this scan sets its kind again: a changed
/// file that was external can become a normal module.
///
/// A deleted module is not fetched either, as in an HMR update. Its importers are fetched in its
/// place, so one that still imports the deleted file reports the missing file, also when a
/// `hotUpdate` hook kept the HMR stage from fetching them.
fn changed_resolved_ids(
  changed_ids: &[ArcStr],
  cache: &mut ScanStageCache,
  plugin_driver: &PluginDriver,
) -> Vec<ResolvedId> {
  let Some(snapshot) = cache.snapshot() else {
    return Vec::new();
  };
  let mut resolved_ids = Vec::with_capacity(changed_ids.len());
  let mut external_ids = Vec::new();
  let mut deleted_modules = FxHashSet::default();
  let mut importers_of_deleted = Vec::new();
  let mut changed_modules = FxIndexSet::default();
  for changed_id in changed_ids {
    // The dev engine passes file paths for edits, and module ids for lazy compilation.
    let module_id = ModuleId::new(changed_id.as_str());
    let idx = match cache.module_id_to_idx.get(&module_id) {
      Some(state) => state.idx(),
      None => {
        let path = std::path::Path::new(changed_id.as_str());
        let Some(&idx) = cache.module_idx_by_abs_path.get(&*path.to_slash()) else {
          continue;
        };
        idx
      }
    };
    changed_modules.insert(idx);
  }
  changed_modules.extend(transform_dependency_owners(
    changed_ids,
    &plugin_driver.transform_dependencies,
    snapshot,
  ));
  for idx in changed_modules {
    match snapshot.module_table.modules.get(idx) {
      Some(Module::Normal(module)) if cache.is_deleted_module(&module.id) => {
        cache.add_live_importers_of_deleted(idx, &mut deleted_modules, &mut importers_of_deleted);
      }
      Some(Module::Normal(module)) => resolved_ids.push(module.originative_resolved_id.clone()),
      Some(Module::External(module)) => external_ids.push((module.id.clone(), idx)),
      None => {}
    }
  }
  resolved_ids.extend(importers_of_deleted.into_iter().filter_map(|idx| {
    snapshot.module_table.modules.get(idx)?.as_normal().map(|m| m.originative_resolved_id.clone())
  }));
  for (module_id, idx) in external_ids {
    cache.module_id_to_idx.insert(module_id, VisitState::Invalidate(idx));
  }
  resolved_ids
}

impl From<ModuleLoaderOutput> for ScanStageOutput {
  fn from(module_loader_output: ModuleLoaderOutput) -> Self {
    let ModuleLoaderOutput {
      module_table,
      entry_points,
      symbol_ref_db,
      runtime,
      warnings,
      index_ecma_ast,
      stmt_infos,
      new_added_modules_from_partial_scan: _,
      overrode_preserve_entry_signature_map,
      entry_point_to_reference_ids,
      flat_options,
      user_defined_entry_modules,
      tla_module_count,
      tla_keyword_span_map,
    } = module_loader_output;
    ScanStageOutput {
      module_table,
      index_ecma_ast,
      stmt_infos,
      entry_points,
      symbol_ref_db,
      runtime,
      warnings,
      overrode_preserve_entry_signature_map,
      entry_point_to_reference_ids,
      flat_options,
      user_defined_entry_modules,
      tla_module_count,
      tla_keyword_span_map,
    }
  }
}

#[cfg(test)]
mod tests {
  use std::{borrow::Cow, sync::Arc};

  use rolldown_common::{BundleMode, BundlerOptions, EmittedChunk, InputItem, ScanMode};
  use rolldown_plugin::{HookBuildStartArgs, HookNoopReturn, HookUsage, Plugin, PluginContext};

  use crate::{BundleFactory, BundleFactoryOptions, ScanWarningsMode};

  use super::ScanStage;

  #[derive(Debug)]
  struct FailingBuildStartPlugin;

  impl Plugin for FailingBuildStartPlugin {
    fn name(&self) -> Cow<'static, str> {
      Cow::Borrowed("failing-build-start")
    }

    async fn build_start(
      &self,
      _ctx: &PluginContext,
      _args: &HookBuildStartArgs<'_>,
    ) -> HookNoopReturn {
      Err(anyhow::anyhow!("build_start failed"))
    }

    fn register_hook_usage(&self) -> HookUsage {
      HookUsage::BuildStart
    }
  }

  fn assert_file_emitter_sender_cleared(file_emitter: &rolldown_common::FileEmitter) {
    let err = file_emitter
      .emit_chunk(Arc::new(EmittedChunk { id: "worker.js".to_string(), ..Default::default() }))
      .expect_err("emit_chunk must fail after scan exits");
    let message = format!("{err:#}");
    assert!(message.contains("only work at"), "expected cleared sender error, got: {message}");
    assert!(
      !message.contains("module loader shut down"),
      "stale sender leaked after failed scan: {message}"
    );
  }

  #[tokio::test]
  async fn clears_file_emitter_sender_when_fetch_fails() {
    let mut factory = BundleFactory::new(BundleFactoryOptions {
      bundler_options: BundlerOptions {
        input: Some(vec![InputItem {
          import: "./non-existent-scan-stage-entry.js".to_string(),
          ..Default::default()
        }]),
        ..Default::default()
      },
      disable_tracing_setup: true,
      ..Default::default()
    })
    .expect("create bundle factory");
    let mut bundle = factory.create_bundle(BundleMode::FullBuild, None).expect("create bundle");

    let result = ScanStage::new(
      Arc::clone(&bundle.options),
      Arc::clone(&bundle.plugin_driver),
      bundle.fs.clone(),
      Arc::clone(&bundle.resolver),
      bundle.persistent_cache.clone(),
    )
    .scan(ScanMode::Full, &mut bundle.cache, ScanWarningsMode::Keep, &mut vec![])
    .await;
    assert!(result.is_err(), "scan must fail for missing entry");

    assert_file_emitter_sender_cleared(&bundle.file_emitter);
  }

  #[tokio::test]
  async fn clears_file_emitter_sender_when_build_start_fails() {
    let mut factory = BundleFactory::new(BundleFactoryOptions {
      bundler_options: BundlerOptions::default(),
      plugins: vec![FailingBuildStartPlugin::new_shared(FailingBuildStartPlugin)],
      disable_tracing_setup: true,
      ..Default::default()
    })
    .expect("create bundle factory");
    let mut bundle = factory.create_bundle(BundleMode::FullBuild, None).expect("create bundle");

    let result = ScanStage::new(
      Arc::clone(&bundle.options),
      Arc::clone(&bundle.plugin_driver),
      bundle.fs.clone(),
      Arc::clone(&bundle.resolver),
      bundle.persistent_cache.clone(),
    )
    .scan(ScanMode::Full, &mut bundle.cache, ScanWarningsMode::Keep, &mut vec![])
    .await;
    assert!(result.is_err(), "scan must fail when buildStart errors");

    assert_file_emitter_sender_cleared(&bundle.file_emitter);
  }

  #[tokio::test]
  async fn changed_resolved_ids_ignores_out_of_bounds_transform_dep_and_handles_dual_role() {
    let tmp = rolldown_workspace::TestDir::new("rolldown-scan-stage-changed-ids");
    let dir = dunce::canonicalize(tmp.path()).unwrap();
    std::fs::write(
      dir.join("stage.mjs"),
      "export const v = 1;\n//# sourceMappingURL=stage.mjs.map\n",
    )
    .unwrap();
    std::fs::write(
      dir.join("stage.mjs.map"),
      r#"{"version":3,"sources":["first.ts"],"names":[],"mappings":"AAAA"}"#,
    )
    .unwrap();
    std::fs::write(
      dir.join("entry.mjs"),
      "import { v } from './stage.mjs';\nimport map from './stage.mjs.map';\nconsole.log(v, map);\n",
    )
    .unwrap();

    let mut factory = BundleFactory::new(BundleFactoryOptions {
      bundler_options: BundlerOptions {
        cwd: Some(dir.clone()),
        input: Some(vec![InputItem { import: "./entry.mjs".to_string(), ..Default::default() }]),
        sourcemap: Some(rolldown_common::SourceMapType::File),
        module_types: Some(rustc_hash::FxHashMap::from_iter([(
          "map".to_string(),
          rolldown_common::ModuleType::Json,
        )])),
        experimental: Some(rolldown_common::ExperimentalOptions {
          incremental_build: Some(true),
          ..Default::default()
        }),
        ..Default::default()
      },
      disable_tracing_setup: true,
      ..Default::default()
    })
    .expect("create bundle factory");
    let mut bundle = factory
      .create_bundle(
        BundleMode::IncrementalBuild,
        Some(crate::types::scan_stage_cache::ScanStageCache::default()),
      )
      .unwrap();

    let output = ScanStage::new(
      Arc::clone(&bundle.options),
      Arc::clone(&bundle.plugin_driver),
      bundle.fs.clone(),
      Arc::clone(&bundle.resolver),
      bundle.persistent_cache.clone(),
    )
    .scan(ScanMode::Full, &mut bundle.cache, ScanWarningsMode::Keep, &mut vec![])
    .await
    .unwrap();
    bundle.cache.set_snapshot(output.try_into().unwrap());

    let map_path = dir.join("stage.mjs.map");
    let stage_path = dir.join("stage.mjs");
    // Register a stale out-of-bounds ModuleIdx for the same dependency path to prove `.get(idx)`
    // never panics when resolving owners.
    let oob_idx = rolldown_common::ModuleIdx::from_usize(999_999);
    bundle
      .plugin_driver
      .add_transform_dependency(oob_idx, rolldown_common::WatchPath::new(&map_path, &dir));

    let changed = vec![arcstr::ArcStr::from(map_path.to_string_lossy().as_ref())];
    let resolved = super::changed_resolved_ids(&changed, &mut bundle.cache, &bundle.plugin_driver);
    let ids: Vec<&str> = resolved.iter().map(|r| r.id.as_str()).collect();
    assert!(
      ids.iter().any(|id| std::path::Path::new(id) == map_path),
      "expected imported map module in resolved ids, got: {ids:?}"
    );
    assert!(
      ids.iter().any(|id| std::path::Path::new(id) == stage_path),
      "expected sidecar owner module in resolved ids, got: {ids:?}"
    );
  }
}
