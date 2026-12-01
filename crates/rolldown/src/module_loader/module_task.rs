use std::sync::Arc;

use arcstr::ArcStr;
use oxc::span::Span;

use rolldown_common::{
  FlatOptions, ImportKind, ModuleIdx, ModuleInfo, ModuleInfoSideEffects, ModuleLoaderMsg,
  ModuleType, NormalModule, NormalModuleTaskResult, ResolvedId, SourceMapGenMsg,
  SourcemapChainElement, StrOrBytes, side_effects::HookSideEffects, try_extract_lazy_barrel_info,
};
use rolldown_error::{
  BuildDiagnostic, BuildResult, DiagnosticOptions, EventKindSwitcher,
  ExternalModuleConflictImporter, UnloadableDependencyContext, downcast_napi_error_diagnostics,
};
use rolldown_utils::indexmap::FxIndexSet;

use rolldown_fs::FileSystem;
use rolldown_plugin::ContextLoadProgress;

#[cfg(not(target_family = "wasm"))]
use crate::ecmascript::ecma_module_view_factory::create_ecma_view_sync;
use crate::{
  ecmascript::ecma_module_view_factory::{
    CreateEcmaViewReturn, create_ecma_view, declared_side_effects_without_hook,
  },
  types::module_factory::{CreateModuleContext, CreateModuleViewArgs},
  utils::{load_source::load_source, transform_source::transform_source},
};

#[cfg(not(target_family = "wasm"))]
use super::resolve_utils::resolve_dependencies_sync;
use super::{
  resolve_utils::{
    is_builtin_virtual_resolve, resolve_dependencies, resolve_non_import_dependencies_sync,
  },
  task_context::{TaskContext, TaskMessageGuard},
};

pub struct ModuleTaskOwner {
  source: ArcStr,
  importer_id: ArcStr,
  importee_span: Span,
}

impl ModuleTaskOwner {
  pub fn from_parts(source: &ArcStr, importer_id: &ArcStr, importee_span: Span) -> Self {
    Self { source: source.clone(), importer_id: importer_id.clone(), importee_span }
  }

  pub fn to_external_conflict_importer(&self) -> ExternalModuleConflictImporter {
    ExternalModuleConflictImporter {
      source: self.source.clone(),
      importer_id: self.importer_id.clone(),
      importee_span: self.importee_span,
    }
  }
}

pub struct ModuleTask<Fs: FileSystem + Clone + 'static> {
  ctx: Arc<TaskContext<Fs>>,
  module_idx: ModuleIdx,
  resolved_id: ResolvedId,
  owner: Option<ModuleTaskOwner>,
  is_user_defined_entry: bool,
  /// The module is asserted to be this specific module type.
  asserted_module_type: Option<ModuleType>,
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
    assert_module_type: Option<ModuleType>,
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
      asserted_module_type: assert_module_type,
      flat_options,
      magic_string_tx,
      create_js_module_options,
    }
  }

  #[inline]
  pub fn module_id_clone(&self) -> rolldown_common::ModuleId {
    self.resolved_id.id.clone()
  }

  #[tracing::instrument(name="NormalModuleTask::run", level = "trace", skip_all, fields(module_id = %self.resolved_id.id))]
  pub async fn run(self) {
    let guard = TaskMessageGuard::new(&self.ctx, self.resolved_id.id.clone());
    if let Err(errs) = self.run_inner().await {
      self
        .ctx
        .plugin_driver
        .mark_context_load_progress(self.resolved_id.id.clone(), ContextLoadProgress::Completed);
      // The send fails only when the build was dropped before this task finished.
      // Then nothing reads the result, so ignore the error.
      let _ = self
        .ctx
        .tx
        .unbounded_send(ModuleLoaderMsg::BuildErrors(errs.into_vec().into_boxed_slice()));
    }
    guard.mark_sent();
  }

  /// Fast path for normal disk-backed JS/JSX/TS/TSX/JSON/Text modules when no async
  /// load/transform/resolve/moduleParsed hooks apply: enqueues the file read directly
  /// onto the 4-shard OS reader pool and spawns a compact single-poll synchronous
  /// continuation on completion (avoiding 24 KB async state-machine `Box::pin` copies
  /// and `oneshot` channels on `ModuleLoader::fetch_modules`).
  #[cfg(not(target_family = "wasm"))]
  #[expect(clippy::result_large_err, reason = "returns ownership of self on fallback path")]
  pub fn try_spawn_fast_disk_task(self) -> Result<(), Self> {
    if !rolldown_utils::futures::has_active_tokio_runtime() {
      return Err(self);
    }
    let raw_id = self.resolved_id.id.raw_id();
    let can_fast = !self.create_js_module_options
      && self.asserted_module_type.is_none()
      && self.ctx.can_resolve_sync
      && self.ctx.plugin_driver.order_by_transform_meta.is_empty()
      && self.ctx.plugin_driver.order_by_transform_ast_meta.is_empty()
      && !self.ctx.plugin_driver.has_module_parsed_hooks()
      && !self.ctx.options.treeshake.as_ref().is_some_and(|t| t.module_side_effects.is_fn())
      && !self.resolved_id.id.is_empty_module()
      && !self.resolved_id.id.as_str().starts_with('\0')
      && (self.resolved_id.attributes.module_type().is_some()
        || !self.ctx.options.module_types.values().any(|ty| matches!(ty, ModuleType::Asset)))
      && !self.ctx.plugin_driver.matches_any_user_load_hook(&rolldown_plugin::HookLoadArgs {
        id: &self.resolved_id.id,
        raw_id,
        attributes: &self.resolved_id.attributes,
        module_idx: self.module_idx,
        asserted_module_type: None,
      });
    if !can_fast {
      return Err(self);
    }

    let module_type = match self.resolved_id.attributes.module_type().or_else(|| {
      crate::utils::load_source::get_module_loader_from_file_extension(
        raw_id,
        &self.ctx.options.module_types,
      )
    }) {
      Some(
        ty @ (ModuleType::Js
        | ModuleType::Jsx
        | ModuleType::Ts
        | ModuleType::Tsx
        | ModuleType::Json
        | ModuleType::Text),
      ) => ty,
      None => ModuleType::Js,
      Some(_) => return Err(self),
    };

    let fs = self.ctx.fs.clone();
    let read_id = self.resolved_id.id.clone();
    let guard = TaskMessageGuard::new(&self.ctx, self.resolved_id.id.clone());
    rolldown_utils::futures::enqueue_io_then_spawn(
      move || fs.read_to_string(std::path::Path::new(read_id.raw_id())),
      move |read_res| {
        self.finish_fast_disk_task_sync(read_res, module_type, guard);
      },
    );
    Ok(())
  }

  #[cfg(not(target_family = "wasm"))]
  fn finish_fast_disk_task_sync(
    self,
    read_res: std::io::Result<String>,
    module_type: ModuleType,
    guard: TaskMessageGuard<Fs>,
  ) {
    match self.finish_fast_disk_task_inner_sync(read_res, module_type) {
      Ok(Some(cold_source)) => {
        rolldown_utils::futures::spawn_detached(async move {
          if let Err(errs) = self.run_inner_with_preloaded(cold_source).await {
            self.ctx.plugin_driver.mark_context_load_progress(
              self.resolved_id.id.clone(),
              ContextLoadProgress::Completed,
            );
            let _ = self
              .ctx
              .tx
              .unbounded_send(ModuleLoaderMsg::BuildErrors(errs.into_vec().into_boxed_slice()));
          }
          guard.mark_sent();
        });
      }
      Ok(None) => {
        guard.mark_sent();
      }
      Err(errs) => {
        self
          .ctx
          .plugin_driver
          .mark_context_load_progress(self.resolved_id.id.clone(), ContextLoadProgress::Completed);
        let _ = self
          .ctx
          .tx
          .unbounded_send(ModuleLoaderMsg::BuildErrors(errs.into_vec().into_boxed_slice()));
        guard.mark_sent();
      }
    }
  }

  #[cfg(not(target_family = "wasm"))]
  async fn run_inner_with_preloaded(&self, _unused: ()) -> BuildResult<()> {
    self.run_inner().await
  }

  #[cfg(not(target_family = "wasm"))]
  fn finish_fast_disk_task_inner_sync(
    &self,
    read_res: std::io::Result<String>,
    module_type: ModuleType,
  ) -> BuildResult<Option<()>> {
    let id = self.resolved_id.id.clone();
    let needs_module_infos = self.ctx.needs_module_infos;
    let side_effects_without_hook = needs_module_infos
      .then(|| declared_side_effects_without_hook(&self.ctx.options, &self.resolved_id));
    if let Some(side_effects_without_hook) = side_effects_without_hook {
      self.ctx.set_module_info(ModuleInfo::placeholder(
        id.clone(),
        self.is_user_defined_entry,
        Some(ModuleInfoSideEffects {
          decided: self.resolved_id.side_effects.map(HookSideEffects::declared),
          without_hook: side_effects_without_hook,
        }),
      ));
    }

    let raw_id = self.resolved_id.id.raw_id();
    let watch_id = if raw_id.len() == self.resolved_id.id.as_str().len() {
      self.resolved_id.id.as_arc_str().clone()
    } else {
      raw_id.into()
    };
    self.ctx.plugin_driver.watch_files.insert(watch_id);
    if let Some(tsconfig_path) =
      self.ctx.options.transform_options.discover_tsconfig_file(std::path::Path::new(raw_id))
      && !self.ctx.plugin_driver.watch_files.contains(&tsconfig_path)
    {
      self.ctx.plugin_driver.watch_files.insert(tsconfig_path);
    }

    let source_str = read_res.map_err(|err| {
      BuildDiagnostic::unloadable_dependency(
        self.resolved_id.debug_id(self.ctx.options.cwd.as_path()).into(),
        self.owner.as_ref().map(|owner| UnloadableDependencyContext {
          source: owner.source.clone(),
          importer_id: owner.importer_id.clone(),
          importee_span: owner.importee_span,
        }),
        err.to_string().into(),
      )
    })?;

    let stable_id = id.stabilize(&self.ctx.options.cwd);
    let hook_side_effects = self.resolved_id.side_effects;
    let mut warnings = Vec::new();
    let CreateEcmaViewReturn {
      ecma_view,
      ecma_related,
      raw_import_records,
      tla_keyword_span,
      repr_name,
    } = create_ecma_view_sync(
      &mut CreateModuleContext {
        stable_id: &stable_id,
        module_idx: self.module_idx,
        plugin_driver: &self.ctx.plugin_driver,
        resolved_id: &self.resolved_id,
        options: &self.ctx.options,
        warnings: &mut warnings,
        module_type: module_type.clone(),
        replace_global_define_config: self.ctx.meta.replace_global_define_config.clone(),
        define_leaf_needles: &self.ctx.meta.define_leaf_needles,
        flat_options: self.flat_options,
      },
      CreateModuleViewArgs {
        source: StrOrBytes::Str(source_str),
        sourcemap_chain: Vec::new(),
        hook_side_effects,
        declared_module_size: None,
      },
    )?;

    let barrel_info = if self.flat_options.is_lazy_barrel_enabled() {
      try_extract_lazy_barrel_info(&ecma_view, &raw_import_records)
    } else {
      None
    };

    let needs_large_barrel_log = barrel_info.is_some()
      && raw_import_records.len() > 5000
      && self.ctx.options.checks.contains(EventKindSwitcher::LargeBarrelModules)
      && self.ctx.options.on_log.is_some();
    let has_virtual_dep = raw_import_records
      .iter()
      .any(|d| is_builtin_virtual_resolve(d.module_request.as_str(), self.resolved_id.id.as_str()));
    if needs_large_barrel_log || has_virtual_dep {
      return Ok(Some(()));
    }

    let mut module = NormalModule {
      repr_name,
      stable_id,
      id,
      debug_id: self.resolved_id.debug_id(&self.ctx.options.cwd),
      idx: self.module_idx,
      exec_order: u32::MAX,
      module_type,
      ecma_view,
      originative_resolved_id: self.resolved_id.clone(),
    };

    if let Some(side_effects_without_hook) = side_effects_without_hook {
      self.ctx.set_module_info(module.to_module_info(
        Some(&raw_import_records),
        self.is_user_defined_entry,
        Some(ModuleInfoSideEffects {
          decided: hook_side_effects.map(HookSideEffects::declared),
          without_hook: side_effects_without_hook,
        }),
      ));
    }
    self
      .ctx
      .plugin_driver
      .mark_context_load_progress(module.id.clone(), ContextLoadProgress::Parsed);

    let defer_barrel_resolution = barrel_info.is_some()
      && !self.is_user_defined_entry
      && !self.ctx.options.experimental.vite_mode.unwrap_or_default();

    let resolved_deps = if defer_barrel_resolution {
      let deps = resolve_non_import_dependencies_sync(
        &self.resolved_id,
        &self.ctx.options,
        &self.ctx.resolver,
        &raw_import_records,
        &module.ecma_view.source,
        &mut warnings,
      )?;
      for (record, info) in raw_import_records.iter().zip(&deps) {
        if matches!(record.kind, ImportKind::HotAccept)
          && let Some(info) = info
        {
          module.ecma_view.hmr_info.deps.insert(info.id.clone());
        }
      }
      deps
    } else {
      let eager_deps = resolve_dependencies_sync(
        &self.resolved_id,
        &self.ctx.options,
        &self.ctx.resolver,
        &raw_import_records,
        &module.ecma_view.source,
        &mut warnings,
      )?;

      if needs_module_infos {
        let mut static_ids = FxIndexSet::default();
        let mut dynamic_ids = FxIndexSet::default();
        for (record, info) in raw_import_records.iter().zip(&eager_deps) {
          match record.kind {
            ImportKind::Import | ImportKind::Require | ImportKind::NewUrl => {
              static_ids.insert(info.id.clone());
            }
            ImportKind::DynamicImport => {
              dynamic_ids.insert(info.id.clone());
            }
            ImportKind::HotAccept => {
              module.ecma_view.hmr_info.deps.insert(info.id.clone());
            }
            ImportKind::AtImport | ImportKind::UrlImport => unreachable!(),
          }
        }
        module.ecma_view.imported_ids = static_ids.into_iter().collect();
        module.ecma_view.dynamically_imported_ids = dynamic_ids.into_iter().collect();
      } else {
        for (record, info) in raw_import_records.iter().zip(&eager_deps) {
          if matches!(record.kind, ImportKind::HotAccept) {
            module.ecma_view.hmr_info.deps.insert(info.id.clone());
          }
        }
      }

      oxc_index::IndexVec::from_vec(eager_deps.raw.into_iter().map(Some).collect())
    };

    if let Some(side_effects_without_hook) = side_effects_without_hook {
      let side_effects = Some(ModuleInfoSideEffects {
        decided: hook_side_effects.map(HookSideEffects::declared),
        without_hook: side_effects_without_hook,
      });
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
    }
    self
      .ctx
      .plugin_driver
      .mark_context_load_progress(module.id.clone(), ContextLoadProgress::Completed);

    let result = ModuleLoaderMsg::NormalModuleDone(Box::new(NormalModuleTaskResult {
      module: module.into(),
      ecma_related,
      resolved_deps,
      raw_import_records,
      warnings,
      barrel_info,
      tla_keyword_span,
    }));
    let _ = self.ctx.tx.unbounded_send(result);
    Ok(None)
  }

  #[expect(clippy::too_many_lines)]
  async fn run_inner(&self) -> BuildResult<()> {
    let id = self.resolved_id.id.clone();

    if self.create_js_module_options {
      self.ctx.create_js_module_options(&self.resolved_id).await?;
    }

    let needs_module_infos = self.ctx.needs_module_infos;
    let side_effects_without_hook = needs_module_infos
      .then(|| declared_side_effects_without_hook(&self.ctx.options, &self.resolved_id));
    if let Some(side_effects_without_hook) = side_effects_without_hook {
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
    }

    let mut sourcemap_chain = vec![];
    // Do not take the value out: `resolved_id` becomes `originative_resolved_id`, and a refetch
    // (for example in the HMR stage) loads the module from it again.
    let mut hook_side_effects = self.resolved_id.side_effects;
    let mut declared_module_size = None;
    let (source, module_type) = self
      .load_source(
        &mut sourcemap_chain,
        &mut hook_side_effects,
        &mut declared_module_size,
        self.magic_string_tx.clone(),
      )
      .await?;

    let stable_id = id.stabilize(&self.ctx.options.cwd);

    if matches!(module_type, ModuleType::Css) {
      Err(BuildDiagnostic::unsupported_feature(
        match &source { StrOrBytes::Bytes(_) => ArcStr::new(), StrOrBytes::Str(s) => s.into() },
        id.as_arc_str().clone(),
        Span::empty(0),
        "Bundling CSS is no longer supported (experimental support has been removed). See https://github.com/rolldown/rolldown/issues/4271 for details.".to_string())
      )?;
    }

    let mut warnings = vec![];

    let CreateEcmaViewReturn {
      ecma_view,
      ecma_related,
      raw_import_records,
      tla_keyword_span,
      repr_name,
    } = create_ecma_view(
      &mut CreateModuleContext {
        stable_id: &stable_id,
        module_idx: self.module_idx,
        plugin_driver: &self.ctx.plugin_driver,
        resolved_id: &self.resolved_id,
        options: &self.ctx.options,
        warnings: &mut warnings,
        module_type: module_type.clone(),
        replace_global_define_config: self.ctx.meta.replace_global_define_config.clone(),
        define_leaf_needles: &self.ctx.meta.define_leaf_needles,
        flat_options: self.flat_options,
      },
      CreateModuleViewArgs { source, sourcemap_chain, hook_side_effects, declared_module_size },
    )
    .await?;

    let mut module = NormalModule {
      repr_name,
      stable_id,
      id,
      debug_id: self.resolved_id.debug_id(&self.ctx.options.cwd),
      idx: self.module_idx,
      exec_order: u32::MAX,
      module_type: module_type.clone(),
      ecma_view,
      originative_resolved_id: self.resolved_id.clone(),
    };

    if let Some(side_effects_without_hook) = side_effects_without_hook {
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
    }
    self
      .ctx
      .plugin_driver
      .mark_context_load_progress(module.id.clone(), ContextLoadProgress::Parsed);

    // Build lazy barrel info before dependency resolution so pure-Rust zero-plugin builds can
    // defer resolving unused barrel re-exports until `ModuleLoader` actually demands them.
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

    let defer_barrel_resolution = barrel_info.is_some()
      && !self.ctx.plugin_driver.has_module_parsed_hooks()
      && self.ctx.can_resolve_sync
      && !self.is_user_defined_entry
      && !self.ctx.options.experimental.vite_mode.unwrap_or_default()
      && !self.resolved_id.id.as_str().starts_with('\0')
      && !raw_import_records
        .iter()
        .any(|d| is_builtin_virtual_resolve(d.module_request.as_str(), ""));

    let resolved_deps = if defer_barrel_resolution {
      let deps = resolve_non_import_dependencies_sync(
        &self.resolved_id,
        &self.ctx.options,
        &self.ctx.resolver,
        &raw_import_records,
        &module.ecma_view.source,
        &mut warnings,
      )?;
      for (record, info) in raw_import_records.iter().zip(&deps) {
        if matches!(record.kind, ImportKind::HotAccept)
          && let Some(info) = info
        {
          module.ecma_view.hmr_info.deps.insert(info.id.clone());
        }
      }
      deps
    } else {
      let eager_deps = resolve_dependencies(
        &self.resolved_id,
        &self.ctx.options,
        &self.ctx.resolver,
        &self.ctx.plugin_driver,
        &raw_import_records,
        module.ecma_view.source.clone(),
        &mut warnings,
      )
      .await?;

      if needs_module_infos {
        let mut static_ids = FxIndexSet::default();
        let mut dynamic_ids = FxIndexSet::default();
        for (record, info) in raw_import_records.iter().zip(&eager_deps) {
          match record.kind {
            ImportKind::Import | ImportKind::Require | ImportKind::NewUrl => {
              static_ids.insert(info.id.clone());
            }
            ImportKind::DynamicImport => {
              dynamic_ids.insert(info.id.clone());
            }
            ImportKind::HotAccept => {
              module.ecma_view.hmr_info.deps.insert(info.id.clone());
            }
            // for a none css module, we should not have `at-import` or `url-import`
            ImportKind::AtImport | ImportKind::UrlImport => unreachable!(),
          }
        }
        module.ecma_view.imported_ids = static_ids.into_iter().collect();
        module.ecma_view.dynamically_imported_ids = dynamic_ids.into_iter().collect();
      } else {
        for (record, info) in raw_import_records.iter().zip(&eager_deps) {
          if matches!(record.kind, ImportKind::HotAccept) {
            module.ecma_view.hmr_info.deps.insert(info.id.clone());
          }
        }
      }

      oxc_index::IndexVec::from_vec(eager_deps.raw.into_iter().map(Some).collect())
    };

    if let Some(side_effects_without_hook) = side_effects_without_hook {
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
    }
    self
      .ctx
      .plugin_driver
      .mark_context_load_progress(module.id.clone(), ContextLoadProgress::Completed);

    let result = ModuleLoaderMsg::NormalModuleDone(Box::new(NormalModuleTaskResult {
      module: module.into(),
      ecma_related,
      resolved_deps,
      raw_import_records,
      warnings,
      barrel_info,
      tla_keyword_span,
    }));

    // The send fails only when the build was dropped before this task finished.
    // Then nothing reads the result, so ignore the error.
    let _ = self.ctx.tx.unbounded_send(result);

    Ok(())
  }

  #[tracing::instrument(level = "debug", skip_all)]
  async fn load_source(
    &self,
    sourcemap_chain: &mut Vec<SourcemapChainElement>,
    hook_side_effects: &mut Option<rolldown_common::side_effects::HookSideEffects>,
    declared_module_size: &mut Option<usize>,
    magic_string_tx: Option<std::sync::mpsc::Sender<SourceMapGenMsg>>,
  ) -> BuildResult<(StrOrBytes, ModuleType)> {
    let mut is_read_from_disk = true;
    let result = load_source(
      &self.ctx.plugin_driver,
      &self.resolved_id,
      self.ctx.fs.clone(),
      sourcemap_chain,
      hook_side_effects,
      declared_module_size,
      &self.ctx.options,
      self.asserted_module_type.as_ref(),
      &mut is_read_from_disk,
      self.module_idx,
    )
    .await;
    if is_read_from_disk {
      // - Only add watch files for files read from disk.
      // - Add watch files as early as possible for we might be able to recover from build errors.
      let raw_id = self.resolved_id.id.raw_id();
      let watch_id = if raw_id.len() == self.resolved_id.id.as_str().len() {
        self.resolved_id.id.as_arc_str().clone()
      } else {
        raw_id.into()
      };
      self.ctx.plugin_driver.watch_files.insert(watch_id);
      // The tsconfig governing this module affects its transform and
      // resolution results, so watch it as well (#9598).
      if let Some(tsconfig_path) =
        self.ctx.options.transform_options.discover_tsconfig_file(std::path::Path::new(raw_id))
        && !self.ctx.plugin_driver.watch_files.contains(&tsconfig_path)
      {
        self.ctx.plugin_driver.watch_files.insert(tsconfig_path);
      }
    }
    let (source, mut module_type) = result.map_err(|err| {
      downcast_napi_error_diagnostics(err).unwrap_or_else(|e| {
        BuildDiagnostic::unloadable_dependency(
          self.resolved_id.debug_id(self.ctx.options.cwd.as_path()).into(),
          self.owner.as_ref().map(|owner| UnloadableDependencyContext {
            source: owner.source.clone(),
            importer_id: owner.importer_id.clone(),
            importee_span: owner.importee_span,
          }),
          e.to_string().into(),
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
    Ok((source, module_type))
  }
}
