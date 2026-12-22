use rolldown_common::{
  ChunkIdx, ConcatenateWrappedModuleKind, ModuleIdx, ModuleRenderOutput, NormalModule,
  OutputFormat, UsedSymbolRefs,
};
use rolldown_ecmascript::EcmaAst;
use rolldown_error::{BuildResult, Severity};
use rolldown_utils::{index_vec_ext::IndexVecExt as _, rayon::ParallelIterator as _};
use rustc_hash::FxHashMap;
use tracing::debug_span;

use crate::{
  chunk_graph::ChunkGraph,
  module_finalizers::ScopeHoistingFinalizerContext,
  type_alias::{IndexEcmaAst, IndexModuleRenderOutput, writable_ecma_ast},
  utils::render_ecma_module::{render_normal_module, render_normal_module_group_body},
};

use super::{
  FinalEsmInitMetadata, GenerateStage, Sealed,
  inline_common_chunks::{BridgeCallees, bare_bridge_callee},
  resolve_file_urls::ResolvedFileUrls,
};

impl GenerateStage<'_> {
  /// Tests whether a module is printed: it is included, or the runtime that order lowering needs,
  /// and its chunk is in the output. Dropping ASTs and finalizing them must agree on this, or a
  /// module goes missing from the output.
  fn printed_module_filter<'a>(
    &'a self,
    chunk_graph: &'a ChunkGraph,
    order_state: &super::order_wrap_state::OrderWrapState,
  ) -> impl Fn(ModuleIdx) -> bool + Sync + 'a {
    let has_required_order_runtime = !order_state.required_runtime_helpers().is_empty();
    // Strict order lowering can leave assigned modules in removed chunks.
    let strict = self.options.is_strict_execution_order_enabled();
    move |idx| {
      self.link_output.module_table[idx].as_normal().is_some_and(|module| {
        let is_required_order_runtime =
          module.idx == self.link_output.runtime.id() && has_required_order_runtime;
        (self.link_output.metas[module.idx].is_included || is_required_order_runtime)
          && chunk_graph.module_to_chunk[idx]
            .is_some_and(|chunk_idx| !strict || chunk_graph.chunk_is_live(chunk_idx))
      })
    }
  }

  /// Drops ASTs that later generate passes will not print. Chunk planning and order analysis
  /// have already read the table, so unused modules can leave memory before naming and finalize.
  pub(super) fn drop_unused_ecma_asts(
    &self,
    ast_table: &mut IndexEcmaAst,
    chunk_graph: &ChunkGraph,
    order_state: &super::order_wrap_state::OrderWrapState,
  ) {
    let is_printed = self.printed_module_filter(chunk_graph, order_state);
    for (idx, slot) in ast_table.iter_mut_enumerated() {
      if !is_printed(idx) {
        *slot = None;
      }
    }
  }

  /// Finalizes and prints the modules. Each AST is freed as soon as it is printed, so that the
  /// memory that finalizers allocate does not add up over all modules.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn finalize_modules(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    mut ast_table: IndexEcmaAst,
    resolved_file_urls: &ResolvedFileUrls,
    used_symbol_refs: &UsedSymbolRefs,
    order_state: &super::order_wrap_state::OrderWrapState,
    final_esm_init_metadata: &Sealed<FinalEsmInitMetadata>,
  ) -> BuildResult<IndexModuleRenderOutput> {
    let has_enum_inlining = self.link_output.has_enum_inlining;
    let bridge_callees: FxHashMap<ChunkIdx, BridgeCallees> =
      if self.inline_state.reading_files().is_empty() {
        FxHashMap::default()
      } else {
        let wrapper_refs = self.wrapper_refs(order_state);
        self
          .inline_state
          .reading_files()
          .iter()
          .map(|&file| {
            let callees = self.inline_state.bridge_callees(
              file,
              chunk_graph,
              &wrapper_refs,
              &self.link_output.symbol_db,
            );
            (file, callees)
          })
          .collect()
      };
    // Modules that get init statements of other modules after every finalizer ran.
    let transfer_recipients: FxHashMap<ModuleIdx, Vec<_>> = chunk_graph
      .chunk_table
      .iter_mut()
      .flat_map(|chunk| std::mem::take(&mut chunk.insert_map))
      .collect();

    let finalized = debug_span!("finalize_modules").in_scope(|| {
      let is_printed = self.printed_module_filter(chunk_graph, order_state);
      ast_table
        .par_iter_mut_enumerated()
        .filter(|(idx, _ast)| {
          // A record's modules are finalized per carrier by `finalize_inline_copies` below.
          is_printed(*idx)
            && chunk_graph.module_to_chunk[*idx]
              .is_some_and(|chunk_idx| !self.inline_state.is_record(chunk_idx))
        })
        .filter_map(|(idx, ast_slot)| {
          let mut ast = writable_ecma_ast(ast_slot.take()?);
          let module = self.link_output.module_table[idx].as_normal().unwrap();
          let ast_scope = &self.link_output.symbol_db[idx].as_ref().unwrap().ast_scopes;
          let chunk_idx = chunk_graph.module_to_chunk[idx].unwrap();
          let chunk = &chunk_graph.chunk_table[chunk_idx];
          let linking_info = &self.link_output.metas[module.idx];
          let ctx = ScopeHoistingFinalizerContext {
            idx,
            chunk,
            chunk_idx,
            file_idx: chunk_idx,
            chunk_graph,
            symbol_db: &self.link_output.symbol_db,
            linking_info,
            module,
            stmt_infos: &self.link_output.stmt_infos[idx],
            index_stmt_infos: &self.link_output.stmt_infos,
            modules: &self.link_output.module_table.modules,
            linking_infos: &self.link_output.metas,
            dynamic_import_usage: self.link_output.dynamic_import_exports_usage_map.get(&idx),
            order_wrap_state: order_state,
            final_esm_init_metadata,
            used_symbol_refs,
            runtime: &self.link_output.runtime,
            options: self.options,
            file_emitter: &self.plugin_driver.file_emitter,
            constant_value_map: &self.link_output.global_constant_symbol_map,
            safely_merge_cjs_ns_map: &self.link_output.safely_merge_cjs_ns_map,
            retained_export_symbols: &self.link_output.retained_export_symbols,
            resolved_paths: self.resolved_paths.as_ref(),
            resolved_file_urls,
            has_enum_inlining,
            inline_state: &self.inline_state,
          };

          let concatenated_wrapped_module_kind = ctx.linking_info.concatenated_wrapped_module_kind;
          let (
            transferred_import_record,
            rendered_concatenated_wrapped_module_parts,
            mut module_diagnostics,
            hoisted_names,
            external_imports,
          ) = ctx.finalize_normal_module(&mut ast, ast_scope);
          if let Some(callees) = bridge_callees.get(&chunk_idx) {
            module_diagnostics.extend(bare_bridge_callee(
              ast.program(),
              callees,
              &module.stable_id,
            ));
          }

          let printed = if transfer_recipients.contains_key(&idx) {
            *ast_slot = Some(std::sync::Arc::new(ast));
            None
          } else {
            let body_start = rendered_concatenated_wrapped_module_parts.body_start;
            Some(self.print_module(module, ast, body_start))
          };

          let payload = (!transferred_import_record.is_empty()
            || !matches!(concatenated_wrapped_module_kind, ConcatenateWrappedModuleKind::None))
          .then_some((idx, transferred_import_record, rendered_concatenated_wrapped_module_parts));
          Some((
            payload,
            module_diagnostics,
            idx,
            hoisted_names,
            chunk_idx,
            external_imports,
            printed,
          ))
        })
        .collect::<Vec<_>>()
    });

    let mut transferred_imports = FxHashMap::default();
    let mut diagnostics = vec![];
    let mut printed_modules: IndexModuleRenderOutput = ast_table.iter().map(|_| None).collect();
    for (payload, module_diagnostics, idx, hoisted_names, chunk_idx, external_imports, printed) in
      finalized
    {
      printed_modules[idx] = printed;
      chunk_graph.chunk_table[chunk_idx].body_external_imports.extend(external_imports);
      diagnostics.extend(module_diagnostics);
      if !hoisted_names.is_empty() {
        self.hoisted_keep_names.insert(idx, hoisted_names);
      }
      let Some((idx, transferred_import_record, rendered_concatenated_module_parts)) = payload
      else {
        continue;
      };
      transferred_imports.extend(
        transferred_import_record.into_iter().map(|(rec_idx, fragment)| ((idx, rec_idx), fragment)),
      );
      if matches!(
        self.link_output.metas[idx].concatenated_wrapped_module_kind,
        ConcatenateWrappedModuleKind::None
      ) {
        continue;
      }
      let chunk_idx = chunk_graph.module_to_chunk[idx].expect("should have chunk idx");
      let chunk = &mut chunk_graph.chunk_table[chunk_idx];
      chunk
        .module_idx_to_render_concatenated_module
        .insert(idx, rendered_concatenated_module_parts);
    }

    let has_error = diagnostics.iter().any(|diagnostic| diagnostic.severity() == Severity::Error);
    self.link_output.diagnostics.extend(diagnostics);
    if has_error {
      let errors = self.link_output.diagnostics.extract_errors();
      Err(errors)?;
    }

    self.finalize_inline_copies(
      chunk_graph,
      &mut ast_table,
      resolved_file_urls,
      used_symbol_refs,
      order_state,
      final_esm_init_metadata,
    )?;

    if transfer_recipients.is_empty() {
      return Ok(printed_modules);
    }
    // Runs after every finalizer (including `finalize_inline_copies` above): the fragments
    // already carry canonical names, so the recipients are never re-finalized, and donor IDs
    // never meet recipient side tables. See internal-docs/ast-mutation/implementation.md.
    let printed_recipients = ast_table
      .par_iter_mut_enumerated()
      .filter_map(|(idx, ast_slot)| {
        let recs = transfer_recipients.get(&idx)?;
        let mut ast = writable_ecma_ast(ast_slot.take()?);
        // A recipient has `WrapKind::None`, so it is not in a deferred group and has no group body.
        debug_assert!(matches!(
          self.link_output.metas[idx].concatenated_wrapped_module_kind,
          ConcatenateWrappedModuleKind::None
        ));
        // Prepend in `insert_map` order.
        // SAFETY: Each donated statement is cloned into the recipient arena before insertion.
        unsafe { ast.program_cell_mut() }.with_mut(|fields| {
          fields.program.body.splice(
            0..0,
            recs
              .iter()
              .filter_map(|key| transferred_imports.get(key))
              .flat_map(|fragment| fragment.clone_body_in(fields.allocator)),
          );
        });
        let module = self.link_output.module_table[idx].as_normal().unwrap();
        Some((idx, self.print_module(module, ast, None)))
      })
      .collect::<Vec<_>>();
    for (idx, printed) in printed_recipients {
      printed_modules[idx] = Some(printed);
    }

    Ok(printed_modules)
  }

  fn print_module(
    &self,
    module: &NormalModule,
    mut ast: EcmaAst,
    group_body_start: Option<usize>,
  ) -> ModuleRenderOutput {
    let group_body = group_body_start.map(|body_start| {
      Box::new(render_normal_module_group_body(module, self.options, &mut ast, body_start))
    });
    let initial_indent =
      u32::from(matches!(self.options.format, OutputFormat::Iife | OutputFormat::Umd));
    ModuleRenderOutput {
      group_body,
      ..render_normal_module(module, self.options, &mut ast, initial_indent)
    }
  }
}
