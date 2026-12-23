use rolldown_common::{
  AstScopes, Chunk, ChunkIdx, ConstExportMeta, ImportRecordIdx, IndexModules, ModuleIdx,
  NormalModule, PathsOutputOption, RenderedConcatenatedModuleParts, RetainedExportSymbols,
  RuntimeModuleBrief, SharedFileEmitter, StmtInfos, SymbolRef, SymbolRefDb, UsedSymbolRefs,
  WrapKind,
};

pub type FinalizerMutableFields = (
  Vec<(ImportRecordIdx, EcmaAst)>, // transferred_import_record
  RenderedConcatenatedModuleParts, // rendered_concatenated_wrapped_module_parts
  Vec<BuildDiagnostic>,            // diagnostics
  Vec<(oxc_str::CompactStr, oxc_str::CompactStr)>, // hoisted_keep_names
  Vec<ModuleIdx>,                  // rendered_external_imports
);

use oxc::ast::builder::AstBuilder;
use oxc::ast_visit::VisitJsMut as _;
use oxc::diagnostics::LabeledSpan;
use oxc::semantic::NodeId;
use rolldown_ecmascript::EcmaAst;
use rolldown_error::{BuildDiagnostic, CausedPlugin, EventKind};
use rolldown_plugin::HookResolveFileUrlOutput;
use rolldown_utils::indexmap::{FxIndexMap, FxIndexSet};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  SharedOptions,
  chunk_graph::ChunkGraph,
  module_finalizers::{ScopeHoistingFinalizer, TraverseState},
  stages::{
    generate_stage::{
      FinalEsmInitMetadata, InlineCommonChunksState, Sealed,
      order_wrap_state::{EsmInitOrigin, EsmInitTarget, OrderWrapState},
    },
    link_stage::SafelyMergeCjsNsInfo,
  },
  types::linking_metadata::{LinkingMetadata, LinkingMetadataVec},
};

pub struct ScopeHoistingFinalizerContext<'me> {
  pub idx: ModuleIdx,
  /// The output file the finalized code is printed in. For a module of an inline common chunk
  /// record this is the carrier, not the record.
  pub chunk: &'me Chunk,
  /// The chunk the module is placed in (`module_to_chunk`).
  pub chunk_idx: ChunkIdx,
  /// The index of `chunk`. With `chunk_idx` it says which bridges resolve the module's reads of
  /// inline common chunk records.
  pub file_idx: ChunkIdx,
  pub module: &'me NormalModule,
  /// Statement-info table for the current module, threaded in from the
  /// link-stage side `IndexVec<ModuleIdx, StmtInfos>` (see `LinkStage.stmt_infos`).
  pub stmt_infos: &'me StmtInfos,
  /// The full per-module statement-info table. Wrapped-ESM init target resolution needs another
  /// module's statement inclusion to tell whether an eager forwarder discharges its own hops.
  pub index_stmt_infos: &'me crate::type_alias::IndexStmtInfos,
  pub modules: &'me IndexModules,
  pub dynamic_import_usage:
    Option<&'me rolldown_common::dynamic_import_usage::DynamicImportExportsUsage>,
  pub linking_info: &'me LinkingMetadata,
  pub linking_infos: &'me LinkingMetadataVec,
  pub order_wrap_state: &'me OrderWrapState,
  pub final_esm_init_metadata: &'me Sealed<FinalEsmInitMetadata>,
  pub used_symbol_refs: &'me UsedSymbolRefs,
  pub symbol_db: &'me SymbolRefDb,
  pub runtime: &'me RuntimeModuleBrief,
  pub chunk_graph: &'me ChunkGraph,
  pub options: &'me SharedOptions,
  pub file_emitter: &'me SharedFileEmitter,
  pub constant_value_map: &'me FxHashMap<SymbolRef, ConstExportMeta>,
  pub safely_merge_cjs_ns_map: &'me FxHashMap<ModuleIdx, SafelyMergeCjsNsInfo>,
  pub exposed_import_record_namespaces: &'me FxHashSet<SymbolRef>,
  pub retained_export_symbols: &'me RetainedExportSymbols,
  /// Pre-resolved paths for external modules (always a `FxHashMap` variant).
  pub resolved_paths: Option<&'me PathsOutputOption>,
  /// Plugin-supplied replacements for `import.meta.ROLLDOWN_FILE_URL_*`, keyed by
  /// `(file, module, NodeId of the member expression)`. Empty when no plugin implements the
  /// `resolveFileUrl` hook. The code is unparsed; this is the only place it is parsed.
  pub resolved_file_urls: &'me FxHashMap<(ChunkIdx, ModuleIdx, NodeId), HookResolveFileUrlOutput>,
  /// True if any module in the bundle has enum member values to inline.
  /// Allows skipping enum inlining checks in the hot visitor path for enum-free bundles.
  pub has_enum_inlining: bool,
  /// `inlineChunks`: records and the bridges this chunk reads them through.
  pub inline_state: &'me InlineCommonChunksState,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ModuleWrapperMode {
  None,
  InteropCjs(SymbolRef),
  InteropEsm(EsmInitTarget),
  ExecutionOrder(EsmInitTarget),
}

impl<'me> ScopeHoistingFinalizerContext<'me> {
  pub(super) fn wrapper_mode(&self) -> ModuleWrapperMode {
    let legacy_wrapper_is_included = self.linking_info.has_included_wrapper();

    if matches!(self.linking_info.wrap_kind(), WrapKind::Cjs) && legacy_wrapper_is_included {
      return ModuleWrapperMode::InteropCjs(
        self.linking_info.wrapper_ref.expect("included CJS wrapper should have a symbol"),
      );
    }

    let Some(target) = self.order_wrap_state.esm_init_target(self.idx, self.linking_info) else {
      return ModuleWrapperMode::None;
    };
    let declaration_is_included = match target.origin {
      EsmInitOrigin::Interop => legacy_wrapper_is_included,
      EsmInitOrigin::ExecutionOrder => {
        self.order_wrap_state.order_wrapper_chunk(self.idx) == Some(self.chunk_idx)
      }
    };
    if !declaration_is_included {
      return ModuleWrapperMode::None;
    }

    match target.origin {
      EsmInitOrigin::Interop => ModuleWrapperMode::InteropEsm(target),
      EsmInitOrigin::ExecutionOrder => ModuleWrapperMode::ExecutionOrder(target),
    }
  }

  #[tracing::instrument(level = "trace", skip_all)]
  pub fn finalize_normal_module(
    self,
    ast: &'me mut EcmaAst,
    ast_scope: &'me AstScopes,
  ) -> FinalizerMutableFields {
    // SAFETY: The finalizer creates replacement nodes with the program allocator.
    unsafe { ast.program_cell_mut() }.with_mut(move |fields| {
      let (oxc_program, alloc) = (fields.program, fields.allocator);

      let module_namespace_included =
        self.linking_info.namespace_included && !self.linking_info.native_chunk_namespace;

      let need_inline_json_prop = self.linking_info.inlines_json_keys(self.module);
      let async_dep_inits = (self.linking_info.uses_esm_async
        && matches!(
          self.wrapper_mode(),
          ModuleWrapperMode::InteropEsm(_) | ModuleWrapperMode::ExecutionOrder(_)
        ))
      .then(|| oxc::allocator::Vec::new_in(&alloc));

      let mut finalizer = ScopeHoistingFinalizer {
        ctx: self,
        scope: ast_scope,
        ast_builder: AstBuilder::from_program(alloc, oxc_program),
        comment_moves: (!oxc_program.comments.is_empty()).then(FxHashMap::default),
        prepared_through: None,
        generated_init_esm_importee_ids: FxHashSet::default(),
        generated_order_cjs_carriers: FxHashSet::default(),
        async_dep_inits,
        scope_stack: vec![],
        top_level_var_bindings: FxIndexSet::default(),
        state: TraverseState::empty(),
        cur_stmt_index: 0,
        keep_name_statement_to_insert: vec![],
        hoisted_keep_names: vec![],
        needs_hosted_top_level_binding: false,
        module_namespace_included,
        transferred_import_record: Vec::new(),
        rendered_concatenated_wrapped_module_parts: RenderedConcatenatedModuleParts::default(),
        group_init_stmts: vec![],
        pending_group_init: None,
        rendered_external_imports: Vec::new(),
        json_module_inlined_prop: need_inline_json_prop.then(|| Box::new(FxHashMap::default())),
        missing_file_reference_ids: FxIndexMap::default(),
        resolve_file_url_errors: Vec::new(),
        surviving_import_meta_spans: FxIndexMap::default(),
        unsupported_jsx_element_names: Vec::new(),
        dropped_import_attributes: Vec::new(),
        lowered_external_dynamic_defer_imports: Vec::new(),
        skip_deferred_write_target: None,
      };
      // Hashbangs and directives belong to the chunk.
      oxc_program.hashbang.take();
      for directive in &oxc_program.directives {
        finalizer.move_comments(directive.node_id(), NodeId::ROOT);
      }
      oxc_program.directives.clear();
      let lookup = finalizer.ctx.linking_info.shared_deferred_deps;
      if finalizer.ctx.linking_info.is_synthetic_deferred_only() {
        oxc_program.body.clear();
      } else {
        finalizer.visit_program(oxc_program);
      }
      if let Some(lookup) = lookup {
        oxc_program.body.push(finalizer.shared_deferred_deps_stmt(lookup.symbol));
      }
      if let Some(eager_init) = &finalizer.ctx.linking_info.shared_deferred_eager_init {
        oxc_program.body.push(finalizer.shared_deferred_eager_init_stmt(eager_init));
      }

      let mut diagnostics = {
        let module = finalizer.ctx.module;
        finalizer
          .surviving_import_meta_spans
          .iter()
          .map(|(span, kind)| {
            BuildDiagnostic::empty_import_meta(
              module.id.to_string(),
              module.ecma_view.source.clone(),
              *span,
              finalizer.ctx.options.format.as_str().into(),
              *kind,
            )
            .with_severity_warning()
          })
          .collect::<Vec<_>>()
      };

      diagnostics.extend(finalizer.dropped_import_attributes.iter().map(|(rec_idx, span)| {
        let module = finalizer.ctx.module;
        BuildDiagnostic::dropped_import_attribute(
          module.id.to_string(),
          module.ecma_view.source.clone(),
          *span,
          module.import_records[*rec_idx].module_request.to_string(),
          finalizer.ctx.options.format.as_str().into(),
        )
        .with_severity_warning()
      }));

      diagnostics.extend(finalizer.lowered_external_dynamic_defer_imports.iter().map(
        |&(span, has_options)| {
          let module = finalizer.ctx.module;
          let message = if has_options {
            "`import.defer()` of an external module with a second argument is lowered to `import()` in CommonJS output, because `require()` cannot carry import attributes. The module evaluates when it loads, not at the first access to its namespace."
          } else {
            "`import.defer()` of an external module is lowered to `import()` in CommonJS output, because `output.dynamicImportInCjs` is `true`. The module evaluates when it loads, not at the first access to its namespace. With `output.dynamicImportInCjs: false`, the output loads the module with `require()` at the first access. `require()` fails for an ES module with top-level `await`."
          };
          BuildDiagnostic::oxc_error(
            module.ecma_view.source.clone(),
            module.id.to_string(),
            String::new(),
            message.to_string(),
            vec![LabeledSpan::at(span.start..span.end, "The deferred phase is removed here.")],
            EventKind::UnsupportedFeatureError,
          )
          .with_severity_warning()
        },
      ));

      let missing_file_reference_ids = finalizer.missing_file_reference_ids;
      if !missing_file_reference_ids.is_empty() {
        let module = finalizer.ctx.module;
        diagnostics.extend(missing_file_reference_ids.into_iter().map(|(reference_id, span)| {
          BuildDiagnostic::file_not_found(
            reference_id.as_str(),
            module.id.to_string(),
            module.ecma_view.source.clone(),
            span,
          )
        }));
      }

      let mut resolve_file_url_errors = finalizer.resolve_file_url_errors;
      if !resolve_file_url_errors.is_empty() {
        // Dedup because a failed rewrite leaves the `import.meta.*` node in place, and the
        // visitor reaches the same node more than once, recording the failure each time.
        resolve_file_url_errors.sort_unstable();
        resolve_file_url_errors.dedup();
        // Attribute each failure to its plugin, so the user sees `[plugin foo] ...`
        diagnostics.extend(resolve_file_url_errors.into_iter().map(|(plugin_name, message)| {
          BuildDiagnostic::plugin_error(CausedPlugin::new(plugin_name), anyhow::anyhow!(message))
        }));
      }

      let module = finalizer.ctx.module;
      diagnostics.extend(finalizer.unsupported_jsx_element_names.into_iter().map(|span| {
        BuildDiagnostic::unsupported_feature(
          module.id.as_arc_str().clone(),
          module.ecma_view.source.clone(),
          span,
          "A JSX element name can't refer to an import that has to be read as a bracketed property, because the imported name is not a valid identifier, while `transform.jsx` is 'preserve'. Assign the import to a variable and use the variable as the element name.".to_string(),
        )
      }));

      (
        finalizer.transferred_import_record,
        finalizer.rendered_concatenated_wrapped_module_parts,
        diagnostics,
        finalizer.hoisted_keep_names,
        finalizer.rendered_external_imports,
      )
    })
  }
}
