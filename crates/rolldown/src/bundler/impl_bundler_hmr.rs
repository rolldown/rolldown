#[cfg(feature = "experimental")]
use super::Bundler;
#[cfg(feature = "experimental")]
use crate::hmr::hmr_stage::{HmrStage, HmrStageInput};
#[cfg(feature = "experimental")]
use arcstr::ArcStr;
#[cfg(feature = "experimental")]
use rolldown_common::WatcherChangeKind;
#[cfg(feature = "experimental")]
use rolldown_common::{
  ClientHmrInput, ClientHmrUpdate, HmrLazyChunkOutput, HmrStampTable, ImportKind, Module, Output,
};
#[cfg(feature = "experimental")]
use rolldown_error::BuildResult;
#[cfg(feature = "experimental")]
use rolldown_utils::indexmap::FxIndexMap;
#[cfg(feature = "experimental")]
use rustc_hash::{FxHashMap, FxHashSet};
#[cfg(feature = "experimental")]
use std::sync::{Arc, atomic::AtomicU32};

#[cfg(feature = "experimental")]
impl Bundler {
  #[tracing::instrument(level = "debug", skip_all)]
  /// `last_build_errored` disables the unchanged-output suppression: a recovery
  /// that rebuilds byte-identical output must still reach clients stuck on the
  /// error — see `HmrStage::compute_hmr_update_for_file_changes`.
  pub async fn compute_hmr_update_for_file_changes(
    &mut self,
    changed_file_paths: &FxIndexMap<String, WatcherChangeKind>,
    clients: &[ClientHmrInput<'_>],
    stamp_table: &mut HmrStampTable,
    next_hmr_patch_id: Arc<AtomicU32>,
    last_build_errored: bool,
    hot_update_hook_enabled: bool,
  ) -> BuildResult<Vec<ClientHmrUpdate>> {
    let mut scan_warnings_outcome = crate::HmrScanWarningsOutcome::NotEmitted;
    self
      .compute_hmr_update_for_file_changes_with_outcome(
        changed_file_paths,
        clients,
        stamp_table,
        next_hmr_patch_id,
        last_build_errored,
        hot_update_hook_enabled,
        &mut scan_warnings_outcome,
      )
      .await
  }

  #[tracing::instrument(level = "debug", skip_all)]
  #[expect(clippy::too_many_arguments)]
  pub async fn compute_hmr_update_for_file_changes_with_outcome(
    &mut self,
    changed_file_paths: &FxIndexMap<String, WatcherChangeKind>,
    clients: &[ClientHmrInput<'_>],
    stamp_table: &mut HmrStampTable,
    next_hmr_patch_id: Arc<AtomicU32>,
    last_build_errored: bool,
    hot_update_hook_enabled: bool,
    scan_warnings_outcome: &mut crate::HmrScanWarningsOutcome,
  ) -> BuildResult<Vec<ClientHmrUpdate>> {
    // HMR partial scans use the shared rayon pool without passing through
    // `BundleFactory::build_bundle`; wait for any deferred drops here too.
    crate::utils::defer_drop::drain();
    let _activity = crate::utils::build_activity::BuildActivity::enter();
    self.hmr_merged_modules.clear();

    let Some(plugin_driver) = self.last_bundle_handle.as_ref().map(|ctx| &ctx.plugin_driver) else {
      return Err(anyhow::format_err!(
        "HMR requires to run at least one bundle before invalidation"
      ))?;
    };
    let mut hmr_stage = HmrStage::new(HmrStageInput {
      fs: self.bundle_factory.fs.clone(),
      options: Arc::clone(&self.bundle_factory.options),
      resolver: Arc::clone(&self.bundle_factory.resolver),
      plugin_driver: Arc::clone(plugin_driver),
      cache: &mut self.cache,
      lost_hmr_update: &mut self.lost_hmr_update,
      merged_modules: &mut self.hmr_merged_modules,
      resend_modules: &mut self.hmr_resend_modules,
      next_hmr_patch_id,
      persistent_cache: self.bundle_factory.persistent_cache.clone(),
    });
    let result = hmr_stage
      .compute_hmr_update_for_file_changes(
        changed_file_paths,
        clients,
        stamp_table,
        last_build_errored,
        hot_update_hook_enabled,
        scan_warnings_outcome,
      )
      .await;
    if result.is_err() {
      self.hmr_merged_modules.clear();
    }
    result
  }

  /// Call after a rebuild that read again the files of the last successful
  /// `compute_hmr_update_for_file_changes`. A save that lands between the two reaches the graph
  /// only through the rebuild, so no HMR patch carried it. The modules whose source the rebuild
  /// changed go to `hmr_resend_modules`: the next HMR update that changes one of them ships it
  /// even when its output equals the graph's. See internal-docs/dev-engine/implementation.md §10.
  pub fn mark_hmr_merged_modules_read_again(&mut self) {
    let merged = std::mem::take(&mut self.hmr_merged_modules);
    let Some(snapshot) = self.cache.snapshot() else { return };
    for (id, merged) in merged {
      let read_again = self
        .cache
        .module_id_to_idx
        .get(&id)
        .and_then(|state| snapshot.module_table.modules[state.idx()].as_normal())
        .is_some_and(|module| module.ecma_view.source != merged.source);
      if read_again {
        self.hmr_resend_modules.insert(id, merged.interop);
      }
    }
  }

  /// Compute the top-level-evaluated set of the current snapshot: the modules whose
  /// evaluation is unconditionally triggered by entry-chunk top-level execution.
  /// These are the modules reachable from the user-defined entry through
  /// `ImportKind::Import` edges only — static `import` / `export … from` statements,
  /// whose init calls the renderer hoists unconditionally into the importer.
  /// Only modules in the entry's emitted static chunk closure are retained: a source
  /// import can reach a barrel whose chunk tree shaking left unloaded.
  /// See internal-docs/hmr/design.md, principle 2.
  /// `Require` and dynamic edges are excluded: a `require()` site may be
  /// conditional, so counting it could mark a module "evaluated" that never ran —
  /// the one unsafe direction. Missing a module here only costs re-shipped bytes.
  ///
  /// Values are the modules' render-time stamps at computation, so consumers
  /// compare currency with `HmrStampTable::is_stale` exactly like the ship map.
  ///
  /// Returns an empty (inert) map when there is no snapshot or when the build has
  /// several user-defined entries: the server cannot yet tell which entry a given
  /// client loaded, and a union would mark modules evaluated for clients that
  /// never loaded them.
  pub fn compute_top_level_evaluated_modules(
    &self,
    stamp_table: &HmrStampTable,
    output: &crate::BundleOutput,
  ) -> FxHashMap<ArcStr, u32> {
    let Some(snapshot) = self.cache.snapshot() else {
      return FxHashMap::default();
    };
    if snapshot.user_defined_entry_modules.len() != 1 {
      return FxHashMap::default();
    }

    let modules = &snapshot.module_table.modules;
    let entry_id = modules[*snapshot.user_defined_entry_modules.iter().next().unwrap()].id();
    let chunks = output
      .assets
      .iter()
      .filter_map(|asset| match asset {
        Output::Chunk(chunk) => Some((chunk.filename.as_str(), chunk)),
        Output::Asset(_) => None,
      })
      .collect::<FxHashMap<_, _>>();
    let mut pending = chunks
      .values()
      .copied()
      .filter(|chunk| chunk.is_entry && chunk.facade_module_id.as_ref() == Some(entry_id))
      .collect::<Vec<_>>();
    let mut loaded = FxHashSet::default();
    let mut visited = FxHashSet::default();
    while let Some(chunk) = pending.pop() {
      if !visited.insert(chunk.filename.as_str()) {
        continue;
      }
      loaded.extend(chunk.module_ids.iter().cloned());
      pending.extend(chunk.imports.iter().filter_map(|id| chunks.get(id.as_str()).copied()));
    }
    let mut evaluated = FxHashMap::default();
    let mut stack: Vec<_> = snapshot.user_defined_entry_modules.iter().copied().collect();
    while let Some(module_idx) = stack.pop() {
      let Module::Normal(module) = &modules[module_idx] else {
        continue;
      };
      let stable_id = module.stable_id.as_arc_str();
      if evaluated.contains_key(stable_id) {
        continue;
      }
      evaluated.insert(stable_id.clone(), stamp_table.render_time_stamp(stable_id.as_str()));
      for rec in &module.import_records {
        if rec.kind == ImportKind::Import
          && let Some(dep_idx) = rec.resolved_module
        {
          stack.push(dep_idx);
        }
      }
    }
    evaluated.retain(|id, _| {
      self
        .cache
        .module_idx_by_stable_id
        .get(id.as_str())
        .is_some_and(|idx| loaded.contains(modules[*idx].id()))
    });
    evaluated
  }

  /// Compile a lazy entry module and return compiled code plus the pending-payload
  /// entry the delivery-time ship-map write consumes.
  ///
  /// Serves a lazy route to a client. A first visit scans the route into the graph; a repeat
  /// visit renders it from the graph (see internal-docs/lazy-compilation/design.md, "Repeat
  /// Visits").
  ///
  /// `merged` becomes `true` once the compile merges a scan into the graph, also when a later
  /// step fails. See `HmrStage::compile_lazy_entry`.
  pub async fn compile_lazy_entry(
    &mut self,
    module_id: String,
    shipped: &FxHashMap<ArcStr, u32>,
    evaluated: &FxHashMap<ArcStr, u32>,
    stamp_table: &HmrStampTable,
    next_hmr_patch_id: Arc<AtomicU32>,
    merged: &mut bool,
  ) -> BuildResult<HmrLazyChunkOutput> {
    // HMR partial scans use the shared rayon pool without passing through
    // `BundleFactory::build_bundle`; wait for any deferred drops here too.
    crate::utils::defer_drop::drain();
    let _activity = crate::utils::build_activity::BuildActivity::enter();

    let Some(plugin_driver) = self.last_bundle_handle.as_ref().map(|ctx| &ctx.plugin_driver) else {
      panic!("Lazy compilation requires at least one bundle to be built first");
    };
    let mut hmr_stage = HmrStage::new(HmrStageInput {
      fs: self.bundle_factory.fs.clone(),
      options: Arc::clone(&self.bundle_factory.options),
      resolver: Arc::clone(&self.bundle_factory.resolver),
      plugin_driver: Arc::clone(plugin_driver),
      cache: &mut self.cache,
      lost_hmr_update: &mut self.lost_hmr_update,
      merged_modules: &mut self.hmr_merged_modules,
      resend_modules: &mut self.hmr_resend_modules,
      next_hmr_patch_id,
      persistent_cache: self.bundle_factory.persistent_cache.clone(),
    });
    hmr_stage.compile_lazy_entry(&module_id, shipped, evaluated, stamp_table, merged).await
  }
}
