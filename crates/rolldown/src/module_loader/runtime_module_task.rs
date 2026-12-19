use std::sync::Arc;

use arcstr::ArcStr;
use oxc::ast_visit::VisitJsMut;
use oxc::span::SourceType;
use oxc_index::IndexVec;
use rolldown_common::{
  EcmaView, ExportsKind, FlatOptions, ImportAttributes, ModuleDefFormat, ModuleIdList, ModuleIdx,
  ModuleType, NormalModule, StableModuleId, StmtEvalFlags, side_effects::DeterminedSideEffects,
  side_effects::HookSideEffects,
};
use rolldown_common::{
  ModuleLoaderMsg, RUNTIME_MODULE_ID, RUNTIME_MODULE_KEY, ResolvedId, RuntimeModuleBrief,
  RuntimeModuleTaskResult,
};
use rolldown_ecmascript::{EcmaAst, EcmaCompiler};
use rolldown_error::BuildResult;
use rolldown_utils::concat_string;
use rolldown_utils::indexmap::FxIndexSet;
use rolldown_utils::stabilize_id::stabilize_id;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  ast_scanner::{AstScanner, ScanResult},
  utils::tweak_ast_for_scanning::PreProcessor,
};

use rolldown_fs::FileSystem;

use super::resolve_utils::{DependencyCache, resolve_dependencies};
use super::task_context::{TaskContext, TaskMessageGuard};

const RUNTIME_BASE_JS: &str = include_str!("../runtime/runtime-base.js");
const RUNTIME_DEFER_JS: &str = include_str!("../runtime/runtime-defer.js");
const RUNTIME_TAIL_JS: &str = include_str!("../runtime/runtime-tail.js");
const RUNTIME_HEAD_NODE_JS: &str = include_str!("../runtime/runtime-head-node.js");
const RUNTIME_TAIL_NODE_JS: &str = include_str!("../runtime/runtime-tail-node.js");

/// The helpers of `import defer` are in the source only when `experimental.importDefer` is on.
/// Each build parses and scans this source, so the helpers cost time even when a build does not
/// use them. See internal-docs/runtime-helpers/implementation.md.
fn get_runtime_js(import_defer: bool) -> String {
  let defer = if import_defer { RUNTIME_DEFER_JS } else { "" };
  concat_string!(RUNTIME_BASE_JS, defer, RUNTIME_TAIL_JS)
}

fn get_runtime_js_with_node_platform(import_defer: bool) -> String {
  let defer = if import_defer { RUNTIME_DEFER_JS } else { "" };
  concat_string!(RUNTIME_HEAD_NODE_JS, RUNTIME_BASE_JS, defer, RUNTIME_TAIL_NODE_JS)
}

pub struct RuntimeModuleTask<Fs: FileSystem + Clone + 'static> {
  module_idx: ModuleIdx,
  ctx: Arc<TaskContext<Fs>>,
  flat_options: FlatOptions,
}

impl<Fs: FileSystem + Clone + 'static> RuntimeModuleTask<Fs> {
  pub fn new(
    module_idx: ModuleIdx,
    shared_context: Arc<TaskContext<Fs>>,
    flat_options: FlatOptions,
  ) -> Self {
    Self { module_idx, ctx: shared_context, flat_options }
  }

  #[tracing::instrument(name = "RuntimeNormalModuleTaskResult::run", level = "debug", skip_all)]
  pub async fn run(self) {
    let guard = TaskMessageGuard::new(&self.ctx, RUNTIME_MODULE_ID);
    if let Err(errs) = self.run_inner().await {
      // If the main thread is dead, nothing we can do to handle these send failures.
      let _ = self
        .ctx
        .tx
        .unbounded_send(ModuleLoaderMsg::BuildErrors(errs.into_vec().into_boxed_slice()));
    }
    guard.mark_sent();
  }

  async fn run_inner(&self) -> BuildResult<()> {
    let import_defer = self.ctx.options.experimental.is_import_defer_enabled();
    let source: String = if self.ctx.options.is_esm_format_with_node_platform() {
      get_runtime_js_with_node_platform(import_defer)
    } else {
      get_runtime_js(import_defer)
    };

    let original_source = source.clone();

    // Call transform hook on runtime module
    let mut sourcemap_chain = vec![];
    let mut side_effects: Option<HookSideEffects> = None;
    let mut module_type = ModuleType::Js;
    let mut code_changed_by_plugins: Option<Vec<String>> = Some(vec![]);

    let source: ArcStr = self
      .ctx
      .plugin_driver
      .transform(
        &RUNTIME_MODULE_ID,
        &ImportAttributes::default(),
        self.module_idx,
        source,
        &mut sourcemap_chain,
        &mut side_effects,
        &mut None,
        &mut module_type,
        None,
        &mut code_changed_by_plugins,
        None,
      )
      .await?
      .into();

    // Track which plugins modified the runtime module, so we can provide
    // helpful error messages if symbol validation fails.
    let mut modified_by_plugins: Vec<String> = vec![];
    if let Some(plugin_names) = code_changed_by_plugins {
      if !plugin_names.is_empty() && source.as_str() != original_source {
        modified_by_plugins = plugin_names;
      }
    }

    let (ast, scan_result) = self.make_ecma_ast(RUNTIME_MODULE_KEY, &source)?;

    let ScanResult {
      named_imports,
      named_exports,
      stmt_infos,
      default_export_ref,
      namespace_object_ref,
      imports,
      import_records: raw_import_records,
      ast_usage,
      symbol_ref_db,
      new_url_references,
      rolldown_file_url_references,
      dummy_record_set,
      ecma_view_meta,
      ..
    } = scan_result;

    let determined_side_effects = match side_effects {
      Some(HookSideEffects::False) => DeterminedSideEffects::UserDefined(false),
      Some(HookSideEffects::NoTreeshake) => DeterminedSideEffects::NoTreeshake,
      Some(HookSideEffects::True) | None => {
        let has_side_effects = stmt_infos
          .iter()
          .any(|stmt_info| stmt_info.eval_flags.contains(StmtEvalFlags::UnknownSideEffect));
        DeterminedSideEffects::Analyzed(has_side_effects)
      }
    };

    let mut resolved_id = ResolvedId::make_dummy();
    resolved_id.id = RUNTIME_MODULE_ID;
    let module_type = ModuleType::Js;

    let (resolved_deps, _) = resolve_dependencies(
      &resolved_id,
      &self.ctx.options,
      &self.ctx.resolver,
      &self.ctx.plugin_driver,
      &raw_import_records,
      source.clone(),
      &mut vec![],
      DependencyCache::Off,
    )
    .await?;

    let module = NormalModule {
      idx: self.module_idx,
      repr_name: "rolldown_runtime".to_string(),
      stable_id: StableModuleId::new(&RUNTIME_MODULE_ID, &self.ctx.options.cwd),
      id: RUNTIME_MODULE_ID,
      description: Some(arcstr::literal!("Rolldown runtime helpers used by the bundle.")),

      debug_id: stabilize_id(RUNTIME_MODULE_KEY, &self.ctx.options.cwd),
      exec_order: u32::MAX,
      module_type,

      ecma_view: EcmaView {
        source,
        declared_module_size: None,
        cjs_literal_export_names: FxIndexSet::default(),

        import_records: IndexVec::default(),
        sourcemap_chain: Arc::new(sourcemap_chain),
        // The internal runtime module `importers/imported` should be skip.
        importers: ModuleIdList::default(),
        importers_idx: FxIndexSet::default(),
        dynamic_importers: ModuleIdList::default(),
        dynamic_importers_idx: FxIndexSet::default(),
        imported_ids: ModuleIdList::default(),
        dynamically_imported_ids: ModuleIdList::default(),
        side_effects: determined_side_effects,
        named_imports,
        named_exports,
        imports,
        default_export_ref,
        exports_kind: ExportsKind::Esm,
        namespace_object_ref,
        def_format: ModuleDefFormat::EsmMjs,
        ast_usage,
        self_referenced_class_decl_symbol_ids: FxHashSet::default(),
        hashbang_range: None,
        meta: ecma_view_meta,
        new_url_references,
        namespace_in_checks: FxHashMap::default(),
        rolldown_file_url_references,
        this_expr_replace_map: FxHashMap::default(),
        cjs_this_ref: None,
        hmr_info: scan_result.hmr_info,
        hmr_hot_ref: None,
        directive_range: vec![],
        dummy_record_set,
        constant_export_map: FxHashMap::default(),
        deferred_write_constants: Vec::new(),
        enum_member_value_map: FxHashMap::default(),
        json_module_none_self_reference_included_symbol: None,
        cjs_reexport_import_record_ids: Vec::new(),
        dynamic_import_called_names: FxHashMap::default(),
        dynamic_import_rec_exports_usage: FxHashMap::default(),
        import_defer_scan: None,
        deferred_computed_member_writes: None,
      },
      // TODO(hyf0/hmr): We might need to find a better way to handle this.
      originative_resolved_id: resolved_id,
    };

    let mut runtime = RuntimeModuleBrief::new(self.module_idx, &symbol_ref_db.ast_scopes);
    runtime.set_modified_by_plugins(modified_by_plugins);
    let result = ModuleLoaderMsg::RuntimeNormalModuleDone(Box::new(RuntimeModuleTaskResult {
      ast,
      module,
      stmt_infos,
      runtime,
      resolved_deps,
      raw_import_records,
      local_symbol_ref_db: symbol_ref_db,
      warnings: vec![],
    }));

    // If the main thread is dead, nothing we can do to handle these send failures.
    let _ = self.ctx.tx.unbounded_send(result);

    Ok(())
  }

  fn make_ecma_ast(&self, filename: &str, source: &ArcStr) -> BuildResult<(EcmaAst, ScanResult)> {
    let source_type = SourceType::default();

    let mut ast = EcmaCompiler::parse(filename, source.clone(), source_type)?;

    // SAFETY: PreProcessor allocates new nodes with the program allocator.
    unsafe { ast.program_cell_mut() }.with_mut(|fields| {
      let mut pre_processor = PreProcessor::new(fields.allocator, false, None, false);
      pre_processor.visit_program(fields.program);
    });

    let scoping = ast.make_scoping();
    let facade_path = RUNTIME_MODULE_ID;
    // Always respect annotations in the runtime module, regardless of user config.
    // The runtime is trusted internal code.
    let runtime_flat_options = self.flat_options - FlatOptions::IgnoreAnnotations;
    let scan_result = ast.program_cell().with_dependent(|owner, dep| {
      let program = &dep.program;
      let scanner = AstScanner::new(
        self.module_idx,
        scoping,
        0,
        "rolldown_runtime",
        ModuleDefFormat::EsmMjs,
        source,
        &facade_path,
        &program.comments,
        &self.ctx.options,
        &owner.allocator,
        runtime_flat_options,
      );
      scanner.scan(program)
    })?;

    Ok((ast, scan_result))
  }
}
