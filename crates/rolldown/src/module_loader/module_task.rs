use std::sync::Arc;

use arcstr::ArcStr;
use oxc::span::Span;

use rolldown_common::{
  EcmaViewMeta, FlatOptions, ImportKind, InvalidWasmModule, ModuleId, ModuleIdx, ModuleInfo,
  ModuleInfoSideEffects, ModuleLoaderMsg, ModuleType, NormalModule, NormalModuleTaskResult,
  ResolvedId, SourceMapGenMsg, SourcemapChainElement, StrOrBytes, UnsupportedWasmSourcePhase,
  WatchPath, side_effects::HookSideEffects, try_extract_lazy_barrel_info,
};
use rolldown_error::{
  BuildDiagnostic, BuildResult, DiagnosticOptions, EventKindSwitcher,
  ExternalModuleConflictImporter, UnloadableDependencyContext, downcast_napi_error_diagnostics,
};
use rolldown_plugin::{
  FileStamp, ModuleCacheRecorder, RecordedAction, RecordedEffects, SharedModuleCacheRecorder,
  TransformDependencyObserver,
};
use rolldown_utils::ecmascript::legitimize_identifier_name;
use rolldown_utils::indexmap::FxIndexSet;

use rolldown_fs::FileSystem;
use rolldown_plugin::ContextLoadProgress;

use crate::{
  ecmascript::ecma_module_view_factory::{
    CreateEcmaViewReturn, create_ecma_view, declared_side_effects_without_hook,
  },
  persistent_cache::{
    DependencyStateReader, ModuleKey, ScanCacheSession,
    saved_result::{SavedResolve, SavedResult},
  },
  types::module_factory::{CreateModuleContext, CreateModuleViewArgs},
  utils::{
    load_source::{emit_new_url_asset, input_sourcemap_url, load_input_sourcemap, load_source},
    transform_source::transform_source,
  },
};

use super::{
  resolve_utils::{
    DependencyCache, RestoredResolveMap, resolve_dependencies, restore_resolved_ids,
  },
  source_phase,
  task_context::{TaskContext, TaskMessageGuard},
};

pub struct ModuleTaskOwner {
  source: ArcStr,
  importer_id: ArcStr,
  /// The module id of the importer. `importer_id` is its stable id.
  importer_module_id: ArcStr,
  importee_span: Span,
}

impl ModuleTaskOwner {
  pub fn new(normal_module: &NormalModule, importee_span: Span) -> Self {
    Self {
      source: normal_module.source.clone(),
      importer_id: normal_module.stable_id.as_arc_str().clone(),
      importer_module_id: normal_module.id.as_arc_str().clone(),
      importee_span,
    }
  }

  pub fn to_external_conflict_importer(&self) -> ExternalModuleConflictImporter {
    ExternalModuleConflictImporter {
      source: self.source.clone(),
      importer_id: self.importer_id.clone(),
      importee_span: self.importee_span,
    }
  }
}

/// A copy of the state of a module after `transform`. The persistent cache saves it once the
/// module task succeeds.
struct StateAfterTransform {
  source: StrOrBytes,
  module_type: ModuleType,
  sourcemap_chain: Vec<SourcemapChainElement>,
  declared_module_size: Option<usize>,
  is_read_from_disk: bool,
  /// The number of actions that `load` and `transform` recorded. The actions after this number
  /// come from the resolve hooks.
  action_count: usize,
}

#[derive(Default)]
struct CacheLookup {
  /// The module key. `None` when the module cannot get a saved result.
  key: Option<u128>,
  /// The file contents that were read to make the key.
  contents: Option<Vec<u8>>,
  saved: Option<(SavedResult, RestoredResolveMap)>,
}

pub struct ModuleTask<Fs: FileSystem + Clone + 'static> {
  ctx: Arc<TaskContext<Fs>>,
  module_idx: ModuleIdx,
  resolved_id: ResolvedId,
  owner: Option<ModuleTaskOwner>,
  is_user_defined_entry: bool,
  flat_options: FlatOptions,
  magic_string_tx: Option<std::sync::mpsc::Sender<SourceMapGenMsg>>,
  create_js_module_options: bool,
}

impl<Fs: FileSystem + Clone + 'static> ModuleTask<Fs> {
  #[expect(clippy::too_many_arguments)]
  pub fn new(
    ctx: Arc<TaskContext<Fs>>,
    idx: ModuleIdx,
    resolved_id: ResolvedId,
    owner: Option<ModuleTaskOwner>,
    is_user_defined_entry: bool,
    flat_options: FlatOptions,
    magic_string_tx: Option<std::sync::mpsc::Sender<SourceMapGenMsg>>,
    create_js_module_options: bool,
  ) -> Self {
    Self {
      ctx,
      module_idx: idx,
      resolved_id,
      owner,
      is_user_defined_entry,
      flat_options,
      magic_string_tx,
      create_js_module_options,
    }
  }

  #[tracing::instrument(name="NormalModuleTask::run", level = "trace", skip_all, fields(module_id = %self.resolved_id.id))]
  pub async fn run(self) {
    let guard = TaskMessageGuard::new(&self.ctx, self.resolved_id.id.clone());
    let mut warnings = vec![];
    if let Err(errs) = self.run_inner(&mut warnings).await {
      self
        .ctx
        .plugin_driver
        .mark_context_load_progress(self.resolved_id.id.clone(), ContextLoadProgress::Completed);
      // The send fails only when the build was dropped before this task finished.
      // Then nothing reads the result, so ignore the error.
      let _ = self.ctx.tx.unbounded_send(ModuleLoaderMsg::BuildErrors {
        errors: errs.into_vec().into_boxed_slice(),
        warnings,
      });
    }
    guard.mark_sent();
  }

  #[expect(clippy::too_many_lines)]
  async fn run_inner(&self, warnings: &mut Vec<BuildDiagnostic>) -> BuildResult<()> {
    let id = self.resolved_id.id.clone();

    // Before anything reads the file: the persistent cache reads it for the module key, and a
    // `load` hook can read it long before it returns.
    let read_stamp = self.stamp_module_file();

    let cache = self.ctx.persistent_cache.clone();
    let CacheLookup { key: cache_key, contents: preloaded, saved: saved_result } =
      self.lookup_saved_result(cache.as_deref()).await;

    let saved_own_meta =
      saved_result.as_ref().map(|(saved, _)| &saved.js_meta).filter(|meta| !meta.is_empty());
    if self.create_js_module_options || saved_own_meta.is_some() {
      self.ctx.create_js_module_options(&self.resolved_id, saved_own_meta).await?;
    }

    let side_effects_without_hook =
      declared_side_effects_without_hook(&self.ctx.options, &self.resolved_id);
    // `getModuleInfo` shows the declared value from the start, so `load` already sees it, as in
    // Rollup.
    self.ctx.set_module_info(ModuleInfo::placeholder(
      id.clone(),
      self.is_user_defined_entry,
      Some(ModuleInfoSideEffects {
        decided: self.resolved_id.side_effects.map(HookSideEffects::declared),
        without_hook: side_effects_without_hook,
      }),
    ));

    let cache_recorder =
      (cache_key.is_some() && saved_result.is_none()).then(|| self.new_cache_recorder());

    let mut sourcemap_chain = vec![];
    // Do not take the value out: `resolved_id` becomes `originative_resolved_id`, and a refetch
    // (for example in the HMR stage) loads the module from it again.
    let mut hook_side_effects = self.resolved_id.side_effects;
    let mut declared_module_size = None;
    let mut saved_resolves = None;
    let mut saved_resolve_actions = None;
    let (source, module_type, is_read_from_disk) = if let Some((mut saved, resolved)) = saved_result
    {
      saved_resolves = Some(resolved);
      saved_resolve_actions = Some(std::mem::take(&mut saved.resolve_actions));
      self
        .reuse_saved_result(
          saved,
          &mut sourcemap_chain,
          &mut hook_side_effects,
          &mut declared_module_size,
          read_stamp,
        )
        .await?
    } else {
      self
        .load_source(
          &mut sourcemap_chain,
          &mut hook_side_effects,
          &mut declared_module_size,
          self.magic_string_tx.clone(),
          cache_recorder.as_ref(),
          preloaded,
          read_stamp,
        )
        .await?
    };

    // After the transform hooks, the chain is read only when sourcemaps are rendered.
    // Incremental builds keep it.
    let keep_sourcemap_chain = self.ctx.options.is_sourcemap_enabled()
      || self.ctx.options.experimental.is_incremental_build_enabled();

    let state_to_save = cache_recorder.as_ref().map(|recorder| StateAfterTransform {
      source: source.clone(),
      module_type: module_type.clone(),
      sourcemap_chain: if keep_sourcemap_chain {
        sourcemap_chain.clone()
      } else {
        std::mem::take(&mut sourcemap_chain)
      },
      declared_module_size,
      is_read_from_disk,
      action_count: recorder.action_count(),
    });

    if !keep_sourcemap_chain {
      // `clear` would keep the buffer, and the module stores this `Vec`.
      drop(std::mem::take(&mut sourcemap_chain));
    }

    let stable_id = id.stabilize(&self.ctx.options.cwd);

    if matches!(module_type, ModuleType::Css) {
      Err(BuildDiagnostic::unsupported_feature(
        match &source { StrOrBytes::Bytes(_) => ArcStr::new(), StrOrBytes::Str(s) => s.into() },
        id.as_arc_str().clone(),
        Span::empty(0),
        "Bundling CSS is no longer supported (experimental support has been removed). See https://github.com/rolldown/rolldown/issues/4271 for details.".to_string())
      )?;
    }

    let CreateEcmaViewReturn { ecma_view, mut ecma_related, raw_import_records, tla_keyword_span } =
      create_ecma_view(
        &mut CreateModuleContext {
          stable_id: &stable_id,
          module_idx: self.module_idx,
          plugin_driver: &self.ctx.plugin_driver,
          resolved_id: &self.resolved_id,
          options: &self.ctx.options,
          warnings,
          module_type: module_type.clone(),
          replace_global_define_config: self.ctx.meta.replace_global_define_config.as_ref(),
          flat_options: self.flat_options,
        },
        CreateModuleViewArgs { source, sourcemap_chain, hook_side_effects, declared_module_size },
      )
      .await?;

    let repr_name = self.resolved_id.id.representative_name();
    let repr_name = legitimize_identifier_name(&repr_name).into_owned();

    let mut module = NormalModule {
      repr_name,
      stable_id,
      id,
      debug_id: self.resolved_id.output_debug_id(&self.ctx.options.cwd),
      idx: self.module_idx,
      exec_order: u32::MAX,
      module_type: module_type.clone(),
      ecma_view,
      originative_resolved_id: self.resolved_id.clone(),
    };

    // Discover input maps after the hooks and outside the persistent transform cache. A plugin
    // map takes precedence, and the sidecar can change without the module changing.
    if is_read_from_disk
      && self.ctx.options.is_sourcemap_enabled()
      && module.ecma_view.sourcemap_chain.is_empty()
      && matches!(module_type, ModuleType::Js | ModuleType::Jsx | ModuleType::Ts | ModuleType::Tsx)
      && let Some(url) = input_sourcemap_url(&module.source, &ecma_related.ast.program().comments)
      && let Some(map) = load_input_sourcemap(
        url,
        &module.id,
        self.module_idx,
        &self.ctx.plugin_driver,
        self.ctx.fs.clone(),
      )
      .await
    {
      Arc::make_mut(&mut module.ecma_view.sourcemap_chain).push(SourcemapChainElement::Load(map));
    }

    // A `this.load` without `resolveDependencies` returns here, before the imports are
    // resolved, so its module info has no imported ids yet.
    self.ctx.set_module_info(module.to_module_info(
      Some(&raw_import_records),
      self.is_user_defined_entry,
      Some(ModuleInfoSideEffects {
        decided: hook_side_effects.map(HookSideEffects::declared),
        without_hook: side_effects_without_hook,
      }),
    ));
    self
      .ctx
      .plugin_driver
      .mark_context_load_progress(module.id.clone(), ContextLoadProgress::Parsed);

    let dependency_cache =
      DependencyCache::new(saved_resolves.as_ref(), cache_recorder.as_ref(), cache.as_deref());
    let (mut resolved_deps, resolves_to_save) = resolve_dependencies(
      &self.resolved_id,
      &self.ctx.options,
      &self.ctx.resolver,
      &self.ctx.plugin_driver,
      &raw_import_records,
      module.ecma_view.source.clone(),
      warnings,
      dependency_cache,
    )
    .await?;

    if let Some(actions) = saved_resolve_actions {
      // A `transform_ast` hook must not see what a resolve hook did: without the cache, the
      // resolve hooks run after it.
      self.ctx.plugin_driver.replay_cache_actions(self.module_idx, actions).await?;
    }

    if let (Some(cache), Some(key), Some(recorder), Some(state)) =
      (&cache, cache_key, &cache_recorder, state_to_save)
    {
      self.save_to_cache(cache, key, recorder, state, resolves_to_save);
    }

    // A `new URL()` target is not loaded as a module: its file is copied as an asset.
    // See internal-docs/plugin-asset-module/implementation.md.
    for reference in module.ecma_view.new_url_references.values_mut() {
      let resolved_id = &resolved_deps[reference.import_record_idx];
      reference.file_ref = emit_new_url_asset(
        &self.ctx.plugin_driver,
        &self.ctx.options,
        self.module_idx,
        resolved_id,
        self.ctx.fs.clone(),
      )
      .await
      .map_err(|err| {
        downcast_napi_error_diagnostics(err).unwrap_or_else(|e| {
          BuildDiagnostic::unloadable_dependency(
            resolved_id.debug_id(self.ctx.options.cwd.as_path()).into(),
            Some(UnloadableDependencyContext {
              source: module.ecma_view.source.clone(),
              importer_id: module.stable_id.as_arc_str().clone(),
              importee_span: raw_import_records[reference.import_record_idx].state.span,
            }),
            e.to_string().into(),
          )
        })
      })?;
    }

    // A source phase import of a bundled `.wasm` file imports the module that holds its source,
    // not the file itself. See internal-docs/source-phase-imports/implementation.md.
    for (record, info) in raw_import_records.iter().zip(resolved_deps.iter_mut()) {
      if record.is_source_phase()
        && !info.external.is_external()
        && source_phase::has_bundled_source(info.id.raw_id())
      {
        info.id = ModuleId::new_source_phase(&info.id, &info.attributes);
      }
    }

    if source_phase::is_builtin_external_wasm_source_wrapper(
      &module,
      &mut ecma_related.ast,
      &raw_import_records,
      &resolved_deps,
      hook_side_effects,
      &self.ctx.plugin_driver.file_emitter,
      &self.ctx.options,
    ) {
      module.ecma_view.meta.insert(EcmaViewMeta::BuiltinWasmSourceWrapper);
    }

    let mut static_ids = FxIndexSet::default();
    let mut dynamic_ids = FxIndexSet::default();
    for (record, info) in raw_import_records.iter().zip(&resolved_deps) {
      match record.kind {
        ImportKind::Import | ImportKind::Require => {
          static_ids.insert(info.id.clone());
        }
        ImportKind::NewUrl | ImportKind::HotAccept => {}
        ImportKind::DynamicImport => {
          dynamic_ids.insert(info.id.clone());
        }
        // for a none css module, we should not have `at-import` or `url-import`
        ImportKind::AtImport | ImportKind::UrlImport => unreachable!(),
      }
    }

    module.ecma_view.imported_ids = static_ids.into_iter().collect();
    module.ecma_view.dynamically_imported_ids = dynamic_ids.into_iter().collect();

    // Build lazy barrel info if the experimental flag is enabled
    let barrel_info = if self.flat_options.is_lazy_barrel_enabled() {
      try_extract_lazy_barrel_info(&module.ecma_view, &raw_import_records)
    } else {
      None
    };

    // Eagerly resolving every import in a giant barrel is a known bottleneck.
    // The threshold targets only the real outliers (large icon packs); normal
    // component and utility barrels stay well below it.
    if barrel_info.is_some()
      && self.ctx.options.checks.contains(EventKindSwitcher::LargeBarrelModules)
    {
      const LARGE_BARREL_IMPORT_THRESHOLD: usize = 5000;
      let import_record_count = raw_import_records.len();
      if import_record_count > LARGE_BARREL_IMPORT_THRESHOLD {
        if let Some(on_log) = self.ctx.options.on_log.as_ref() {
          let event =
            BuildDiagnostic::large_barrel_modules(module.id.to_string(), import_record_count)
              .with_severity(rolldown_error::Severity::Info)
              .to_diagnostic_with(&DiagnosticOptions { cwd: self.ctx.options.cwd.clone() });
          on_log
            .call(
              rolldown_common::LogLevel::Info,
              rolldown_common::Log {
                message: event.to_stderr_string(),
                id: Some(module.id.to_string()),
                code: Some(event.kind()),
                ..Default::default()
              },
            )
            .await?;
        }
      }
    }

    // Resolution fills in the outgoing edges of the snapshot published just after parsing.
    // See internal-docs/bundler-data-lifecycle/implementation.md.
    let side_effects = Some(ModuleInfoSideEffects {
      decided: hook_side_effects.map(HookSideEffects::declared),
      without_hook: side_effects_without_hook,
    });
    let module_info = {
      let mut entry =
        self.ctx.plugin_driver.module_infos.entry(module.id.as_arc_str().clone()).or_insert_with(
          || {
            Arc::new(module.to_module_info(
              Some(&raw_import_records),
              self.is_user_defined_entry,
              side_effects,
            ))
          },
        );
      let info = Arc::make_mut(entry.value_mut());
      info.is_entry |= self.ctx.late_entries.contains(&module.id);
      info.side_effects = side_effects;
      info.imported_ids = module.ecma_view.imported_ids.clone();
      info.dynamically_imported_ids = module.ecma_view.dynamically_imported_ids.clone();
      Arc::clone(entry.value())
    };
    self.ctx.plugin_driver.module_parsed(module_info, &module).await?;
    self
      .ctx
      .plugin_driver
      .mark_context_load_progress(module.id.clone(), ContextLoadProgress::Completed);

    let result = ModuleLoaderMsg::NormalModuleDone(Box::new(NormalModuleTaskResult {
      module: module.into(),
      ecma_related,
      resolved_deps,
      raw_import_records,
      warnings: std::mem::take(warnings),
      barrel_info,
      tla_keyword_span,
    }));

    // The send fails only when the build was dropped before this task finished.
    // Then nothing reads the result, so ignore the error.
    let _ = self.ctx.tx.unbounded_send(result);

    Ok(())
  }

  /// Watches the module file, the tsconfig that governs the module, and the files that tsconfig
  /// extends. The module file is watched when Rolldown read it from disk, or when a `load` hook
  /// gave the code and the module id is the path of a file: the hook result goes stale when the
  /// file changes.
  /// The tsconfig files are also transform dependencies: they affect `resolveId` and the
  /// `transform` hooks, which a restart with the persistent cache skips. This is done also
  /// without the cache, so that a build with the cache watches the same files as one without it.
  /// `records` is true when the task records its hooks to save a result. `has_module_key` is true
  /// when the persistent cache made a module key, which it does only for a file. `read_stamp` is
  /// the stamp `stamp_module_file` took before the file was read.
  /// See internal-docs/watch-mode/implementation.md.
  fn watch_module_files(
    &self,
    is_read_from_disk: bool,
    records: bool,
    has_module_key: bool,
    read_stamp: Option<FileStamp>,
  ) {
    if is_read_from_disk || self.is_file_path_id() {
      let watch_id = self.module_file_watch_id();
      let watch_files = &self.ctx.plugin_driver.watch_files;
      if let Some(stamp @ FileStamp::File { .. }) = read_stamp {
        watch_files.insert_with_stamp(watch_id, stamp);
      } else if is_read_from_disk || has_module_key {
        watch_files.insert(watch_id);
      } else {
        // Checked when the watch files are read, so a build that nothing watches makes no stat.
        watch_files.insert_if_file(watch_id);
      }
    }
    for tsconfig_path in self.governing_tsconfig_files() {
      if records && let Some(session) = &self.ctx.persistent_cache {
        session.register_dependency(&self.ctx.fs, self.resolved_id.id.as_arc_str(), &tsconfig_path);
      }
      if !self.ctx.plugin_driver.watch_files.contains(&tsconfig_path) {
        self.ctx.plugin_driver.watch_files.insert(tsconfig_path.clone());
      }
      self.ctx.plugin_driver.add_transform_dependency(
        self.module_idx,
        WatchPath::new(tsconfig_path.as_str(), &self.ctx.options.cwd),
      );
    }
  }

  /// The module id without import attributes.
  fn module_file_watch_id(&self) -> ArcStr {
    let raw_id = self.resolved_id.id.raw_id();
    if raw_id.len() == self.resolved_id.id.as_str().len() {
      self.resolved_id.id.as_arc_str().clone()
    } else {
      raw_id.into()
    }
  }

  /// The stamp of the module file before the task reads it, if the watch files keep stamps and
  /// the id names a file. See `WatchFiles::stamp`.
  fn stamp_module_file(&self) -> Option<FileStamp> {
    if !self.is_file_path_id() {
      return None;
    }
    self.ctx.plugin_driver.watch_files.stamp(self.module_file_watch_id().as_str())
  }

  /// Whether the module id, without import attributes, is an absolute path, so it may name a file.
  /// An id with a `?` is left out: a query names another module than the file, and whether
  /// `a.svg?raw` follows `a.svg` is the open question in
  /// https://github.com/rolldown/rolldown/issues/10962.
  fn is_file_path_id(&self) -> bool {
    self.resolved_id.id.as_path().is_some() && !self.resolved_id.id.raw_id().contains('?')
  }

  async fn lookup_saved_result(&self, cache: Option<&ScanCacheSession>) -> CacheLookup {
    let Some(cache) = cache else { return CacheLookup::default() };
    let Some(ModuleKey { key, contents }) =
      cache.module_key(&self.ctx.fs, &self.resolved_id.id).await
    else {
      return CacheLookup::default();
    };
    let saved = if cache.reads_saved_results() {
      cache.lookup(&self.ctx.fs, key).await.and_then(|mut saved| {
        // A saved result is reused as a whole or not at all.
        let resolved = restore_resolved_ids(
          std::mem::take(&mut saved.resolved),
          &self.ctx.resolver,
          &self.ctx.fs,
          cache,
        )?;
        Some((saved, resolved))
      })
    } else {
      None
    };
    CacheLookup { key: Some(key), contents, saved }
  }

  /// The saved result replaces `load`, `transform` and `resolveId`.
  async fn reuse_saved_result(
    &self,
    saved: SavedResult,
    sourcemap_chain: &mut Vec<SourcemapChainElement>,
    hook_side_effects: &mut Option<HookSideEffects>,
    declared_module_size: &mut Option<usize>,
    read_stamp: Option<FileStamp>,
  ) -> BuildResult<(StrOrBytes, ModuleType, bool)> {
    self.ctx.plugin_driver.replay_cache_actions(self.module_idx, saved.actions).await?;
    if let Some(v) = saved.hook_side_effects {
      self.ctx.plugin_driver.set_hook_side_effects(&self.resolved_id.id, *hook_side_effects, v);
      *hook_side_effects = Some(v);
    }
    *sourcemap_chain = saved.sourcemap_chain;
    *declared_module_size = saved.declared_module_size;
    self.watch_module_files(saved.is_read_from_disk, false, true, read_stamp);
    Ok((saved.source, saved.module_type, saved.is_read_from_disk))
  }

  fn new_cache_recorder(&self) -> SharedModuleCacheRecorder {
    let observer = self.ctx.persistent_cache.as_ref().map(|session| {
      Arc::new(DependencyStateReader { session: Arc::clone(session), fs: self.ctx.fs.clone() })
        as Arc<dyn TransformDependencyObserver>
    });
    Arc::new(ModuleCacheRecorder::new(self.resolved_id.id.as_arc_str().clone(), observer))
  }

  fn governing_tsconfig_files(&self) -> Vec<ArcStr> {
    self
      .resolved_id
      .id
      .as_path()
      .map(|path| self.ctx.options.transform_options.discover_tsconfig_files(path))
      .unwrap_or_default()
  }

  fn save_to_cache(
    &self,
    cache: &ScanCacheSession,
    key: u128,
    recorder: &ModuleCacheRecorder,
    state: StateAfterTransform,
    resolved: Vec<SavedResolve>,
  ) {
    if !recorder.is_cacheable() {
      tracing::debug!(
        module = %self.resolved_id.id,
        reason = recorder.not_cacheable_reason().as_deref().unwrap_or_default(),
        "the persistent cache saves no result for the module",
      );
      return;
    }
    let StateAfterTransform {
      source,
      module_type,
      sourcemap_chain,
      declared_module_size,
      is_read_from_disk,
      action_count,
    } = state;
    let RecordedEffects { mut actions, hook_side_effects, js_meta } = recorder.take_effects();
    let resolve_actions = actions.split_off(action_count.min(actions.len()));
    let mut dependencies: Vec<String> = actions
      .iter()
      .chain(&resolve_actions)
      .filter_map(|action| match action {
        RecordedAction::TransformDependency(path) => Some(path.to_string()),
        _ => None,
      })
      .collect();
    dependencies.extend(self.governing_tsconfig_files().iter().map(ToString::to_string));
    // A `load` hook reads the module file by itself, after Rolldown read it for the module key.
    let module_file = (!is_read_from_disk).then(|| self.resolved_id.id.raw_id().to_string());
    let saved = SavedResult {
      source,
      module_type,
      hook_side_effects,
      js_meta,
      sourcemap_chain,
      declared_module_size,
      is_read_from_disk,
      resolved,
      actions,
      resolve_actions,
    };
    cache.save(self.resolved_id.id.as_arc_str(), key, dependencies, module_file, &saved);
  }

  #[tracing::instrument(level = "debug", skip_all)]
  #[expect(clippy::too_many_arguments)]
  async fn load_source(
    &self,
    sourcemap_chain: &mut Vec<SourcemapChainElement>,
    hook_side_effects: &mut Option<rolldown_common::side_effects::HookSideEffects>,
    declared_module_size: &mut Option<usize>,
    magic_string_tx: Option<std::sync::mpsc::Sender<SourceMapGenMsg>>,
    cache_recorder: Option<&SharedModuleCacheRecorder>,
    preloaded: Option<Vec<u8>>,
    read_stamp: Option<FileStamp>,
  ) -> BuildResult<(StrOrBytes, ModuleType, bool)> {
    let mut is_read_from_disk = true;
    let result = load_source(
      &self.ctx.plugin_driver,
      &self.resolved_id,
      self.ctx.fs.clone(),
      sourcemap_chain,
      hook_side_effects,
      declared_module_size,
      &self.ctx.options,
      &mut is_read_from_disk,
      self.module_idx,
      cache_recorder,
      preloaded,
    )
    .await;
    // Add watch files as early as possible, so that a rebuild can recover from build errors.
    // Without a saved result, the task records exactly when the cache made a module key.
    let records = cache_recorder.is_some();
    self.watch_module_files(is_read_from_disk, records, records, read_stamp);
    let (source, mut module_type) = result.map_err(|err| {
      downcast_napi_error_diagnostics(err).unwrap_or_else(|e| {
        // The builtin source phase loader rejects a strategy that cannot work in the output.
        // Report the reason at the import. See internal-docs/source-phase-imports/implementation.md.
        let message = match e.downcast_ref::<UnsupportedWasmSourcePhase>() {
          Some(unsupported) => {
            if let Some(owner) = &self.owner {
              return BuildDiagnostic::source_phase_format_unsupported(
                owner.importer_module_id.clone(),
                owner.source.clone(),
                owner.importee_span,
                unsupported.to_string(),
              );
            }
            unsupported.to_string()
          }
          // `to_string()` shows only the `CausedPlugin` context, so take the message of the type.
          None => match e.downcast_ref::<InvalidWasmModule>() {
            Some(invalid) => invalid.to_string(),
            None => e.to_string(),
          },
        };
        BuildDiagnostic::unloadable_dependency(
          self.resolved_id.debug_id(self.ctx.options.cwd.as_path()).into(),
          self.owner.as_ref().map(|owner| UnloadableDependencyContext {
            source: owner.source.clone(),
            importer_id: owner.importer_id.clone(),
            importee_span: owner.importee_span,
          }),
          message.into(),
        )
      })
    })?;
    let source = match source {
      StrOrBytes::Str(source) => {
        if self.ctx.plugin_driver.order_by_transform_meta.is_empty() {
          source.into()
        } else {
          // Run plugin transform.
          let source = transform_source(
            &self.ctx.plugin_driver,
            &self.resolved_id,
            self.module_idx,
            source,
            sourcemap_chain,
            hook_side_effects,
            declared_module_size,
            &mut module_type,
            magic_string_tx,
            cache_recorder,
          )
          .await?;
          source.into()
        }
      }
      StrOrBytes::Bytes(_) => source,
    };
    if let ModuleType::Custom(_) = module_type {
      // TODO: should provide some diagnostics for user how they should handle the module type.
      // e.g.
      // sass -> recommended npm install `sass` etc
      Err(anyhow::anyhow!(
        "`{}` is not specified module type,  rolldown can't handle this asset correctly. Please use the load/transform hook to transform the resource",
        self.resolved_id.id
      ))?;
    }
    Ok((source, module_type, is_read_from_disk))
  }
}
