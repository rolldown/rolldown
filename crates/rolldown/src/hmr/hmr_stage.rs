use std::{
  ops::{Deref, DerefMut},
  path::Path,
  sync::Arc,
  time::Instant,
};

use arcstr::ArcStr;
use itertools::Itertools;
use oxc::ast::builder::AstBuilder;
use oxc_traverse::traverse_mut;
use rolldown_common::{
  ClientHave, ExportsKind, HmrCatchUp, HmrLazyChunkOutput, HmrPatch, HmrPullResponse, HmrRingEntry,
  HmrSession, HmrUpdate, ImportKind, Module, ModuleId, ModuleIdx, ModuleTable, NormalModule,
  ScanMode, SharedHmrSession, SourceMapType, WatcherChangeKind, is_lazy_proxy, lazy_proxy_target,
};
use rolldown_ecmascript::{EcmaAst, EcmaCompiler, PrintCommentsOptions, PrintOptions};
use rolldown_error::BuildResult;
use rolldown_fs::FileSystem;
use rolldown_plugin::SharedPluginDriver;
use rolldown_sourcemap::{Source, SourceJoiner, SourceMap, SourceMapSource};
use rolldown_utils::{
  concat_string,
  indexmap::{FxIndexMap, FxIndexSet},
  rayon::{IntoParallelIterator, ParallelIterator},
};
use rustc_hash::{FxHashMap, FxHashSet};
use sugar_path::SugarPath;

use crate::{
  SharedOptions, SharedResolver,
  bundler::HmrMergedModule,
  hmr::{
    hmr_ast_finalizer::HmrAstFinalizer,
    module_graph_delta::{RowsSession, assign_payload_nums, render_register_graph_source},
  },
  module_loader::ModuleLoader,
  persistent_cache::{ScanCacheSession, SharedPersistentScanCache},
  type_alias::IndexEcmaAst,
  types::scan_stage_cache::ScanStageCache,
  utils::{
    process_code_and_sourcemap::prepare_sourcemap, render_ecma_module::collapse_module_sourcemap,
  },
};

/// The file names the sourcemap of a pulled payload is prepared for. Patches are served next to
/// the output files.
const HMR_PATCH_FILENAME: &str = "__rolldown_hmr_patch.js";
const LAZY_CHUNK_FILENAME: &str = "__rolldown_lazy_chunk.js";

pub struct HmrStageInput<'a, Fs: FileSystem + Clone + 'static> {
  pub options: SharedOptions,
  pub fs: Fs,
  pub resolver: SharedResolver<Fs>,
  pub plugin_driver: SharedPluginDriver,
  pub cache: &'a mut ScanStageCache,
  pub lost_hmr_update: &'a mut bool,
  /// `compute_hmr_update_for_file_changes` adds the modules it merged.
  pub merged_modules: &'a mut FxHashMap<ModuleId, HmrMergedModule>,
  /// See `Bundler::mark_hmr_merged_modules_read_again`. `compute_hmr_update_for_file_changes`
  /// stamps these modules without the unchanged-output check, compares their interop with the
  /// one recorded here and with the graph's one, and removes the ones it merged.
  pub resend_modules: &'a mut FxHashMap<ModuleId, (ExportsKind, bool)>,
  pub persistent_cache: Option<SharedPersistentScanCache>,
  pub session: SharedHmrSession,
}

impl<Fs: FileSystem + Clone + 'static> HmrStageInput<'_, Fs> {
  pub fn module_table(&self) -> &ModuleTable {
    &self.cache.get_snapshot().module_table
  }

  pub fn index_ecma_ast(&self) -> &IndexEcmaAst {
    &self.cache.get_snapshot().index_ecma_ast
  }
}

pub struct HmrStage<'a, Fs: FileSystem + Clone + 'static> {
  pub(crate) input: HmrStageInput<'a, Fs>,
}

impl<Fs: FileSystem + Clone + 'static> HmrStage<'_, Fs> {
  async fn start_persistent_cache_scan(&self, read: bool) -> Option<Arc<ScanCacheSession>> {
    let persistent_cache = self.persistent_cache.as_ref()?;
    Some(persistent_cache.start_scan(&self.fs, read, &self.options).await)
  }
}

/// The update does not wait for the write. The next scan or `Bundler::close` waits for it and
/// reports a failure.
async fn finish_persistent_cache_scan<Fs: FileSystem + Clone + 'static>(
  cache_session: Option<&ScanCacheSession>,
  fs: &Fs,
) {
  if let Some(cache_session) = cache_session {
    cache_session.finish(fs).await;
  }
}

impl<'a, Fs: FileSystem + Clone + 'static> Deref for HmrStage<'a, Fs> {
  type Target = HmrStageInput<'a, Fs>;

  fn deref(&self) -> &Self::Target {
    &self.input
  }
}

impl<Fs: FileSystem + Clone + 'static> DerefMut for HmrStage<'_, Fs> {
  fn deref_mut(&mut self) -> &mut Self::Target {
    &mut self.input
  }
}

/// Module ids the `hotUpdate` hook must not see or return: lazy-compilation proxies are internal
/// artifacts and runtime modules are never re-fetched.
fn is_hidden_from_hot_update_hook(id: &str) -> bool {
  is_lazy_proxy(id) || id.starts_with("\0rolldown/")
}

impl<'a, Fs: FileSystem + Clone + 'static> HmrStage<'a, Fs> {
  pub fn new(input: HmrStageInput<'a, Fs>) -> Self {
    Self { input }
  }

  /// See `internal-docs/hmr/design.md` for the principles and invariants this
  /// stage implements. Stage order is documented in
  /// `internal-docs/dev-engine/implementation.md`
  /// ("Inside `compute_hmr_update_for_file_changes`").
  #[expect(clippy::too_many_lines)]
  pub async fn compute_hmr_update_for_file_changes(
    &mut self,
    changed_file_paths: &FxIndexMap<String, WatcherChangeKind>,
    last_build_errored: bool,
    hot_update_hook_enabled: bool,
    scan_warnings_outcome: &mut crate::HmrScanWarningsOutcome,
  ) -> BuildResult<HmrUpdate> {
    tracing::trace!(
      changed_files = %changed_file_paths
        .iter()
        .map(|(path, kind)| format!("{path}:{kind}"))
        .join(", "),
      "[HmrStage] starts computing HMR updates"
    );
    // A full build that fails after its scan took the graph out of the cache and before
    // `bundle_up`, or whose output warnings `on_log` turns into an error, empties the cache.
    // `transform_dependencies` is not emptied: it can map the changed file to modules of the
    // failed build's graph, and `module_table()` would panic. With no graph to patch, reload the
    // clients. The next build is a full one, because there is no snapshot. The dev engine
    // upgrades such a task to a full build before it gets here (`BundlingTask::run_inner`); this
    // check is for direct callers.
    // See internal-docs/bundler-data-lifecycle/implementation.md ("Cache integrity on a failed build").
    if !self.cache.has_snapshot() {
      return Ok(HmrUpdate::FullReload { reason: "the last full build failed".to_owned() });
    }
    // An earlier lost update stays lost: this one does not carry its edit.
    let lost_before = *self.lost_hmr_update;

    // 1. Identify changed modules — per changed file: compute the default affected set, then (if
    // the hook is enabled and any plugin registered `hotUpdate`) let the plugin replace-chain
    // edit it before re-fetching. The hook is off by default. Either `DevOptions::hot_update`
    // (`hot_update_hook_enabled`) or `DevModeOptions::hot_update` turns it on.
    let hot_update_hook_enabled = hot_update_hook_enabled
      || self.options.experimental.dev_mode.as_ref().is_some_and(|d| d.hot_update == Some(true));
    let hot_update_hook_registered =
      hot_update_hook_enabled && self.plugin_driver.has_hot_update_hook();
    let mut changed_modules = FxIndexSet::default();
    // Modules a `hotUpdate` hook explicitly selected (a plugin returned a replacement set).
    // They are exempt from the unchanged-output suppression below — like `last_build_errored`,
    // by skipping the pre-rebuild capture. An explicit return is a directive to re-run the
    // module in clients, and what changed can live outside the module's own code (e.g. a
    // watched non-module file the module reads at runtime), so identical output does not make
    // the update empty. Vite ships hook-returned modules unconditionally.
    let mut hook_selected_modules = FxHashSet::default();
    // The deletes of the whole batch count before any file is handled, so a folder delete is
    // handled as one. A delete of an earlier batch still counts, because its modules stay in the
    // graph: a later batch can reach them from a file they import.
    for (path, event) in changed_file_paths {
      let path = path.to_slash().into_owned();
      if *event == WatcherChangeKind::Delete {
        self.cache.deleted_paths.insert(path);
      } else {
        self.cache.deleted_paths.remove(&path);
      }
    }
    let is_deleted = |module_idx: ModuleIdx| {
      self.module_table().modules[module_idx]
        .as_normal()
        .is_some_and(|module| self.cache.is_deleted_module(&module.id))
    };
    let mut deleted_modules = FxHashSet::default();
    for (changed_file_path, event) in changed_file_paths {
      let changed_path = Path::new(changed_file_path);
      let changed_file_path = ArcStr::from(changed_file_path.to_slash());

      // Default affected set: the file's own module (kept even for deletes — the hook contract
      // passes the deleted module itself; importer expansion happens after the chain) plus every
      // module that has this file as a transform dependency.
      let own_module_idx = self.cache.module_idx_by_abs_path.get(&changed_file_path).copied();
      let mut affected_modules = FxIndexSet::default();
      if let Some(module_idx) = own_module_idx {
        affected_modules.insert(module_idx);
      }
      // `transform_dependencies` is a DashMap, so its iteration order can differ between runs.
      // The `hotUpdate` hook makes this order plugin-visible via `args.modules`, so give the
      // set a stable order: own module first, then registrants sorted by stable id.
      let mut transform_dep_modules = self
        .plugin_driver
        .transform_dependencies
        .iter()
        .filter_map(|entry| {
          changed_path
            .ancestors()
            .any(|ancestor| entry.value().contains(ancestor))
            .then_some(*entry.key())
        })
        .collect::<Vec<_>>();
      transform_dep_modules
        .sort_unstable_by_key(|module_idx| self.module_table().modules[*module_idx].stable_id());
      affected_modules.extend(transform_dep_modules);

      let mut hook_replaced = false;
      if hot_update_hook_registered {
        // Plugins receive plain module ids and may replace the set; an empty return suppresses
        // this file's update. The chain also runs when the default set is empty — content
        // plugins claim files no module maps to. Ids the graph doesn't know are dropped.
        // The ids are `to_slash`ed like `args.file`, so one args object never mixes path
        // conventions on Windows.
        let default_ids = affected_modules
          .iter()
          .filter_map(|module_idx| match &self.module_table().modules[*module_idx] {
            Module::Normal(module) if !is_hidden_from_hot_update_hook(module.id.as_arc_str()) => {
              Some(ArcStr::from(module.id.as_arc_str().to_slash()))
            }
            _ => None,
          })
          .collect::<Vec<_>>();
        let final_ids =
          self.plugin_driver.hot_update(*event, &changed_file_path, default_ids).await?;
        if let Some(final_ids) = final_ids {
          hook_replaced = true;
          affected_modules.clear();
          for id in final_ids {
            if is_hidden_from_hot_update_hook(&id) {
              continue;
            }
            // The map keys are `to_slash`ed module ids, but a returned id may be plugin-built
            // with native separators (e.g. via `path.join` on Windows) — normalize it the same
            // way so it still round-trips back to its module.
            if let Some(module_idx) = self.cache.module_idx_by_abs_path.get(&*id.to_slash()) {
              affected_modules.insert(*module_idx);
            } else {
              tracing::debug!(
                "[HmrStage] dropped unknown module id returned from the hotUpdate hook: {id}"
              );
            }
          }
        }
      }

      // A deleted module is not fetched again: a variant reads the deleted file, and a fetched
      // proxy imports it. The update starts from its importers instead. An importer that is
      // deleted too (a variant is often imported by the deleted module itself) passes this on to
      // its own importers.
      for module_idx in affected_modules {
        if is_deleted(module_idx) {
          self.cache.add_live_importers_of_deleted(
            module_idx,
            &mut deleted_modules,
            &mut changed_modules,
          );
        } else {
          changed_modules.insert(module_idx);
          if hook_replaced {
            hook_selected_modules.insert(module_idx);
          }
        }
      }
    }

    // An earlier failed scan may have queued a deleted module. It is not fetched again either.
    let pending_rescans = std::mem::take(&mut self.cache.pending_rescans);
    self.cache.pending_rescans = pending_rescans
      .into_iter()
      .filter(|queued| !self.cache.is_deleted_module(&queued.id))
      .collect();

    tracing::trace!(
      changed_modules = %changed_modules
        .iter()
        .map(|module_idx| self.module_table().modules[*module_idx].stable_id())
        .join(", "),
      "[HmrStage] mapped changed file paths to modules"
    );

    // Files re-queued by an earlier failed scan (`pending_rescans`) get
    // re-fetched and merged by this update as well. Treat them as changed so
    // their recovered content reaches the clients' updates; otherwise only
    // the server-side graph would learn about their edits.
    //
    // This fold must come BEFORE the empty early-return below. A watched path
    // that maps to no module would otherwise return `Noop` without retrying the
    // rescans, and that empty success clears `last_task_errored` — so a later
    // restore of the broken file to its pre-break bytes would be suppressed as
    // unchanged, leaving clients stuck on the error overlay. Folding first
    // makes the empty event re-fetch the broken file, which keeps failing (and
    // keeps the latch set) until the file is actually fixed. The same ordering
    // also keeps a `hotUpdate` hook that suppresses an update from starving
    // the recovery.
    for resolved_id in &self.cache.pending_rescans {
      if let Some(state) = self.cache.module_id_to_idx.get(&resolved_id.id) {
        changed_modules.insert(state.idx());
      }
    }

    if changed_modules.is_empty() {
      return Ok(HmrUpdate::Noop);
    }

    let mut pre_rebuild = PreRebuildCapture::default();
    self.capture_pre_rebuild(
      &changed_modules.iter().copied().collect::<Vec<_>>(),
      last_build_errored,
      &hook_selected_modules,
      &mut pre_rebuild,
    );

    // 1. Do ONE module refetch and cache merge. Boundary decisions belong to the client's own
    // walk, and the client pulls the code it needs afterwards (`render_patch`).
    let new_added_modules = if changed_modules.is_empty() {
      FxIndexSet::default()
    } else {
      let modules_to_be_refetched = changed_modules
        .iter()
        .filter_map(|module_idx| {
          let module = &self.module_table().modules[*module_idx];
          if let Module::Normal(module) = module {
            Some(module.originative_resolved_id.clone())
          } else {
            None
          }
        })
        .collect::<Vec<_>>();

      let fetch_mode = ScanMode::Partial(modules_to_be_refetched);

      // HMR is an incremental build: it does not read saved results, it only saves new ones.
      let cache_session = self.start_persistent_cache_scan(false).await;
      let fs = self.fs.clone();
      let mut module_loader = ModuleLoader::new(
        self.fs.clone(),
        Arc::clone(&self.options),
        Arc::clone(&self.resolver),
        Arc::clone(&self.plugin_driver),
        self.cache,
        fetch_mode.is_full(),
        None,
        cache_session.clone(),
      )?;
      module_loader.set_scan_warnings_mode(crate::ScanWarningsMode::emit());

      let fetch_result = module_loader.fetch_modules(fetch_mode).await;
      finish_persistent_cache_scan(cache_session.as_deref(), &fs).await;
      let module_loader_output = match fetch_result {
        Ok(output) => {
          *scan_warnings_outcome =
            crate::HmrScanWarningsOutcome::Emitted(module_loader.take_emitted_scan_warnings());
          output
        }
        Err(err) => {
          if let Some(msg) = module_loader.take_emit_warnings_error() {
            *scan_warnings_outcome = crate::HmrScanWarningsOutcome::Failed(msg);
          }
          return Err(err);
        }
      };

      // We manually impl `Drop` for `ModuleLoader` to avoid missing assign `importers` to
      // `self.cache`, but rustc is not smart enough to infer actually we don't touch it in `drop`
      // implementation, so we need to manually drop it.
      drop(module_loader);

      // This scan fetched the modules of `ScanStageCache::fetch_when_reached` that it reached.
      // Treat them as changed, so a patch carries their code. The unchanged-output check below
      // still leaves out the ones whose output is the same.
      let mut refetched_modules = self
        .cache
        .fetch_when_reached
        .iter()
        .copied()
        .filter(|module_idx| {
          !changed_modules.contains(module_idx)
            && module_loader_output.module_table.try_get(*module_idx).is_some()
        })
        .collect::<Vec<_>>();
      refetched_modules.sort_unstable();
      self.capture_pre_rebuild(
        &refetched_modules,
        last_build_errored,
        &hook_selected_modules,
        &mut pre_rebuild,
      );

      let new_added_modules = module_loader_output.new_added_modules_from_partial_scan.clone();

      tracing::debug!(
        target: "hmr",
        new_modules = %new_added_modules
          .iter()
          .map(|module_idx| module_loader_output.module_table.get(*module_idx).stable_id())
          .join(", "),
        "added modules"
      );

      // From here on, a failure leaves the graph with an edit that no client received.
      *self.lost_hmr_update = true;
      let plugin_driver = Arc::clone(&self.plugin_driver);
      self.cache.merge(module_loader_output.into(), &plugin_driver)?;
      changed_modules.extend(refetched_modules);
      // A new module counts too: when its file is in `changed_file_paths`, the rebuild finds it
      // in the graph now and reads it again.
      let modules = &self.input.cache.get_snapshot().module_table.modules;
      for module in changed_modules
        .iter()
        .chain(new_added_modules.iter())
        .filter_map(|module_idx| modules[*module_idx].as_normal())
      {
        self.input.resend_modules.remove(&module.id);
        self.input.merged_modules.insert(
          module.id.clone(),
          HmrMergedModule {
            source: module.ecma_view.source.clone(),
            interop: importee_interop(module),
          },
        );
      }

      let options = Arc::clone(&self.options);
      self
        .cache
        .apply_module_side_effects_overrides(&options, &plugin_driver.module_side_effects_overrides)
        .await?;
      new_added_modules
    };

    // Drop the changed modules whose post-rebuild render is byte-identical to the
    // pre-rebuild capture: their output didn't change, so stamping and pushing
    // them would only make every client re-run code it already holds. A module
    // that can't be compared (no pre-rebuild render, or no longer normal) stays
    // in. Dep identity is part of the compared code (internal imports print as
    // `loadExports("<dep stable id>")`), so a resolution shift under an unchanged
    // source is still pushed.
    let recheck_inputs = changed_modules
      .iter()
      .filter(|module_idx| pre_rebuild.renders.contains_key(*module_idx))
      .filter_map(|module_idx| {
        self.module_table().modules[*module_idx].as_normal()?;
        let ecma_ast = self.index_ecma_ast()[*module_idx].as_ref()?;
        Some(ModuleRenderInput { idx: *module_idx, ecma_ast: ecma_ast.clone_with_another_arena() })
      })
      .collect::<Vec<_>>();
    let output_unchanged_modules = recheck_inputs
      .into_par_iter()
      .filter_map(|render_input| {
        let module_idx = render_input.idx;
        let (code, _) = self.render_module_code(render_input, false);
        (pre_rebuild.renders[&module_idx] == code).then_some(module_idx)
      })
      .collect::<Vec<_>>()
      .into_iter()
      .collect::<FxHashSet<_>>();
    if !output_unchanged_modules.is_empty() {
      tracing::debug!(
        target: "hmr",
        unchanged_modules = %output_unchanged_modules
          .iter()
          .map(|module_idx| self.module_table().modules[*module_idx].stable_id())
          .join(", "),
        "skip modules whose rebuilt output is unchanged"
      );
      changed_modules.retain(|module_idx| !output_unchanged_modules.contains(module_idx));
    }

    // An importer's factory reads its importees' interop facts, so it changes with them even
    // when its own source did not. Stamp such importers like changed modules: a
    // stamp must name one rendered factory (see internal-docs/hmr/design.md, "Registration
    // keeps the newest copy").
    let modules = &self.module_table().modules;
    let interop_changed = changed_modules
      .iter()
      .copied()
      .filter(|module_idx| {
        let before = pre_rebuild.interop.get(module_idx);
        let after = modules[*module_idx].as_normal().map(importee_interop);
        before.is_some_and(|(graph, recorded)| {
          after.is_some_and(|after| *graph != after || *recorded != after)
        })
      })
      .collect::<FxHashSet<_>>();
    // A lazy proxy is left out: it never runs in the client, because `requestLazy` runs the real
    // module. The modules that `import()` it emit `requestLazy`, which reads only ids, so they
    // are not re-rendered either.
    let rerendered_importers = if interop_changed.is_empty() {
      FxIndexSet::default()
    } else {
      modules
        .iter()
        .filter_map(Module::as_normal)
        .filter(|module| !changed_modules.contains(&module.idx))
        .filter(|module| lazy_proxy_target(module.stable_id.as_str()).is_none())
        .filter(|module| {
          module
            .import_records
            .iter()
            .any(|rec| rec.resolved_module.is_some_and(|dep| interop_changed.contains(&dep)))
        })
        .map(|module| module.idx)
        .collect::<FxIndexSet<_>>()
    };

    // 2. Stamp the rebuild: `latest[m] = generation` for every changed, newly added or
    // re-rendered module. These are the stale modules: a client drops its factory of each.
    let modules = &self.module_table().modules;
    let stamped_ids = changed_modules
      .iter()
      .chain(new_added_modules.iter())
      .chain(rerendered_importers.iter())
      .filter_map(|module_idx| modules[*module_idx].as_normal())
      .map(|module| module.stable_id.as_arc_str().clone())
      .collect::<FxIndexSet<_>>();
    // A lazy proxy never runs in the client, so no client holds a factory of it or walks from
    // it.
    let stale_ids = stamped_ids
      .iter()
      .filter(|id| lazy_proxy_target(id.as_str()).is_none())
      .cloned()
      .collect::<Vec<_>>();
    let changed_ids = changed_modules
      .iter()
      .filter_map(|module_idx| modules[*module_idx].as_normal())
      .map(|module| module.stable_id.as_arc_str().clone())
      .filter(|id| lazy_proxy_target(id.as_str()).is_none())
      .collect::<Vec<_>>();

    *self.lost_hmr_update = lost_before;
    // Every changed module rendered byte-identical (dropped above), so no client needs to do
    // anything.
    if stale_ids.is_empty() {
      return Ok(HmrUpdate::Noop);
    }

    let mut session = self.session.lock();
    let generation = session.begin_rebuild();
    for id in &stamped_ids {
      session.stamp(id, generation);
    }
    session.record_update(HmrRingEntry {
      generation,
      changed_ids: changed_ids.clone(),
      stale_ids: stale_ids.clone(),
    });
    drop(session);

    Ok(HmrUpdate::Changed {
      changed_ids: changed_ids.iter().map(ToString::to_string).collect(),
      stale_ids: stale_ids.iter().map(ToString::to_string).collect(),
      generation,
    })
  }

  /// Renders the factories a client needs to run its update `U` (`have.update`). The client
  /// describes what it holds in the request, so the server keeps no state per client.
  ///
  /// Carries each module of `U` the client does not hold a current factory of, and the static
  /// deps that `collect_unheld_sync_deps` finds. When the client is behind the session, the
  /// payload tells it about the updates it missed (`render_catch_up`).
  pub async fn render_patch(&self, have: &ClientHave) -> BuildResult<HmrPullResponse<HmrPatch>> {
    if !self.cache.has_snapshot() {
      return Ok(HmrPullResponse::Reload {
        reason: "the last full build failed, so there is no module graph".to_owned(),
      });
    }

    let (carried, catch_up) = {
      let session = self.session.lock();
      let catch_up = match catch_up_statement(&session, have) {
        Ok(catch_up) => catch_up,
        Err(reason) => return Ok(HmrPullResponse::Reload { reason }),
      };
      let modules = &self.module_table().modules;
      // An id that left the graph is skipped. The client then still cannot run its update, and
      // it reloads.
      let update = have
        .update
        .iter()
        .filter_map(|num| session.id_of(num))
        .filter_map(|id| self.cache.module_idx_by_stable_id.get(id.as_str()).copied())
        .filter(|module_idx| modules[*module_idx].is_normal())
        .collect::<Vec<_>>();
      let client = ClientView { have, session: &session };
      let mut carried = update
        .iter()
        .copied()
        .filter(|module_idx| !client.holds_current(modules[*module_idx].stable_id().as_str()))
        .collect::<FxIndexSet<_>>();
      self.collect_unheld_sync_deps(&update, None, &client, &mut carried);
      (carried, catch_up)
    };

    let (code, sourcemap) = self.render_payload(carried, catch_up, HMR_PATCH_FILENAME).await?;
    Ok(HmrPullResponse::Payload(HmrPatch { code, sourcemap }))
  }

  /// Compile a lazy entry module and render the factories the client needs to run it.
  ///
  /// A lazy chunk is pure first-evaluation demand: nothing the client already executed runs
  /// again, so the walk stops at every module whose exports the client keeps, and it carries
  /// only the modules the client holds no current factory of. Both come from the client's own
  /// request (`have`). The catch-up rule is the one of `render_patch`.
  ///
  /// `merged` becomes `true` once the compile merges a scan into the graph. It stays `true` when
  /// a later step fails, because the graph keeps the route.
  pub async fn compile_lazy_entry(
    &mut self,
    module_id: &str,
    have: &ClientHave,
    merged: &mut bool,
  ) -> BuildResult<HmrPullResponse<HmrLazyChunkOutput>> {
    tracing::debug!(
      target: "hmr",
      "compile_lazy_entry: module_id: {}",
      module_id,
    );

    // module_id is the proxy module ID (e.g., "/abs/path/async-entry-a.js?rolldown-lazy=1")
    // The proxy has been marked as fetched, so the lazy compilation plugin's load hook
    // will return the fetched template which imports the real module.

    // A failed full build leaves `module_id_to_idx` repopulated but the
    // snapshot unset; `module_table()` would panic. Surface an error the
    // client can handle instead.
    if !self.cache.has_snapshot() {
      return Err(
        vec![
          anyhow::anyhow!(
            "Cannot compile lazy entry `{module_id}`: the last full build failed, so there is no module graph to compile against."
          )
          .into(),
        ]
        .into(),
      );
    }

    // A client that must reload changes nothing on the server.
    let catch_up = catch_up_statement(&self.session.lock(), have);
    let catch_up = match catch_up {
      Ok(catch_up) => catch_up,
      Err(reason) => return Ok(HmrPullResponse::Reload { reason }),
    };

    // 1. Get the originative resolved_id from the cached module
    // The proxy module should already be in the cache from the initial build.
    let (entry_module_idx, resolved_id) = self
      .cache
      .module_id_to_idx
      .get(module_id)
      .and_then(|state| {
        let idx = state.idx();
        let module = &self.module_table().modules[idx];
        if let Module::Normal(module) = module {
          Some((idx, module.originative_resolved_id.clone()))
        } else {
          None
        }
      })
      .ok_or_else(|| {
        vec![anyhow::anyhow!("Lazy entry module not found in cache. module_id={module_id}").into()]
      })?;

    // 2. Scan the route into the graph, unless the graph holds it already. Only the fetched
    // template has an `import()`, and a failed scan never reaches `merge`, so a resolved
    // `import()` on the proxy means the graph already holds the route (from an earlier compile
    // or a build after the proxy was marked fetched). A route whose own proxy
    // waits for a rescan, or whose file a delete removed, scans again, so a deleted route file
    // reports its error.
    // See internal-docs/lazy-compilation/design.md ("Repeat Visits").
    let route_merged =
      self.module_table().modules[entry_module_idx].as_normal().is_some_and(|proxy| {
        proxy
          .import_records
          .iter()
          .any(|rec| rec.kind == ImportKind::DynamicImport && rec.resolved_module.is_some())
      });
    let needs_scan = !route_merged
      || self.cache.is_deleted_module(&resolved_id.id)
      || self.cache.pending_rescans.iter().any(|queued| queued.id == resolved_id.id);

    let phase_start = Instant::now();
    if needs_scan {
      let fetch_mode = ScanMode::Partial(vec![resolved_id]);

      // The modules of a lazy entry are not in memory yet, so they read saved results like a
      // full scan does.
      let cache_session = self.start_persistent_cache_scan(true).await;
      let fs = self.fs.clone();
      let mut module_loader = ModuleLoader::new(
        self.fs.clone(),
        Arc::clone(&self.options),
        Arc::clone(&self.resolver),
        Arc::clone(&self.plugin_driver),
        self.cache,
        fetch_mode.is_full(),
        None,
        cache_session.clone(),
      )?;
      module_loader.set_retry_pending_rescans(false);
      module_loader.set_scan_warnings_mode(crate::ScanWarningsMode::emit());

      let fetch_result = module_loader.fetch_modules(fetch_mode).await;
      finish_persistent_cache_scan(cache_session.as_deref(), &fs).await;
      let module_loader_output = fetch_result?;
      drop(module_loader);

      // The modules of `ScanStageCache::fetch_when_reached` that this compile fetched again. A
      // client that ran one of them ran the graph's copy. Render that copy before the merge
      // replaces it.
      let refetched_modules = self
        .cache
        .fetch_when_reached
        .iter()
        .copied()
        .filter(|module_idx| module_loader_output.module_table.try_get(*module_idx).is_some())
        .collect::<Vec<_>>();
      let mut pre_rebuild = PreRebuildCapture::default();
      self.capture_pre_rebuild(&refetched_modules, false, &FxHashSet::default(), &mut pre_rebuild);

      *merged = true;
      let plugin_driver = Arc::clone(&self.plugin_driver);
      self
        .cache
        .merge(module_loader_output.into(), &plugin_driver)
        .map_err(|e| vec![anyhow::anyhow!(e).into()])?;
      // A client that holds the graph's copy of a refetched module keeps it: its stamp did not
      // move, so the payload does not carry it again, and `initModule` returns the exports of the
      // first run. So when the code changed, count a lost update: every client then reloads
      // through a full build.
      // See internal-docs/bundler-data-lifecycle/implementation.md ("Files that no entry reaches").
      if self.render_changed(&refetched_modules, &pre_rebuild.renders) {
        *self.lost_hmr_update = true;
      }

      let options = Arc::clone(&self.options);
      self
        .cache
        .apply_module_side_effects_overrides(&options, &plugin_driver.module_side_effects_overrides)
        .await?;
    }
    let scan_time = phase_start.elapsed();

    // The proxy is only the walk root: it never runs in the client, so the payload does not
    // carry it.
    let mut modules_to_be_updated = FxIndexSet::default();
    {
      let session = self.session.lock();
      let client = ClientView { have, session: &session };
      self.collect_unheld_sync_deps(
        &[entry_module_idx],
        Some(entry_module_idx),
        &client,
        &mut modules_to_be_updated,
      );
    }

    // Registrations only — deliberately no execute-entry tail; `requestLazy` runs the module.
    // Executing here would run it inside the proxy's async wrapper, turning a throw from its
    // body into a floating rejection instead of one that reaches the importer.
    let phase_start = Instant::now();
    let modules = modules_to_be_updated.len();
    let (code, sourcemap) =
      self.render_payload(modules_to_be_updated, catch_up, LAZY_CHUNK_FILENAME).await?;
    tracing::debug!(
      target: "hmr",
      scanned = needs_scan,
      modules,
      ?scan_time,
      render_time = ?phase_start.elapsed(),
      "compile_lazy_entry: done"
    );
    Ok(HmrPullResponse::Payload(HmrLazyChunkOutput { code, sourcemap }))
  }

  /// Renders a pulled payload:
  ///
  /// 1. the prelude `const __rolldown_payload__ = __rolldown_runtime__.beginPayload(G)`, where `G`
  ///    is the session's generation. Every factory and row of the payload is as of `G`.
  /// 2. the catch-up statement, when the client is behind
  /// 3. the graph rows
  /// 4. one factory registration per carried module
  ///
  /// No driver tail: the client walks its own graph, removes from its cache, and re-runs from
  /// the factory map. Importing the payload commits rows and factories, nothing more.
  ///
  /// The caller holds the bundler, so no stamp or merge runs while this renders, and `G` names
  /// the state of every module it renders. See internal-docs/hmr/design.md, principle 7 ("On the
  /// wire every number is a generation").
  async fn render_payload(
    &self,
    mut carried_modules: FxIndexSet<ModuleIdx>,
    catch_up: Option<String>,
    filename: &str,
  ) -> BuildResult<(String, Option<String>)> {
    // External modules have no factory to send.
    carried_modules.retain(|idx| self.module_table().modules[*idx].is_normal());
    // Sorting makes the snapshot more stable when we change logic that affects the order of
    // modules.
    carried_modules
      .sort_by_cached_key(|module_idx| self.module_table().modules[*module_idx].id().as_str());

    let (generation, rows) = {
      let mut session = self.session.lock();
      assign_payload_nums(&mut session, self.module_table(), carried_modules.iter().copied());
      let rows = render_register_graph_source(
        self.module_table(),
        carried_modules.iter().copied(),
        &self.cache.get_snapshot().user_defined_entry_modules,
        RowsSession::Payload(&session),
      );
      (session.generation(), rows)
    };

    let index_ecma_ast = self.index_ecma_ast();
    let factories = carried_modules
      .iter()
      .map(|module_idx| {
        let ecma_ast =
          index_ecma_ast[*module_idx].as_ref().expect("Normal module should have an AST");
        ModuleRenderInput { idx: *module_idx, ecma_ast: ecma_ast.clone_with_another_arena() }
      })
      .collect::<Vec<_>>()
      .into_par_iter()
      .map(|render_input| self.render_module_code(render_input, true))
      .collect::<Vec<_>>();

    let mut source_joiner = SourceJoiner::default();
    source_joiner.append_source(concat_string!(
      "const __rolldown_payload__ = __rolldown_runtime__.beginPayload(",
      itoa::Buffer::new().format(generation),
      ");"
    ));
    if let Some(catch_up) = catch_up {
      source_joiner.append_source(catch_up);
    }
    if let Some(rows) = rows {
      source_joiner.append_source(rows);
    }
    let modules = &self.module_table().modules;
    for (module_idx, (code, map)) in carried_modules.iter().zip(factories) {
      let Module::Normal(module) = &modules[*module_idx] else {
        unreachable!("HMR only supports normal module");
      };
      source_joiner.append_source(concat_string!("//#region ", module.debug_id));
      let factory: Box<dyn Source + Send> = match map {
        Some(map) => Box::new(SourceMapSource::new(code, map)),
        None => Box::new(code),
      };
      source_joiner.append_source_dyn(factory);
      source_joiner.append_source(concat_string!("//#endregion"));
    }

    let (mut code, map) = source_joiner.join();
    let sourcemap = self.finish_payload_sourcemap(&mut code, map, filename).await?;
    Ok((code, sourcemap))
  }

  /// `Inline` appends the map to the code as a data URL. `File` and `Hidden` return the map as
  /// JSON, and the code has no `sourceMappingURL` comment: no file is kept for a pulled payload,
  /// so the consumer serves the map itself and adds the comment that points to it.
  async fn finish_payload_sourcemap(
    &self,
    code: &mut String,
    map: Option<SourceMap>,
    filename: &str,
  ) -> BuildResult<Option<String>> {
    let Some(mut map) = map else {
      return Ok(None);
    };
    let file_dir = self.options.cwd.as_path().join(&self.options.out_dir);
    prepare_sourcemap(&self.options, &mut map, &file_dir, filename).await?;
    match self.options.sourcemap {
      Some(SourceMapType::File | SourceMapType::Hidden) => Ok(Some(map.to_json_string())),
      Some(SourceMapType::Inline) => {
        code.push_str("\n//# sourceMappingURL=");
        code.push_str(&map.to_data_url());
        Ok(None)
      }
      None => Ok(None),
    }
  }

  /// Finalize and print one module into its HMR payload form (factory-registration
  /// snippet, without the `//#region` framing).
  ///
  /// The code depends only on the module and its importees, not on the payload it goes into.
  /// `with_sourcemap: false` skips sourcemap generation even when the options ask for one; the
  /// code is the same either way.
  fn render_module_code(
    &self,
    render_input: ModuleRenderInput,
    with_sourcemap: bool,
  ) -> (String, Option<SourceMap>) {
    let ModuleRenderInput { idx: module_idx, ecma_ast: mut ast } = render_input;

    let Module::Normal(module) = &self.module_table().modules[module_idx] else {
      unreachable!("HMR only supports normal module");
    };

    let enable_sourcemap =
      with_sourcemap && self.options.sourcemap.is_some() && !module.is_virtual();
    let use_pife_for_module_wrappers =
      self.options.optimization.is_pife_for_module_wrappers_enabled();
    let modules = &self.module_table().modules;

    // SAFETY: The finalizer builds replacement nodes with the program allocator.
    unsafe { ast.program_cell_mut() }.with_mut(|fields| {
      // Re-running semantic re-stamps every NodeId. The NodeId-keyed side-table lookups
      // below still hit only because the clone is unmutated at this point: identical tree
      // shape re-derives exactly the scan-time ids (see internal-docs/ast-mutation/implementation.md).
      let scoping = EcmaAst::make_semantic(fields.program).into_scoping();

      let mut finalizer = HmrAstFinalizer {
        modules,
        ast_builder: AstBuilder::new(fields.allocator),
        import_bindings: FxHashMap::default(),
        module,
        exports: oxc::allocator::Vec::new_in(&fields.allocator),
        use_pife_for_module_wrappers,
        dependencies: FxIndexSet::default(),
        generated_load_exports_stmts: FxHashMap::default(),
        generated_static_import_infos: FxHashMap::default(),
        re_export_all_dependencies: FxIndexSet::default(),
        generated_static_import_stmts_from_external: FxIndexMap::default(),
        named_exports: FxHashMap::default(),
      };

      traverse_mut(&mut finalizer, fields.allocator, fields.program, scoping, ());
    });

    let codegen = EcmaCompiler::print_with(
      &ast,
      PrintOptions {
        sourcemap: enable_sourcemap,
        filename: module.id.to_string(),
        comments: PrintCommentsOptions {
          legal: false, // ignore hmr chunk comments
          annotation: self.options.comments.annotation,
          jsdoc: self.options.comments.jsdoc,
        },
        initial_indent: 0,
        ascii_only: self.options.charset.is_ascii(),
      },
    );

    // The codegen map is the last element of the module's sourcemap chain, so on its
    // own it maps back to what the plugins produced rather than to the original file.
    // Collapsing the chain is what lets a position in a patch or a lazy chunk resolve
    // to the source the user wrote, the same way `render_ecma_module` does for a
    // module rendered into a chunk.
    //
    // Warnings are dropped: a module rendered here was rendered by the full build too,
    // which reports a broken chain for it already.
    // Hand the codegen map to the collapse as is. `into_owned` here would
    // copy sourcesContent/names that the collapse immediately copies again
    // (or drops). The returned map is owned.
    let code = codegen.code;
    // Guarded, because a chain collapses to a map even when the codegen step
    // contributed none — which would hand back a sourcemap for a render that asked
    // not to have one.
    let map = enable_sourcemap
      .then(|| {
        collapse_module_sourcemap(
          &module.sourcemap_chain,
          codegen.map,
          module.id.as_str(),
          &mut Vec::new(),
        )
      })
      .flatten();

    (code, map)
  }

  /// Reads the graph's copy of `module_idxs` into `capture`, before a refetch replaces it.
  fn capture_pre_rebuild(
    &self,
    module_idxs: &[ModuleIdx],
    last_build_errored: bool,
    hook_selected_modules: &FxHashSet<ModuleIdx>,
    capture: &mut PreRebuildCapture,
  ) {
    let modules = &self.module_table().modules;
    // After an errored build (`last_build_errored`), skip the render, so every changed module
    // ships. A failed scan merges nothing. So when the user undoes a broken edit, the output is
    // the same as the graph's copy. But clients still show the error, and only an update
    // removes it. The modules in `resend_modules` skip the render too: no update made the content
    // that the graph holds stale.
    if !last_build_errored {
      let render_inputs = module_idxs
        .iter()
        .filter(|module_idx| !hook_selected_modules.contains(*module_idx))
        .filter_map(|module_idx| {
          let module = modules[*module_idx].as_normal()?;
          if self.resend_modules.contains_key(&module.id) {
            return None;
          }
          let ecma_ast = self.index_ecma_ast()[*module_idx].as_ref()?;
          Some(ModuleRenderInput {
            idx: *module_idx,
            ecma_ast: ecma_ast.clone_with_another_arena(),
          })
        })
        .collect::<Vec<_>>();
      let renders = render_inputs
        .into_par_iter()
        .map(|render_input| {
          let module_idx = render_input.idx;
          (module_idx, self.render_module_code(render_input, false).0)
        })
        .collect::<Vec<_>>();
      capture.renders.extend(renders);
    }
    for module_idx in module_idxs {
      let Some(module) = modules[*module_idx].as_normal() else {
        continue;
      };
      let graph = importee_interop(module);
      let recorded = self.resend_modules.get(&module.id).copied().unwrap_or(graph);
      capture.interop.insert(*module_idx, (graph, recorded));
    }
  }

  /// Whether the render of a module of `module_idxs` differs from its render in `before`, or
  /// `before` has none. `capture_pre_rebuild` does not render a module of `resend_modules`, so
  /// such a module counts as changed: no patch carried the graph's copy. Lazy proxies never run
  /// in a client, so they do not count.
  fn render_changed(
    &self,
    module_idxs: &[ModuleIdx],
    before: &FxHashMap<ModuleIdx, String>,
  ) -> bool {
    let modules = &self.module_table().modules;
    let render_inputs = module_idxs
      .iter()
      .filter_map(|module_idx| {
        let module = modules[*module_idx].as_normal()?;
        if lazy_proxy_target(module.stable_id.as_str()).is_some() {
          return None;
        }
        let ecma_ast = self.index_ecma_ast()[*module_idx].as_ref()?;
        Some(ModuleRenderInput { idx: *module_idx, ecma_ast: ecma_ast.clone_with_another_arena() })
      })
      .collect::<Vec<_>>();
    render_inputs.into_par_iter().any(|render_input| {
      let module_idx = render_input.idx;
      let (code, _) = self.render_module_code(render_input, false);
      before.get(&module_idx) != Some(&code)
    })
  }
}

struct ModuleRenderInput {
  pub idx: ModuleIdx,
  pub ecma_ast: EcmaAst,
}

/// The graph's copy of the modules that a refetch replaces. See
/// [`HmrStage::capture_pre_rebuild`].
#[derive(Default)]
struct PreRebuildCapture {
  /// Rendered code, for the unchanged-output check.
  renders: FxHashMap<ModuleIdx, String>,
  /// `(graph, recorded)`. The two differ only for a module in `resend_modules`. A client that ran
  /// the HMR update holds importers rendered with the recorded interop. A client that loaded the
  /// page after the rebuild runs importers rendered with the graph's interop.
  /// See internal-docs/dev-engine/implementation.md §10.
  interop: FxHashMap<ModuleIdx, (ImporteeInterop, ImporteeInterop)>,
}

/// A client's have-set read against the session.
struct ClientView<'a> {
  have: &'a ClientHave,
  session: &'a HmrSession,
}

impl ClientView<'_> {
  /// An executed module that the client's update does not re-run keeps its exports, so the
  /// modules below it need nothing.
  fn keeps_exports(&self, stable_id: &str) -> bool {
    self
      .session
      .num_of(stable_id)
      .is_some_and(|num| self.have.executed.contains(num) && !self.have.update.contains(num))
  }

  fn holds_current(&self, stable_id: &str) -> bool {
    self.session.holds_current(self.have, stable_id)
  }
}

pub type ImporteeInterop = (ExportsKind, bool);

/// What an importer's render reads from a normal importee (`HmrAstFinalizer`), apart from
/// `def_format`, which comes from the path and `package.json`, not from the module's source.
pub fn importee_interop(module: &NormalModule) -> ImporteeInterop {
  (module.exports_kind, module.meta.has_lazy_export())
}

impl<Fs: FileSystem + Clone + 'static> HmrStage<'_, Fs> {
  /// Adds to `out` the static deps of `walk_from` that the client cannot run without a new
  /// factory. A dep whose exports the client keeps stops the walk. A dep the client holds a
  /// current factory of is walked through but not carried. `walk_from` modules are never
  /// carried. See internal-docs/hmr/design.md, principle 7.
  fn collect_unheld_sync_deps(
    &self,
    walk_from: &[ModuleIdx],
    follow_dynamic_of: Option<ModuleIdx>,
    client: &ClientView<'_>,
    out: &mut FxIndexSet<ModuleIdx>,
  ) {
    let modules = &self.module_table().modules;
    let mut visited = walk_from.iter().copied().collect::<FxHashSet<_>>();
    let mut to_walk = walk_from.to_vec();
    let mut to_sort = Vec::new();

    loop {
      while let Some(module_idx) = to_sort.pop() {
        if !visited.insert(module_idx) {
          continue;
        }
        let Module::Normal(module) = &modules[module_idx] else {
          continue;
        };
        let stable_id = module.stable_id.as_str();
        if client.keeps_exports(stable_id) {
          continue;
        }
        if !client.holds_current(stable_id) {
          out.insert(module_idx);
        }
        to_walk.push(module_idx);
      }

      let Some(module_idx) = to_walk.pop() else {
        break;
      };
      let Module::Normal(module) = &modules[module_idx] else {
        continue;
      };
      for rec in &module.import_records {
        // The proxy entry's fetched template reaches the real module through `import()`.
        let follow = rec.kind.is_static()
          || (Some(module_idx) == follow_dynamic_of && rec.kind == ImportKind::DynamicImport);
        if follow && let Some(dep_idx) = rec.resolved_module {
          to_sort.push(dep_idx);
        }
      }
    }
  }
}

/// The catch-up statement for the client `have`: `None` when it is up to date, and the reload
/// reason when the session cannot serve it.
fn catch_up_statement(session: &HmrSession, have: &ClientHave) -> Result<Option<String>, String> {
  match session.catch_up(have) {
    HmrCatchUp::Reload { reason } => Err(reason),
    HmrCatchUp::UpToDate => Ok(None),
    HmrCatchUp::Behind { missed } => Ok(Some(render_catch_up(&missed))),
  }
}

/// The statement that tells a client behind the session about the updates it missed, oldest
/// first. Each entry acts like the push the client did not get:
/// `__rolldown_payload__.catchUp([{gen:4,changedIds:["a.js"],staleIds:["a.js","x.js"]}]);`.
/// `changedIds` is left out when it is empty.
fn render_catch_up(missed: &[HmrRingEntry]) -> String {
  let push_ids = |source: &mut String, ids: &[ArcStr]| {
    source.push('[');
    for (i, id) in ids.iter().enumerate() {
      if i > 0 {
        source.push(',');
      }
      source.push_str(&json_escape_simd::escape(id));
    }
    source.push(']');
  };
  let mut source = String::from("__rolldown_payload__.catchUp([");
  for (i, entry) in missed.iter().enumerate() {
    if i > 0 {
      source.push(',');
    }
    source.push_str("{gen:");
    source.push_str(itoa::Buffer::new().format(entry.generation));
    if !entry.changed_ids.is_empty() {
      source.push_str(",changedIds:");
      push_ids(&mut source, &entry.changed_ids);
    }
    source.push_str(",staleIds:");
    push_ids(&mut source, &entry.stale_ids);
    source.push('}');
  }
  source.push_str("]);");
  source
}

#[cfg(test)]
mod tests {
  use rolldown_common::HmrRingEntry;

  use super::{is_hidden_from_hot_update_hook, render_catch_up};

  #[test]
  fn hidden_ids_cover_runtime_and_lazy_proxy_modules() {
    assert!(is_hidden_from_hot_update_hook(rolldown_common::RUNTIME_MODULE_KEY));
    assert!(is_hidden_from_hot_update_hook("/app/main.js?rolldown-lazy=1"));
    assert!(!is_hidden_from_hot_update_hook("/app/main.js"));
    assert!(!is_hidden_from_hot_update_hook("\0virtual:team"));
  }

  #[test]
  fn catch_up_leaves_out_empty_changed_ids() {
    let missed = [
      HmrRingEntry { generation: 4, changed_ids: vec![], stale_ids: vec!["x.js".into()] },
      HmrRingEntry {
        generation: 5,
        changed_ids: vec!["b.js".into()],
        stale_ids: vec!["b.js".into(), "a.js".into()],
      },
    ];
    assert_eq!(
      render_catch_up(&missed),
      r#"__rolldown_payload__.catchUp([{gen:4,staleIds:["x.js"]},{gen:5,changedIds:["b.js"],staleIds:["b.js","a.js"]}]);"#
    );
  }
}
