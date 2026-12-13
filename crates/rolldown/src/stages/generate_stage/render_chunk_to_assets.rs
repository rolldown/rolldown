use std::{ops::Deref, sync::Arc};

use futures::future::try_join_all;
use oxc_index::{IndexVec, index_vec};
use oxc_str::CompactStr;
use rolldown_common::{
  Asset, ChunkIdx, ConcatenateWrappedModuleKind, EmittedChunkInfo, InsChunkIdx, InstantiatedChunk,
  InstantiationKind, ModuleRenderOutput, Output, OutputAsset, OutputChunk, SharedFileEmitter,
  SymbolRef, UsedSymbolRefs,
};
use rolldown_devtools::{action, trace_action, trace_action_enabled};
use rolldown_error::{BuildResult, Diagnostics};
use rolldown_utils::{
  indexmap::FxIndexMap,
  rayon::{IntoParallelIterator, ParallelIterator},
};
use rustc_hash::FxHashMap;

use crate::{
  BundleOutput,
  chunk_graph::ChunkGraph,
  ecmascript::ecma_generator::{EcmaGenerator, is_final_chunk_deferred_writes_strict},
  type_alias::{AssetVec, IndexChunkToInstance, IndexInstantiatedChunks, IndexModuleRenderOutput},
  types::generator::{DeferredWriteStrictCheck, GenerateContext},
  utils::{
    augment_chunk_hash::augment_chunk_hash,
    chunk::{finalize_chunks::finalize_assets, render_chunk_exports::get_export_items},
    render_chunks::render_chunks,
    render_ecma_module::{RenderEcmaModuleOutput, render_ecma_module, render_grouped_ecma_module},
  },
};

use super::{CarriedRender, GenerateStage, minify_chunks::ChunkMinifier};

type PendingDeferredWriteChecks = FxHashMap<InsChunkIdx, DeferredWriteStrictCheck>;

impl GenerateStage<'_> {
  pub async fn render_chunk_to_assets(
    &mut self,
    chunk_graph: &ChunkGraph,
    printed_modules: IndexModuleRenderOutput,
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
    let (mut instantiated_chunks, index_chunk_to_instance, mut pending_deferred_write_checks) =
      self
        .instantiate_chunks(
          chunk_graph,
          printed_modules,
          &mut diagnostics,
          used_symbol_refs,
          order_state,
          inline_renders,
        )
        .await?;

    self.trace_action_package_graph_ready(chunk_graph, &instantiated_chunks);
    self.trace_action_module_rendered(&instantiated_chunks);

    // Chunks are minified inside `render_chunks`, each right after its `renderChunk` hooks.
    // `augmentChunkHash` runs afterwards; minification changes nothing that hook receives.
    let minifier =
      ChunkMinifier::new(self.options, &instantiated_chunks, &mut diagnostics)?.map(Arc::new);
    diagnostics.extend(
      render_chunks(
        self.plugin_driver,
        &mut instantiated_chunks,
        self.options,
        &chunk_graph.chunk_table,
        &self.link_output.module_table,
        minifier.as_ref(),
        &mut pending_deferred_write_checks,
      )
      .await?,
    );

    augment_chunk_hash(self.plugin_driver, &mut instantiated_chunks).await?;

    let mangle_cache = minifier.and_then(|minifier| {
      Arc::into_inner(minifier).expect("minify jobs have finished").into_mangle_cache()
    });

    for (&ins_idx, check) in &mut pending_deferred_write_checks {
      let chunk = &instantiated_chunks[ins_idx];
      if let Some(range) = check.module_byte_range.take() {
        check.module_byte_range = shift_module_range_for_post_banner_footer(chunk, range);
      } else if chunk.post_banner.is_some() || chunk.post_footer.is_some() {
        check.module_byte_range = chunk_body_range_after_post_banner_footer(chunk);
      }
    }

    Self::post_banner_footer(&mut instantiated_chunks)?;

    if !pending_deferred_write_checks.is_empty() {
      let mut ordered: Vec<_> = pending_deferred_write_checks.into_iter().collect();
      ordered.sort_unstable_by_key(|(ins_idx, _)| *ins_idx);
      for (ins_idx, check) in ordered {
        let is_strict = instantiated_chunks[ins_idx].content.try_as_inner_str().is_ok_and(|code| {
          is_final_chunk_deferred_writes_strict(
            self.options.format,
            code,
            check.module_byte_range,
            check.strict_inner_before_minify,
            check.code_modified,
            &check.writes,
          )
        });
        if !is_strict {
          diagnostics.extend(check.diagnostics);
        }
      }
    }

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
          let ecma_meta = *ecma_meta;
          let immutable = ecma_meta
            .preliminary_filename
            .hash_placeholder()
            .is_some_and(|placeholders| !placeholders.is_empty());
          let preliminary_filename = ecma_meta.preliminary_filename.to_string();
          let (name, is_entry, is_dynamic_entry, facade_module_id, modules, exports, module_ids) =
            match Arc::try_unwrap(ecma_meta.rendered_chunk) {
              Ok(rc) => (
                rc.name,
                rc.is_entry,
                rc.is_dynamic_entry,
                rc.facade_module_id,
                rc.modules,
                rc.exports,
                rc.module_ids,
              ),
              Err(rc) => (
                rc.name.clone(),
                rc.is_entry,
                rc.is_dynamic_entry,
                rc.facade_module_id.clone(),
                rc.modules.clone(),
                rc.exports.clone(),
                rc.module_ids.clone(),
              ),
            };
          output.push(Output::Chunk(Arc::new(OutputChunk {
            name,
            filename,
            immutable,
            code,
            is_entry,
            is_dynamic_entry,
            facade_module_id,
            modules,
            exports,
            module_ids,
            imports: ecma_meta.imports,
            dynamic_imports: ecma_meta.dynamic_imports,
            map,
            sourcemap_filename: ecma_meta.sourcemap_filename,
            preliminary_filename,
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
    Ok(BundleOutput { assets: output, warnings, mangle_cache, hmr_generation: None })
  }

  #[tracing::instrument(level = "debug", skip_all)]
  async fn instantiate_chunks(
    &self,
    chunk_graph: &ChunkGraph,
    printed_modules: IndexModuleRenderOutput,
    diagnostics: &mut Diagnostics,
    used_symbol_refs: &UsedSymbolRefs,
    order_state: &super::order_wrap_state::OrderWrapState,
    mut inline_renders: FxHashMap<ChunkIdx, Vec<CarriedRender>>,
  ) -> BuildResult<(IndexInstantiatedChunks, IndexChunkToInstance, PendingDeferredWriteChecks)> {
    let mut index_chunk_to_instance: IndexChunkToInstance =
      index_vec![None; chunk_graph.chunk_table.len()];
    let mut index_instantiated_chunks: IndexInstantiatedChunks =
      IndexVec::with_capacity(chunk_graph.chunk_table.len());
    let mut pending_deferred_write_checks = FxHashMap::default();
    let rendered_modules_by_chunk = self.prepare_chunk_modules(chunk_graph, printed_modules);
    let render_export_items_index_vec = &chunk_graph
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

    let chunks = rendered_modules_by_chunk
      .into_iter()
      .enumerate()
      .filter_map(|(idx, rendered_modules)| {
        let chunk_idx = ChunkIdx::from(idx);
        // A record is no file; its modules are printed by the files that carry it.
        if chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx)
          || self.inline_state.is_record(chunk_idx)
        {
          return None;
        }
        let ctx = GenerateContext {
          chunk_idx,
          chunk: chunk_graph.chunk_table.get(chunk_idx)?,
          options: self.options,
          link_output: self.link_output,
          used_symbol_refs,
          order_wrap_state: order_state,
          hoisted_keep_names: &self.hoisted_keep_names,
          chunk_graph,
          plugin_driver: self.plugin_driver,
          render_export_items_index_vec,
          resolved_paths: self.resolved_paths.as_ref(),
          inline_state: &self.inline_state,
          carried_renders: inline_renders.remove(&chunk_idx).unwrap_or_default(),
          dev_rows: self.dev_rows,
        };
        Some((ctx, rendered_modules))
      })
      .collect::<Vec<_>>();

    // Build plugin-visible module metadata in parallel, then run hooks in chunk order.
    let generators = chunks
      .into_par_iter()
      .map(|(ctx, modules)| EcmaGenerator::new(ctx, modules))
      .collect::<Vec<_>>();
    let outputs = if matches!(
      self.options.format,
      rolldown_common::OutputFormat::Esm | rolldown_common::OutputFormat::Cjs
    ) {
      let chunks = try_join_all(generators.into_iter().map(|mut generator| async move {
        let addons = generator.addons().await?;
        Ok::<_, anyhow::Error>((generator, addons))
      }))
      .await?;
      chunks
        .into_par_iter()
        .map(|(generator, addons)| Ok(generator.assemble_module(addons)))
        .collect()
    } else {
      // IIFE and UMD rendering can call the asynchronous globals option.
      try_join_all(generators.into_iter().map(EcmaGenerator::instantiate_wrapped)).await?
    };
    outputs.into_iter().for_each(|result| match result {
      Ok(generate_output) => {
        let base_chunk_idx = generate_output.chunk.originate_from;
        let ins_chunk_idx = index_instantiated_chunks.push(generate_output.chunk);
        index_chunk_to_instance[base_chunk_idx] = Some(ins_chunk_idx);
        diagnostics.extend(generate_output.warnings);
        if let Some(check) = generate_output.deferred_write_check {
          pending_deferred_write_checks.insert(ins_chunk_idx, check);
        }
      }
      Err(e) => diagnostics.extend(e.into_vec()),
    });

    Ok((index_instantiated_chunks, index_chunk_to_instance, pending_deferred_write_checks))
  }

  fn prepare_chunk_modules(
    &self,
    chunk_graph: &ChunkGraph,
    mut printed_modules: IndexModuleRenderOutput,
  ) -> Vec<Vec<Option<RenderEcmaModuleOutput>>> {
    let mut results: Vec<Vec<Option<RenderEcmaModuleOutput>>> = chunk_graph
      .chunk_table
      .iter_enumerated()
      .map(|(chunk_idx, chunk)| {
        if chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx)
          || self.inline_state.is_record(chunk_idx)
        {
          Vec::new()
        } else {
          (0..chunk.modules.len()).map(|_| None).collect()
        }
      })
      .collect();

    let mut jobs: Vec<(usize, usize, rolldown_common::ModuleIdx, ModuleRenderOutput)> = Vec::new();
    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      if chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx)
        || self.inline_state.is_record(chunk_idx)
      {
        continue;
      }
      let ci = chunk_idx.index();
      for (slot_idx, &mod_idx) in chunk.modules.iter().enumerate() {
        if self.link_output.module_table[mod_idx].is_normal()
          && let Some(codegen_ret) = printed_modules[mod_idx].take()
        {
          jobs.push((ci, slot_idx, mod_idx, codegen_ret));
        }
      }
    }
    drop(printed_modules);

    let prepared: Vec<(usize, usize, RenderEcmaModuleOutput)> = jobs
      .into_par_iter()
      .map(|(ci, slot_idx, mod_idx, codegen_ret)| {
        let m = self.link_output.module_table[mod_idx].as_normal().expect("checked normal above");
        let render = if matches!(
          self.link_output.metas[m.idx].concatenated_wrapped_module_kind,
          ConcatenateWrappedModuleKind::None
        ) {
          render_ecma_module(m, self.options, codegen_ret)
        } else {
          render_grouped_ecma_module(m, self.options, codegen_ret)
        };
        (ci, slot_idx, render)
      })
      .collect();

    for (ci, slot_idx, render) in prepared {
      results[ci][slot_idx] = Some(render);
    }
    results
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

fn shift_module_range_for_post_banner_footer(
  chunk: &InstantiatedChunk,
  range: std::ops::Range<usize>,
) -> Option<std::ops::Range<usize>> {
  if chunk.post_banner.is_none() && chunk.post_footer.is_none() {
    return Some(range);
  }
  let content = chunk.content.try_as_inner_str().ok()?;
  let (shebang_end, has_shebang) = crate::utils::shebang::find_shebang_end(content);
  let mut rest_offset = 0;
  if has_shebang {
    rest_offset += content[..shebang_end].trim_end().len() + 1;
  }
  if let Some(post_banner) = &chunk.post_banner {
    rest_offset += post_banner.len() + 1;
  }
  let start = range.start.checked_sub(shebang_end)? + rest_offset;
  let end = range.end.checked_sub(shebang_end)? + rest_offset;
  Some(start..end)
}

fn chunk_body_range_after_post_banner_footer(
  chunk: &InstantiatedChunk,
) -> Option<std::ops::Range<usize>> {
  let content = chunk.content.try_as_inner_str().ok()?;
  let (shebang_end, _) = crate::utils::shebang::find_shebang_end(content);
  shift_module_range_for_post_banner_footer(chunk, shebang_end..content.len())
}
