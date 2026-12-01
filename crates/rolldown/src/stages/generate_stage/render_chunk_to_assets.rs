use std::{ops::Deref, sync::Arc};

use futures::future::try_join_all;
use oxc_index::{IndexVec, index_vec};
use oxc_str::CompactStr;
use rolldown_common::{
  Asset, ChunkIdx, EmittedChunkInfo, InstantiationKind, ModuleIdx, ModuleRenderOutput, Output,
  OutputAsset, OutputChunk, SharedFileEmitter, SymbolRef, UsedSymbolRefs,
};
use rolldown_devtools::{action, trace_action, trace_action_enabled};
use rolldown_error::{BuildResult, Diagnostics};
use rolldown_utils::{
  index_vec_ext::IndexVecExt as _,
  indexmap::FxIndexMap,
  rayon::{IntoParallelIterator, ParallelIterator},
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  BundleOutput,
  chunk_graph::ChunkGraph,
  ecmascript::ecma_generator::EcmaGenerator,
  type_alias::{AssetVec, IndexChunkToInstance, IndexEcmaAst, IndexInstantiatedChunks},
  types::generator::GenerateContext,
  utils::{
    augment_chunk_hash::augment_chunk_hash,
    chunk::{finalize_chunks::finalize_assets, render_chunk_exports::get_export_items},
    render_chunks::render_chunks,
  },
};

use super::{CarriedRender, GenerateStage, chunk_ast_dce, minify_chunks::ChunkMinifier};

type ChunkCodegenRets = Vec<Vec<Option<ModuleRenderOutput>>>;
type OwnedChunks = FxHashMap<ChunkIdx, std::pin::Pin<Box<chunk_ast_dce::ChunkAst>>>;
type PrintedChunks = FxHashMap<ChunkIdx, chunk_ast_dce::PrintedChunk>;

struct InstantiatedChunks {
  chunks: IndexInstantiatedChunks,
  instance: IndexChunkToInstance,
  /// Chunks optimized on their AST before rendering.
  optimized: FxHashSet<ChunkIdx>,
  property_cache: Option<oxc::minifier::ManglePropertyCache>,
  /// Chunks whose retained AST is optimized after the render hooks.
  pending: FxHashMap<ChunkIdx, chunk_ast_dce::PendingChunk>,
  /// Chunks whose rendered text enters the optimizer (addons, or glue the AST path does not build).
  rendered_text: FxHashSet<ChunkIdx>,
}

impl GenerateStage<'_> {
  pub async fn render_chunk_to_assets(
    &mut self,
    chunk_graph: &ChunkGraph,
    ast_table: IndexEcmaAst,
    used_symbol_refs: &UsedSymbolRefs,
    order_state: &super::order_wrap_state::OrderWrapState,
  ) -> BuildResult<BundleOutput> {
    // Move the mixed-severity accumulator out of `link_output` so it can be
    // passed by `&mut` to `instantiate_chunks` (which borrows `&self`, and so
    // cannot also borrow `self.link_output.diagnostics`). The split into
    // warnings vs. errors is deferred to the end of the function, where their
    // fates finally diverge (errors -> `Err`, warnings -> `BundleOutput`).
    let mut diagnostics = std::mem::take(&mut self.link_output.diagnostics);
    let inline_renders = std::mem::take(&mut self.inline_renders);
    // `ast_table` is threaded by value into `create_chunk_to_codegen_ret_map`
    // (the last reader), which frees each module's AST as soon as it is printed
    // and drops the rest at scope exit — releasing the per-module bumpalo arenas
    // before minification (in `render_chunks`) and `finalize_assets` allocate.
    let render_export_items_index_vec: &IndexVec<ChunkIdx, _> = &chunk_graph
      .chunk_table
      .chunks
      .iter()
      .map(|item| {
        let mut map: FxIndexMap<SymbolRef, Vec<CompactStr>> = FxIndexMap::default();
        get_export_items(item).into_iter().for_each(|(k, v)| {
          map.entry(v).or_default().push(k);
        });
        map
      })
      .collect();
    let InstantiatedChunks {
      chunks: mut instantiated_chunks,
      instance: index_chunk_to_instance,
      optimized: ast_dce_chunks,
      property_cache: ast_property_cache,
      pending: pending_ast,
      rendered_text,
    } = self
      .instantiate_chunks(
        chunk_graph,
        ast_table,
        &mut diagnostics,
        used_symbol_refs,
        order_state,
        inline_renders,
        render_export_items_index_vec,
      )
      .await?;

    self.trace_action_package_graph_ready(chunk_graph, &instantiated_chunks);
    self.trace_action_module_rendered(&instantiated_chunks);

    let this = &*self;
    let make_ctx = |chunk_idx: ChunkIdx| GenerateContext {
      chunk_idx,
      chunk: &chunk_graph.chunk_table[chunk_idx],
      options: this.options,
      link_output: this.link_output,
      used_symbol_refs,
      order_wrap_state: order_state,
      chunk_graph,
      plugin_driver: this.plugin_driver,
      module_id_to_codegen_ret: vec![],
      group_body_codegen_rets: FxHashMap::default(),
      render_export_items_index_vec,
      resolved_paths: this.resolved_paths.as_ref(),
      inline_state: &this.inline_state,
      carried_renders: vec![],
      hoisted_keep_names: &this.hoisted_keep_names,
      chunk_ast_dce: None,
      defer_ast: false,
    };
    // Each chunk is minified inside `render_chunks`, right after its own `renderChunk` hooks.
    // `augmentChunkHash` runs afterwards and receives the preliminary metadata snapshots; the
    // final metadata of retained ASTs is published by `finish`.
    // See internal-docs/chunk-ast-minify/implementation.md ("Render hooks").
    let minifier = ChunkMinifier::new(
      this.options,
      &this.link_output.module_table,
      &instantiated_chunks,
      ast_dce_chunks,
      ast_property_cache,
      pending_ast,
      rendered_text,
      make_ctx,
    )?;
    let (render_warnings, minified) = render_chunks(
      this.plugin_driver,
      &mut instantiated_chunks,
      this.options,
      &chunk_graph.chunk_table,
      &this.link_output.module_table,
      minifier.as_ref(),
    )
    .await?;
    minified?;
    diagnostics.extend(render_warnings);

    augment_chunk_hash(this.plugin_driver, &mut instantiated_chunks).await?;

    let mangle_cache = match minifier {
      Some(minifier) => minifier.finish(&mut instantiated_chunks)?,
      None => None,
    };

    Self::post_banner_footer(&mut instantiated_chunks)?;

    let assets = finalize_assets(
      chunk_graph,
      self.link_output,
      instantiated_chunks,
      &index_chunk_to_instance,
      self.options.hash_characters,
      self.options,
      self.resolved_paths.as_ref(),
    )
    .await?;

    // Set emitted chunk info for file emitter, it should be set before call generate_bundle hook
    set_emitted_chunk_filenames(&self.plugin_driver.file_emitter, &assets, chunk_graph);

    Self::trace_action_assets_ready(&assets);

    let mut output = Vec::with_capacity(assets.len());
    for Asset { map, meta: rendered_chunk, content: code, filename, .. } in assets {
      match rendered_chunk {
        InstantiationKind::Ecma(ecma_meta) => {
          let code = code.try_into_string()?;
          let rendered_chunk = ecma_meta.rendered_chunk;
          output.push(Output::Chunk(Arc::new(OutputChunk {
            name: rendered_chunk.name.clone(),
            filename,
            immutable: ecma_meta
              .preliminary_filename
              .hash_placeholder()
              .is_some_and(|placeholders| !placeholders.is_empty()),
            code,
            is_entry: rendered_chunk.is_entry,
            is_dynamic_entry: rendered_chunk.is_dynamic_entry,
            facade_module_id: rendered_chunk.facade_module_id.clone(),
            modules: rendered_chunk.modules.clone(),
            exports: rendered_chunk.exports.clone(),
            module_ids: rendered_chunk.module_ids.clone(),
            imports: ecma_meta.imports,
            dynamic_imports: ecma_meta.dynamic_imports,
            map,
            sourcemap_filename: ecma_meta.sourcemap_filename,
            preliminary_filename: ecma_meta.preliminary_filename.to_string(),
          })));
        }
        InstantiationKind::Sourcemap(sourcemap_meta) => {
          output.push(Output::Asset(Arc::new(OutputAsset {
            filename,
            immutable: false,
            source: code,
            original_file_names: sourcemap_meta.original_file_names,
            names: sourcemap_meta.names,
          })));
        }
      }
    }

    // The chunks order make sure the entry chunk at first, the assets at last, see https://github.com/rollup/rollup/blob/master/src/rollup/rollup.ts#L266
    output.sort_unstable_by(|a, b| {
      let a_type = get_sorting_file_type(a) as u8;
      let b_type = get_sorting_file_type(b) as u8;
      if a_type == b_type {
        return a.filename().cmp(b.filename());
      }
      a_type.cmp(&b_type)
    });

    // Now that all diagnostics are collected, drain by severity: any error
    // aborts the build, otherwise the warnings ride out on the `BundleOutput`.
    // `into_result` fast-paths the common no-error case, skipping the partition.
    let warnings = diagnostics.into_result()?;
    Ok(BundleOutput { assets: output, warnings, mangle_cache })
  }

  #[tracing::instrument(level = "debug", skip_all)]
  #[expect(
    clippy::too_many_arguments,
    reason = "the export items are shared with post-hook assembly of deferred chunks"
  )]
  async fn instantiate_chunks(
    &self,
    chunk_graph: &ChunkGraph,
    ast_table: IndexEcmaAst,
    diagnostics: &mut Diagnostics,
    used_symbol_refs: &UsedSymbolRefs,
    order_state: &super::order_wrap_state::OrderWrapState,
    mut inline_renders: FxHashMap<ChunkIdx, Vec<CarriedRender>>,
    render_export_items_index_vec: &IndexVec<ChunkIdx, FxIndexMap<SymbolRef, Vec<CompactStr>>>,
  ) -> BuildResult<InstantiatedChunks> {
    let mut index_chunk_to_instance: IndexChunkToInstance =
      index_vec![None; chunk_graph.chunk_table.len()];
    let mut index_instantiated_chunks: IndexInstantiatedChunks =
      IndexVec::with_capacity(chunk_graph.chunk_table.len());
    let mut ast_table = ast_table;
    let group_bodies_by_chunk = self.print_deferred_group_bodies(chunk_graph, &mut ast_table);
    let (chunk_index_to_codegen_rets, mut printed_chunks) = self.create_chunk_to_codegen_ret_map(
      chunk_graph,
      ast_table,
      used_symbol_refs,
      order_state,
      render_export_items_index_vec,
      &mut inline_renders,
    )?;
    let ast_dce_chunks: FxHashSet<ChunkIdx> = printed_chunks.keys().copied().collect();
    let minify_enabled = !matches!(self.options.minify, rolldown_common::MinifyOptions::Disabled);
    let mut property_cache = None;
    let mut pending_ast = FxHashMap::default();
    let mut rendered_text = FxHashSet::default();

    try_join_all(
      chunk_index_to_codegen_rets
        .into_iter()
        .zip(group_bodies_by_chunk)
        .enumerate()
        .filter_map(|(idx, (module_id_to_codegen_ret, group_body_codegen_rets))| {
          let chunk_idx =
            ChunkIdx::from_raw(u32::try_from(idx).expect("chunk index should fit in u32"));
          // A record is no file; its modules are printed by the files that carry it.
          if chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx)
            || self.inline_state.is_record(chunk_idx)
          {
            return None;
          }
          let chunk = chunk_graph.chunk_table.get(chunk_idx)?;
          let carried_renders = inline_renders.remove(&chunk_idx).unwrap_or_default();
          let chunk_ast_dce = printed_chunks.remove(&chunk_idx);
          Some((
            chunk_idx,
            chunk,
            module_id_to_codegen_ret,
            group_body_codegen_rets,
            carried_renders,
            chunk_ast_dce,
          ))
        })
        .map(
          |(
            chunk_idx,
            chunk,
            module_id_to_codegen_ret,
            group_body_codegen_rets,
            carried_renders,
            chunk_ast_dce,
          )| {
            let resolved_paths = self.resolved_paths.as_ref();
            async move {
              let mut ecma_ctx = GenerateContext {
                chunk_idx,
                chunk,
                options: self.options,
                link_output: self.link_output,
                used_symbol_refs,
                order_wrap_state: order_state,
                chunk_graph,
                plugin_driver: self.plugin_driver,
                module_id_to_codegen_ret,
                group_body_codegen_rets,
                render_export_items_index_vec,
                resolved_paths,
                inline_state: &self.inline_state,
                carried_renders,
                hoisted_keep_names: &self.hoisted_keep_names,
                chunk_ast_dce: None,
                defer_ast: false,
              };
              let mut pending = None;
              let mut wrapped = None;
              // Glue that only the text renderers build: optimize the rendered text instead.
              let text_route = chunk_ast_dce.is_none()
                && minify_enabled
                && chunk_ast_dce::needs_text_route(&ecma_ctx);
              match chunk_ast_dce {
                Some(chunk_ast_dce::PrintedChunk::Optimized(output)) => {
                  ecma_ctx.chunk_ast_dce = Some(output);
                }
                Some(chunk_ast_dce::PrintedChunk::Deferred(prepared)) => {
                  if matches!(
                    self.options.format,
                    rolldown_common::OutputFormat::Iife | rolldown_common::OutputFormat::Umd
                  ) || self.options.is_dev_mode_enabled()
                    || self.inline_state.has_records()
                    || chunk_ast_dce::complete_program(self.options, self.plugin_driver)
                  {
                    wrapped = Some(prepared);
                  } else {
                    pending = Some(prepared.into_pending());
                  }
                  ecma_ctx.defer_ast = true;
                }
                None => {}
              }
              let mut result = EcmaGenerator::instantiate_chunk(&mut ecma_ctx).await?;
              if let Ok(output) = &mut result {
                if text_route {
                  output.minify_rendered_text = true;
                }
                if let Some(prepared) = wrapped {
                  if chunk_ast_dce::complete_program(self.options, self.plugin_driver) {
                    // Arbitrary addon fragments can change tokenization and statement boundaries
                    // across module text. Parse their actual rendered input after hooks, using the
                    // shared optimizer. See internal-docs/chunk-ast-minify/implementation.md.
                    output.minify_rendered_text = true;
                  } else {
                    pending = match prepared.into_wrapped(
                      &ecma_ctx,
                      output.wrapped_plan.take().expect("wrapped format plan"),
                    ) {
                      Ok(pending) => Some(pending),
                      Err(errors) => return Ok(Err(errors)),
                    };
                  }
                } else if let Some(owner) = &mut pending {
                  let (prefix, suffix) =
                    output.envelope.take().expect("deferred rendering envelope");
                  owner.set_envelope(prefix, suffix);
                }
                output.pending_ast = pending;
              }
              Ok::<_, anyhow::Error>(result)
            }
          },
        ),
    )
    .await?
    .into_iter()
    .for_each(|result| match result {
      Ok(mut generate_output) => {
        let base_chunk_idx = generate_output.chunk.originate_from;
        if generate_output.minify_rendered_text {
          rendered_text.insert(base_chunk_idx);
        }
        if let Some(pending) = generate_output.pending_ast.take() {
          pending_ast.insert(base_chunk_idx, pending);
        }
        if let Some(cache) = generate_output.property_cache.take() {
          if property_cache.is_some() {
            diagnostics.extend([rolldown_error::BuildDiagnostic::invalid_option(
              rolldown_error::InvalidOptionType::ManglePropertiesWithMultipleChunks,
            )]);
          } else {
            property_cache = Some(cache);
          }
        }
        let ins_chunk_idx = index_instantiated_chunks.push(generate_output.chunk);
        index_chunk_to_instance[base_chunk_idx] = Some(ins_chunk_idx);
        diagnostics.extend(generate_output.warnings);
      }
      Err(e) => diagnostics.extend(e.into_vec()),
    });

    Ok(InstantiatedChunks {
      chunks: index_instantiated_chunks,
      instance: index_chunk_to_instance,
      optimized: ast_dce_chunks,
      property_cache,
      pending: pending_ast,
      rendered_text,
    })
  }

  /// Prints the body of each root and member of a deferred group on its own, and removes it from
  /// the AST of the module (`render_normal_module_group_body`). The AST keeps the top-level
  /// declarations, and `create_chunk_to_codegen_ret_map` prints them. Returns the printed bodies
  /// of each chunk.
  /// See internal-docs/import-defer/implementation.md ("Rendering").
  fn print_deferred_group_bodies(
    &self,
    chunk_graph: &ChunkGraph,
    ast_table: &mut IndexEcmaAst,
  ) -> Vec<FxHashMap<ModuleIdx, ModuleRenderOutput>> {
    let mut bodies_by_chunk =
      (0..chunk_graph.chunk_table.len()).map(|_| FxHashMap::default()).collect::<Vec<_>>();
    // Only `group_deferred_modules` makes groups. A build with no groups does not read the
    // modules here.
    if chunk_graph.chunk_table.iter().all(|chunk| chunk.module_groups.is_empty()) {
      return bodies_by_chunk;
    }
    let body_starts = chunk_graph
      .chunk_table
      .iter()
      .flat_map(|chunk| &chunk.module_idx_to_render_concatenated_module)
      .filter_map(|(&module_idx, parts)| Some((module_idx, parts.body_start?)))
      .collect::<FxHashMap<_, _>>();
    if body_starts.is_empty() {
      return bodies_by_chunk;
    }
    let bodies = ast_table
      .par_iter_mut_enumerated()
      .filter_map(|(module_idx, ast)| {
        let body_start = *body_starts.get(&module_idx)?;
        let module = self.link_output.module_table[module_idx].as_normal()?;
        let body = crate::utils::render_ecma_module::render_normal_module_group_body(
          module,
          self.options,
          ast.as_mut()?,
          body_start,
        );
        Some((module_idx, body))
      })
      .collect::<Vec<_>>();
    for (module_idx, body) in bodies {
      let chunk_idx = chunk_graph.module_to_chunk[module_idx]
        .expect("a module of a deferred group is in a chunk");
      bodies_by_chunk[chunk_idx.index()].insert(module_idx, body);
    }
    bodies_by_chunk
  }

  /// Create a IndexVecMap from chunk index to related modules codegen return list.
  /// e.g.
  /// modules of chunk1: [ecma1, ecma2, external1]
  /// modules of chunk2: [ecma3, external2]
  /// ret: [
  ///   [Some(ecma1_codegen), Some(ecma2_codegen), None],
  ///   [Some(ecma3_codegen), None],
  /// ]
  ///
  /// This is the last reader of `ast_table`. Each module's AST moves into the work list of the
  /// chunk that prints it and is dropped as soon as that module is printed, so the per-module
  /// arenas are released while the other chunks are still rendering. Holding every AST until
  /// the last chunk is printed would stack the whole AST table on top of all the codegen output.
  /// A module printed by more than one chunk keeps its AST in `ast_table` until the end.
  fn create_chunk_to_codegen_ret_map(
    &self,
    chunk_graph: &ChunkGraph,
    mut ast_table: IndexEcmaAst,
    used_symbol_refs: &UsedSymbolRefs,
    order_state: &super::order_wrap_state::OrderWrapState,
    render_export_items_index_vec: &IndexVec<ChunkIdx, FxIndexMap<SymbolRef, Vec<CompactStr>>>,
    inline_renders: &mut FxHashMap<ChunkIdx, Vec<CarriedRender>>,
  ) -> BuildResult<(ChunkCodegenRets, PrintedChunks)> {
    // Eligible chunks consume their ASTs into a private owner that retains every arena during
    // preparation, parallel printing, and unwind. See internal-docs/chunk-ast-minify/implementation.md.
    let mut owned_chunks = self.take_chunk_asts(
      chunk_graph,
      &mut ast_table,
      used_symbol_refs,
      order_state,
      render_export_items_index_vec,
      inline_renders,
    );
    let needs_extra_indent = matches!(
      self.options.format,
      rolldown_common::OutputFormat::Iife | rolldown_common::OutputFormat::Umd
    );
    let mut print_count: IndexVec<ModuleIdx, u32> = index_vec![0; ast_table.len()];
    for (chunk_idx, item) in chunk_graph.chunk_table.iter_enumerated() {
      // A record's modules were finalized and printed per carrier; its own ASTs stay untouched.
      if self.inline_state.is_record(chunk_idx) || owned_chunks.contains_key(&chunk_idx) {
        continue;
      }
      for &module_idx in &item.modules {
        print_count[module_idx] += 1;
      }
    }
    // Text chunks release each module's AST as soon as it is printed (it moves into the chunk's
    // work list); a module printed by more than one chunk keeps its AST in `ast_table`.
    let work = chunk_graph
      .chunk_table
      .iter_enumerated()
      .map(|(chunk_idx, item)| {
        if self.inline_state.is_record(chunk_idx) {
          return (chunk_idx, vec![], None);
        }
        let owned = owned_chunks.remove(&chunk_idx);
        let modules = item
          .modules
          .iter()
          .map(|&module_idx| {
            let owned_ast = if owned.is_none() && print_count[module_idx] == 1 {
              ast_table[module_idx].take()
            } else {
              None
            };
            (module_idx, owned_ast)
          })
          .collect::<Vec<_>>();
        (chunk_idx, modules, owned)
      })
      .collect::<Vec<_>>();
    let shared_ast_table = &ast_table;
    let make_ctx = |chunk_idx: ChunkIdx| GenerateContext {
      chunk_idx,
      chunk: &chunk_graph.chunk_table[chunk_idx],
      options: self.options,
      link_output: self.link_output,
      used_symbol_refs,
      order_wrap_state: order_state,
      chunk_graph,
      plugin_driver: self.plugin_driver,
      module_id_to_codegen_ret: vec![],
      render_export_items_index_vec,
      resolved_paths: self.resolved_paths.as_ref(),
      inline_state: &self.inline_state,
      carried_renders: vec![],
      group_body_codegen_rets: FxHashMap::default(),
      hoisted_keep_names: &self.hoisted_keep_names,
      chunk_ast_dce: None,
      defer_ast: false,
    };
    let minify_options = chunk_ast_dce::build_minify_options(self.options);
    // Each chunk is prepared, printed and (unless it waits for render hooks) released in one job,
    // so the optimizer's scratch state and the printed output of a chunk coexist only with the
    // chunks in flight, not with every chunk's ASTs.
    let results = work
      .into_par_iter()
      .map(|(chunk_idx, modules, owned)| {
        let prepared = owned
          .map(|owned| {
            owned.prepare(
              &make_ctx(chunk_idx),
              minify_options.expect("chunk ASTs are taken only when minifying"),
            )
          })
          .transpose()?;
        // Positions of the chunk's normal modules, as `chunk_ast_dce` numbers them.
        let positions: FxHashMap<ModuleIdx, usize> = if prepared.is_some() {
          modules
            .iter()
            .map(|(idx, _)| *idx)
            .filter(|idx| self.link_output.module_table[*idx].is_normal())
            .enumerate()
            .map(|(pos, idx)| (idx, pos))
            .collect()
        } else {
          FxHashMap::default()
        };
        let initial_indent = u32::from(needs_extra_indent);
        let codegen = modules
          .into_par_iter()
          .map(|(module_idx, owned_ast)| {
            let module = self.link_output.module_table[module_idx].as_normal()?;
            if let Some(prepared) = prepared.as_ref() {
              return Some(prepared.print_module(
                positions[&module_idx],
                module,
                self.options,
                initial_indent,
                &self.link_output.module_table,
              ));
            }
            let ast = owned_ast
              .as_ref()
              .or(shared_ast_table[module_idx].as_ref())
              .expect("should have ast");
            // For a root or a member of a deferred group, the AST has only its declarations
            // here (`print_deferred_group_bodies`).
            Some(crate::utils::render_ecma_module::render_normal_module(
              module,
              self.options,
              ast,
              initial_indent,
            ))
            // `owned_ast` is dropped here, releasing this module's arena.
          })
          .collect::<Vec<_>>();
        // Deferred chunks are assembled after the render hooks (`PendingChunk::assemble`).
        Ok((codegen, prepared.map(|prepared| (chunk_idx, prepared.into_printed()))))
      })
      .collect::<BuildResult<Vec<_>>>()?;
    let mut ret = Vec::with_capacity(results.len());
    let mut printed_chunks = FxHashMap::default();
    for (codegen, printed) in results {
      ret.push(codegen);
      if let Some((idx, printed)) = printed {
        printed_chunks.insert(idx, printed);
      }
    }
    drop(ast_table);
    Ok((ret, printed_chunks))
  }

  /// Takes the finalized ASTs of every eligible chunk into a chunk owner. Each owner is prepared
  /// in its chunk's printing job. See internal-docs/chunk-ast-minify/implementation.md.
  fn take_chunk_asts(
    &self,
    chunk_graph: &ChunkGraph,
    ast_table: &mut IndexEcmaAst,
    used_symbol_refs: &UsedSymbolRefs,
    order_state: &super::order_wrap_state::OrderWrapState,
    render_export_items_index_vec: &IndexVec<ChunkIdx, FxIndexMap<SymbolRef, Vec<CompactStr>>>,
    inline_renders: &mut FxHashMap<ChunkIdx, Vec<CarriedRender>>,
  ) -> OwnedChunks {
    if chunk_ast_dce::build_minify_options(self.options).is_none() {
      return FxHashMap::default();
    }
    let make_ctx = |chunk_idx: ChunkIdx| GenerateContext {
      chunk_idx,
      chunk: &chunk_graph.chunk_table[chunk_idx],
      options: self.options,
      link_output: self.link_output,
      used_symbol_refs,
      order_wrap_state: order_state,
      chunk_graph,
      plugin_driver: self.plugin_driver,
      module_id_to_codegen_ret: vec![],
      render_export_items_index_vec,
      resolved_paths: self.resolved_paths.as_ref(),
      inline_state: &self.inline_state,
      carried_renders: vec![],
      group_body_codegen_rets: FxHashMap::default(),
      hoisted_keep_names: &self.hoisted_keep_names,
      chunk_ast_dce: None,
      defer_ast: false,
    };
    let mut owned_chunks = FxHashMap::default();
    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      if chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx)
        || self.inline_state.is_record(chunk_idx)
      {
        #[cfg(feature = "testing")]
        chunk_ast_dce::record_coverage(
          self.options,
          "chunk",
          "post_chunk_operation_or_inline_record",
          chunk.preliminary_filename.as_deref().map(arcstr::ArcStr::as_str),
        );
        continue;
      }
      let mut asts = Vec::with_capacity(chunk.modules.len());
      for module_idx in &chunk.modules {
        if self.link_output.module_table[*module_idx].as_normal().is_some() {
          asts.push(ast_table[*module_idx].as_ref().expect("should have ast"));
        }
      }
      if let Some(carried) = inline_renders.get(&chunk_idx) {
        asts.extend(
          carried
            .iter()
            .flat_map(|record| record.modules.iter().filter_map(|module| module.ast.as_ref())),
        );
      }
      if chunk_ast_dce::chunk_eligible(&make_ctx(chunk_idx)) {
        let mut owned = chunk_ast_dce::ChunkAst::new(asts.len());
        for module_idx in &chunk.modules {
          if self.link_output.module_table[*module_idx].as_normal().is_some() {
            owned.push(ast_table[*module_idx].take().expect("should have ast"));
          }
        }
        if chunk_ast_dce::retain_inline_asts(self.options, self.plugin_driver)
          && let Some(carried) = inline_renders.get_mut(&chunk_idx)
        {
          owned.push_inline(carried);
        }
        owned_chunks.insert(chunk_idx, owned);
      }
    }
    owned_chunks
  }

  fn trace_action_assets_ready(index_assets: &AssetVec) {
    if trace_action_enabled!() {
      let mut assets = vec![];
      for asset in index_assets {
        assets.push(action::Asset {
          chunk_id: asset.originate_from.map(ChunkIdx::raw),
          content: asset.content.try_as_inner_str().ok().map(str::to_string),
          size: asset.content.as_bytes().len().try_into().unwrap(),
          filename: asset.filename.to_string(),
        });
      }
      let assets_ready = action::AssetsReady { action: "AssetsReady", assets };
      trace_action!(assets_ready);
    }
  }
}

enum SortingFileType {
  EntryChunk = 0,
  SecondaryChunk = 1,
  Asset = 2,
}

#[inline]
fn get_sorting_file_type(output: &Output) -> SortingFileType {
  match output {
    Output::Asset(_) => SortingFileType::Asset,
    Output::Chunk(chunk) => {
      if chunk.is_entry {
        SortingFileType::EntryChunk
      } else {
        SortingFileType::SecondaryChunk
      }
    }
  }
}

pub fn set_emitted_chunk_preliminary_filenames(
  file_emitter: &SharedFileEmitter,
  chunk_graph: &ChunkGraph,
) {
  let reference_ids_by_file = chunk_graph.emitted_chunk_reference_ids_by_file();
  let emitted_chunk_info = chunk_graph
    .chunk_table
    .chunks
    .iter_enumerated()
    .filter_map(|(idx, chunk)| {
      reference_ids_by_file.get(&idx).map(|reference_ids| {
        reference_ids.iter().map(|reference_id| EmittedChunkInfo {
          reference_id: reference_id.clone(),
          filename: chunk
            .preliminary_filename
            .as_ref()
            .expect("Emitted chunk should have filename")
            .deref()
            .clone(),
        })
      })
    })
    .flatten();
  file_emitter.set_emitted_chunk_info(emitted_chunk_info);
}

fn set_emitted_chunk_filenames(
  file_emitter: &SharedFileEmitter,
  assets: &AssetVec,
  chunk_graph: &ChunkGraph,
) {
  let reference_ids_by_file = chunk_graph.emitted_chunk_reference_ids_by_file();
  let emitted_chunk_info = assets
    .iter()
    .filter_map(|asset| {
      asset.originate_from.and_then(|originate_from| {
        reference_ids_by_file.get(&originate_from).map(|reference_ids| {
          reference_ids.iter().map(|reference_id| EmittedChunkInfo {
            reference_id: reference_id.clone(),
            filename: asset.filename.clone(),
          })
        })
      })
    })
    .flatten();
  file_emitter.set_emitted_chunk_info(emitted_chunk_info);
}
