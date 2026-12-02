use oxc::allocator::CloneIn as _;
use oxc_index::IndexVec;
use rolldown_common::{
  ChunkIdx, ConcatenateWrappedModuleKind, ImportRecordIdx, ModuleIdx, ModuleRenderOutput,
  NormalModule, OutputFormat, UsedSymbolRefs,
};
use rolldown_ecmascript::EcmaAst;
use rolldown_error::{BuildResult, Severity};
use rolldown_utils::{index_vec_ext::IndexVecExt as _, rayon::ParallelIterator as _};
use rustc_hash::FxHashMap;
use tracing::debug_span;

use crate::{
  chunk_graph::ChunkGraph,
  module_finalizers::ScopeHoistingFinalizerContext,
  type_alias::{IndexEcmaAst, IndexModuleRenderOutput},
  utils::render_ecma_module::{render_normal_module, render_normal_module_group_body},
};

use super::{
  FinalEsmInitMetadata, GenerateStage, Sealed, chunk_ast_dce,
  inline_common_chunks::{BridgeCallees, bare_bridge_callee},
  resolve_file_urls::ResolvedFileUrls,
};

impl GenerateStage<'_> {
  /// Finalizes and prints the modules. Each AST is freed as soon as it is printed, so that the
  /// memory that finalizers allocate does not add up over all modules.
  ///
  /// The modules of a chunk that the chunk AST minifier optimizes are not printed: their
  /// finalized ASTs stay in the returned table. Every other slot of it is empty.
  /// See internal-docs/chunk-ast-minify/implementation.md ("Module printing").
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn finalize_modules(
    &mut self,
    chunk_graph: &mut ChunkGraph,
    mut ast_table: IndexEcmaAst,
    resolved_file_urls: &ResolvedFileUrls,
    used_symbol_refs: &UsedSymbolRefs,
    order_state: &super::order_wrap_state::OrderWrapState,
    final_esm_init_metadata: &Sealed<FinalEsmInitMetadata>,
  ) -> BuildResult<(IndexModuleRenderOutput, IndexEcmaAst, IndexVec<ChunkIdx, bool>)> {
    let has_enum_inlining = self.link_output.has_enum_inlining;
    let has_required_order_runtime = !order_state.required_runtime_helpers().is_empty();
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
    let ast_route_allowed =
      chunk_ast_dce::ast_route_allowed(self.options, self.plugin_driver, &self.inline_state);
    let mut retained_chunks: IndexVec<ChunkIdx, bool> = chunk_graph
      .chunk_table
      .iter_enumerated()
      .map(|(chunk_idx, _)| {
        ast_route_allowed
          && chunk_ast_dce::may_retain_chunk_asts(
            chunk_graph,
            &self.inline_state,
            &self.link_output.module_table,
            chunk_idx,
          )
      })
      .collect();
    // Strict order lowering can leave assigned modules in removed chunks.
    let strict = self.options.is_strict_execution_order_enabled();

    let finalized = debug_span!("finalize_modules").in_scope(|| {
      ast_table
        .par_iter_mut_enumerated()
        .filter(|(idx, _ast)| {
          self.link_output.module_table[*idx].as_normal().is_some_and(|m| {
            let is_required_order_runtime =
              m.idx == self.link_output.runtime.id() && has_required_order_runtime;
            (self.link_output.metas[m.idx].is_included || is_required_order_runtime)
              // A record's modules are finalized per carrier, on clones, by
              // `finalize_inline_copies` below.
              && chunk_graph.module_to_chunk[*idx].is_some_and(|chunk_idx| {
                (!strict || chunk_graph.chunk_is_live(chunk_idx))
                  && !self.inline_state.is_record(chunk_idx)
              })
          })
        })
        .filter_map(|(idx, ast_slot)| {
          let mut ast = ast_slot.take()?;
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
          ) = ctx.finalize_normal_module(&mut ast, ast_scope);
          if let Some(callees) = bridge_callees.get(&chunk_idx) {
            module_diagnostics.extend(bare_bridge_callee(
              ast.program(),
              callees,
              &module.stable_id,
            ));
          }

          let printed = if transfer_recipients.contains_key(&idx) {
            *ast_slot = Some(ast);
            None
          } else if retained_chunks[chunk_idx] {
            *ast_slot = Some(chunk_ast_dce::compact(ast));
            None
          } else {
            let body_start = rendered_concatenated_wrapped_module_parts.body_start;
            Some(self.print_module(module, ast, body_start))
          };

          let payload = (!transferred_import_record.is_empty()
            || !matches!(concatenated_wrapped_module_kind, ConcatenateWrappedModuleKind::None))
          .then_some((idx, transferred_import_record, rendered_concatenated_wrapped_module_parts));
          Some((payload, module_diagnostics, idx, hoisted_names, printed))
        })
        .collect::<Vec<_>>()
    });

    let mut transferred_imports = FxHashMap::default();
    let mut diagnostics = vec![];
    let mut printed_modules: IndexModuleRenderOutput = ast_table.iter().map(|_| None).collect();
    // The finalized modules whose AST is still in `ast_table`: transfer recipients and the
    // modules of retained chunks.
    let mut unprinted: IndexVec<ModuleIdx, bool> = ast_table.iter().map(|_| false).collect();
    for (payload, module_diagnostics, idx, hoisted_names, printed) in finalized {
      unprinted[idx] = printed.is_none();
      printed_modules[idx] = printed;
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
      &ast_table,
      resolved_file_urls,
      used_symbol_refs,
      order_state,
      final_esm_init_metadata,
    )?;

    // A retained chunk whose finalizers added glue that only the text renderers build is printed
    // like any other chunk.
    for (chunk_idx, retained) in retained_chunks.iter_mut_enumerated() {
      *retained = *retained
        && !chunk_ast_dce::text_route_after_finalize(
          &chunk_graph.chunk_table[chunk_idx],
          &self.hoisted_keep_names,
        );
    }

    let printed_late = self.print_late(
      chunk_graph,
      &mut ast_table,
      &unprinted,
      &retained_chunks,
      &transfer_recipients,
      &transferred_imports,
    );
    for (idx, printed) in printed_late {
      printed_modules[idx] = Some(printed);
    }

    Ok((printed_modules, ast_table, retained_chunks))
  }

  /// Prints the finalized modules whose AST `finalize_modules` kept for later: transfer
  /// recipients, once the transferred statements are prepended, and the modules of chunks that
  /// the chunk AST minifier does not take after all. Empties every slot of `ast_table` except
  /// the ASTs of retained chunks.
  fn print_late(
    &self,
    chunk_graph: &ChunkGraph,
    ast_table: &mut IndexEcmaAst,
    unprinted: &IndexVec<ModuleIdx, bool>,
    retained_chunks: &IndexVec<ChunkIdx, bool>,
    transfer_recipients: &FxHashMap<ModuleIdx, Vec<(ModuleIdx, ImportRecordIdx)>>,
    transferred_imports: &FxHashMap<(ModuleIdx, ImportRecordIdx), EcmaAst>,
  ) -> Vec<(ModuleIdx, ModuleRenderOutput)> {
    // Runs after every finalizer (including `finalize_inline_copies` above): the fragments
    // already carry canonical names, so the recipients are never re-finalized, and donor IDs
    // never meet recipient side tables. See internal-docs/ast-mutation/implementation.md.
    ast_table
      .par_iter_mut_enumerated()
      .filter_map(|(idx, ast_slot)| {
        if !unprinted[idx] {
          // Not finalized (or a record's module, finalized per carrier above): not needed again.
          *ast_slot = None;
          return None;
        }
        if let Some(recs) = transfer_recipients.get(&idx) {
          // A recipient has `WrapKind::None`, so it is not in a deferred group and has no group
          // body.
          debug_assert!(matches!(
            self.link_output.metas[idx].concatenated_wrapped_module_kind,
            ConcatenateWrappedModuleKind::None
          ));
          let ast = ast_slot.as_mut()?;
          // Prepend in `insert_map` order.
          ast.program.with_mut(|fields| {
            fields.program.body.splice(
              0..0,
              recs
                .iter()
                .filter_map(|key| transferred_imports.get(key))
                .flat_map(|fragment| fragment.program().body.iter())
                .map(|stmt| stmt.clone_in(fields.allocator)),
            );
          });
        }
        let chunk_idx = chunk_graph.module_to_chunk[idx]?;
        if retained_chunks[chunk_idx] {
          return None;
        }
        // A retained chunk has no deferred groups (`may_retain_chunk_asts`), so neither a
        // recipient nor a module of a chunk rejected after finalization has a group body.
        let module = self.link_output.module_table[idx].as_normal().unwrap();
        Some((idx, self.print_module(module, ast_slot.take()?, None)))
      })
      .collect::<Vec<_>>()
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
      ..render_normal_module(module, self.options, &ast, initial_indent)
    }
  }
}
