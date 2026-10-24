use std::sync::Arc;

use arcstr::ArcStr;
use oxc::span::Span;

use rolldown_common::{
  FlatOptions, ImportKind, ModuleId, ModuleIdx, ModuleInfo, ModuleInfoSideEffects, ModuleLoaderMsg,
  ModuleType, NormalModule, NormalModuleTaskResult, ResolvedId, SourceMapGenMsg,
  SourcemapChainElement, StrOrBytes, UnsupportedWasmSourcePhase, side_effects::HookSideEffects,
  try_extract_lazy_barrel_info,
};
use rolldown_error::{
  BuildDiagnostic, BuildResult, DiagnosticOptions, EventKindSwitcher,
  ExternalModuleConflictImporter, UnloadableDependencyContext, downcast_napi_error_diagnostics,
};
use rolldown_utils::ecmascript::legitimize_identifier_name;

use rolldown_fs::FileSystem;
use rolldown_plugin::ContextLoadProgress;

use crate::{
  ecmascript::ecma_module_view_factory::{
    CreateEcmaViewReturn, create_ecma_view, declared_side_effects_without_hook,
  },
  types::module_factory::{CreateModuleContext, CreateModuleViewArgs},
  utils::{load_source::load_source, transform_source::transform_source},
};

use super::{
  resolve_utils::resolve_dependencies,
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

  async fn run_inner(&self) -> BuildResult<()> {
    let id = self.resolved_id.id.clone();

    if self.create_js_module_options {
      self.ctx.create_js_module_options(&self.resolved_id).await?;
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

    let CreateEcmaViewReturn { ecma_view, ecma_related, raw_import_records, tla_keyword_span } =
      create_ecma_view(
        &mut CreateModuleContext {
          stable_id: &stable_id,
          module_idx: self.module_idx,
          plugin_driver: &self.ctx.plugin_driver,
          resolved_id: &self.resolved_id,
          options: &self.ctx.options,
          warnings: &mut warnings,
          module_type: module_type.clone(),
          replace_global_define_config: self.ctx.meta.replace_global_define_config.clone(),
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
      debug_id: self.resolved_id.debug_id(&self.ctx.options.cwd),
      idx: self.module_idx,
      exec_order: u32::MAX,
      module_type: module_type.clone(),
      ecma_view,
      originative_resolved_id: self.resolved_id.clone(),
    };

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

    let mut resolved_deps = resolve_dependencies(
      &self.resolved_id,
      &self.ctx.options,
      &self.ctx.resolver,
      &self.ctx.plugin_driver,
      &raw_import_records,
      module.ecma_view.source.clone(),
      &mut warnings,
    )
    .await?;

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

    for (record, info) in raw_import_records.iter().zip(&resolved_deps) {
      match record.kind {
        ImportKind::Import | ImportKind::Require | ImportKind::NewUrl => {
          module.ecma_view.imported_ids.insert(info.id.clone());
        }
        ImportKind::DynamicImport => {
          module.ecma_view.dynamically_imported_ids.insert(info.id.clone());
        }
        ImportKind::HotAccept => {
          module.ecma_view.hmr_info.deps.insert(info.id.clone());
        }
        // for a none css module, we should not have `at-import` or `url-import`
        ImportKind::AtImport | ImportKind::UrlImport => unreachable!(),
      }
    }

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

    let module_info = self.ctx.set_module_info(module.to_module_info(
      Some(&raw_import_records),
      self.is_user_defined_entry,
      Some(ModuleInfoSideEffects {
        decided: hook_side_effects.map(HookSideEffects::declared),
        without_hook: side_effects_without_hook,
      }),
    ));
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
      self.ctx.plugin_driver.watch_files.insert(raw_id.into());
      // The tsconfig governing this module affects its transform and
      // resolution results, so watch it as well (#9598).
      if let Some(tsconfig_path) =
        self.ctx.options.transform_options.discover_tsconfig_file(std::path::Path::new(raw_id))
      {
        self.ctx.plugin_driver.watch_files.insert(tsconfig_path.to_string_lossy().as_ref().into());
      }
    }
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
          None => e.to_string(),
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
