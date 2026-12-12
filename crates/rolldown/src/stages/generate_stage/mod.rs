use std::path::{Path, PathBuf};

use arcstr::ArcStr;
use futures::future::try_join_all;
use oxc_index::IndexVec;
use oxc_str::CompactStr;
use render_chunk_to_assets::set_emitted_chunk_preliminary_filenames;
use rolldown_common::{
  Chunk, ChunkIdx, ChunkKind, ModuleIdx, NormalModule, OutputExports, OutputFormat, PackageJson,
  PathsOutputOption, StaticImport, UsedSymbolRefs, UsedSymbolRefsBuilder, WrapKind,
};
use rolldown_devtools::{action, trace_action, trace_action_enabled};
use rolldown_error::{BuildDiagnostic, BuildResult};
use rolldown_plugin::SharedPluginDriver;
use rolldown_std_utils::{
  PathBufExt as _, absolutize_path_buf, path_buf_to_slash, relative_path_to_slash,
  strip_path_prefix_to_slash,
};
use rolldown_utils::{
  BitSet, dashmap::FxDashMap, hash_placeholder::HashPlaceholderGenerator,
  index_vec_ext::IndexVecExt as _, indexmap::FxIndexSet, node_style_absolute,
  rayon::ParallelIterator as _, url::clean_url,
};
use rustc_hash::{FxHashMap, FxHashSet};
use sugar_path::SugarPath as _;
use tracing::debug_span;

/// Extensions Rollup drops from a preserved module's chunk name and from `[name]`.
/// Any other extension stays, so `card.json` is `card.json` in both places and emits
/// as `card.json.js` instead of taking `card.js` from the real module.
/// https://github.com/rollup/rollup/blob/master/src/Chunk.ts (`NON_ASSET_EXTENSIONS`)
const NON_ASSET_EXTENSIONS: &[&str] = &["js", "jsx", "ts", "tsx", "mjs", "mts", "cjs", "cts"];

/// Removes the extension of the last path segment of `name` if it is in
/// [`NON_ASSET_EXTENSIONS`]. Rollup reads the extension of the sanitized id the same way
/// (`getPreserveModulesChunkNameFromModule`), so another extension (`card.json`) or a trailing
/// dot (`card.`) stays in the name.
fn strip_non_asset_extension(name: &str) -> &str {
  match Path::new(name).extension().and_then(|ext| ext.to_str()) {
    Some(ext) if NON_ASSET_EXTENSIONS.contains(&ext) => {
      name.strip_suffix(ext).and_then(|rest| rest.strip_suffix('.')).unwrap_or(name)
    }
    _ => name,
  }
}

#[derive(Debug)]
struct PreGeneratedChunkName {
  /// The representative name used for symbol deconflicting and chunk binding references.
  representative_chunk_name: ArcStr,
  /// The full chunk name including directory structure relative to `preserveModulesRoot`.
  /// This appears in `PreRenderedChunk.name` and hooks like `entryFileNames`, and it is the
  /// input for the `[name]` placeholder of filename templates.
  chunk_name: ArcStr,
}

type DevtoolsPackageInfoEntry = (action::PackageInfo, FxIndexSet<String>, FxIndexSet<u32>);

/// Representative chunk names keyed by chunk, plus the registry id of every inline common chunk
/// record (records have a name but no file).
type ChunkNamingResult = (FxHashMap<ChunkIdx, ArcStr>, Vec<(ChunkIdx, ArcStr)>);

fn is_devtools_source_importer(module_id: &str, cwd: &str, cwd_slash: &str) -> bool {
  fn is_path_inside(path: &str, parent: &str) -> bool {
    let parent = parent.trim_end_matches(['/', '\\']);
    path == parent
      || path
        .strip_prefix(parent)
        .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('\\'))
  }

  let is_inside_cwd = is_path_inside(module_id, cwd) || is_path_inside(module_id, cwd_slash);
  let is_node_module =
    module_id.contains("/node_modules/") || module_id.contains("\\node_modules\\");

  is_inside_cwd && !is_node_module
}

fn ensure_devtools_package_info<'a>(
  package_infos: &'a mut FxHashMap<String, DevtoolsPackageInfoEntry>,
  package_json: &PackageJson,
) -> Option<&'a mut DevtoolsPackageInfoEntry> {
  let package_root = package_json.realpath().parent()?.to_slash_lossy().into_owned();
  let package_json_path = package_json.realpath().to_slash_lossy().into_owned();

  Some(package_infos.entry(package_root.clone()).or_insert_with(|| {
    (
      action::PackageInfo {
        package_id: package_root.clone(),
        name: package_json.name().map(str::to_string),
        version: package_json.version().map(str::to_string),
        package_json_path,
        package_root,
        is_used: false,
        dependency_type: "transitive",
        size: 0,
        modules: Vec::new(),
        chunk_ids: Vec::new(),
      },
      FxIndexSet::default(),
      FxIndexSet::default(),
    )
  }))
}

use crate::{
  BundleOutput, SharedOptions,
  chunk_graph::ChunkGraph,
  hmr::module_graph_delta::DevRowsView,
  stages::{
    generate_stage::compute_cross_chunk_links::FinalEsmInitMetadataAvailability,
    link_stage::LinkStageOutput,
  },
  type_alias::IndexEcmaAst,
  types::generator::GenerateContext,
  utils::chunk::{
    deconflict_chunk_symbols::deconflict_chunk_symbols,
    determine_export_mode::determine_export_mode, generate_pre_rendered_chunk,
    render_chunk_exports::get_chunk_export_names,
  },
};

mod async_fallback_chunks;
mod chunk_ext;
mod chunk_optimizer;
mod code_splitting;
mod compute_cross_chunk_links;
pub use compute_cross_chunk_links::namespace_star_external_imports;
mod compute_wrapped_esm_init_metadata;
mod deferred_groups;
mod deferred_import_facades;
mod detect_ineffective_dynamic_imports;
mod dynamic_already_loaded;
mod dynamic_entry_namespace;
mod entry_facades;
mod finalize_chunk_plan;
mod finalize_modules;
mod inline_common_chunks;
mod lazy_host_inits;
mod manual_code_splitting;
pub mod minify_chunks;
mod order_analysis;
pub mod order_wrap_state;
mod order_wrapping;
mod place_defer_declarations;
mod post_banner_footer;
mod reduced_chunk_graph;
mod render_chunk_to_assets;
mod resolve_file_urls;
mod runtime_module_sweep;
mod simulated_facade_inclusion;

pub use compute_wrapped_esm_init_metadata::{FinalEsmInitMetadata, Sealed};
pub use inline_common_chunks::{
  CarriedRender, FileInlineNames, InlineCommonChunksState, InlineReader,
};

pub struct GenerateStage<'a> {
  link_output: &'a mut LinkStageOutput,
  /// Per-module AST table threaded by value from `LinkStage::link()`. Moved out
  /// of `self` into `render_chunk_to_assets` so it falls out of scope (and is
  /// dropped) at the consumer's exit, before post-codegen stages run.
  ast_table: IndexEcmaAst,
  options: &'a SharedOptions,
  plugin_driver: &'a SharedPluginDriver,
  /// Pre-resolved paths for external modules. When the user provides a JS function for the
  /// `paths` option, it is resolved asynchronously here before entering sync rendering code,
  /// avoiding the need for `invoke_sync` which can cause deadlocks.
  resolved_paths: Option<PathsOutputOption>,
  /// Decisions of `inlineChunks`; empty unless the option is on.
  inline_state: InlineCommonChunksState,
  /// Carrier -> the records it prints, finalized and rendered for it (`finalize_inline_copies`);
  /// moved out when the files are instantiated.
  inline_renders: FxHashMap<ChunkIdx, Vec<CarriedRender>>,
  hoisted_keep_names: FxHashMap<ModuleIdx, Vec<(CompactStr, CompactStr)>>,
  /// `Some` in dev mode.
  dev_rows: Option<&'a DevRowsView>,
}

impl<'a> GenerateStage<'a> {
  pub fn new(
    link_output: &'a mut LinkStageOutput,
    ast_table: IndexEcmaAst,
    options: &'a SharedOptions,
    plugin_driver: &'a SharedPluginDriver,
    dev_rows: Option<&'a DevRowsView>,
  ) -> Self {
    Self {
      link_output,
      ast_table,
      options,
      plugin_driver,
      resolved_paths: None,
      inline_state: InlineCommonChunksState::default(),
      inline_renders: FxHashMap::default(),
      hoisted_keep_names: FxHashMap::default(),
      dev_rows,
    }
  }

  #[tracing::instrument(level = "debug", skip_all)]
  pub async fn generate(
    &mut self,
    mut used_symbol_refs_builder: UsedSymbolRefsBuilder,
  ) -> BuildResult<BundleOutput> {
    self.plugin_driver.render_start(self.options).await?;
    self.prepare_inline_common_chunks().await?;
    let mut chunk_graph = self.generate_chunks(&mut used_symbol_refs_builder).await?;

    let finalize_chunk_plan::FinalizedChunkPlan {
      mut order_state,
      final_esm_init_metadata,
      mut link_state,
    } = self.finalize_chunk_plan(&mut chunk_graph, &mut used_symbol_refs_builder)?;

    // Order lowering and the unused-runtime sweep have had their last chance to update liveness.
    // Sealing consumes the builder, so nothing downstream can mutate the set.
    let used_symbol_refs = used_symbol_refs_builder.seal();
    self.compute_retained_export_symbols(&used_symbol_refs);

    let ast_table = std::mem::take(&mut self.ast_table);

    // Cross-chunk linking in two halves. `inlineChunks` decides on the derived
    // final edges and registers the registry's runtime demand; a second derivation then carries
    // that demand (it only adds edges to the runtime chunk) into the one commit. Records stay
    // live chunks throughout, so their own edges are derived like any other chunk's, and the
    // projection afterwards turns the logical edges into the physical file graph.
    // See internal-docs/inline-common-chunks/implementation.md.
    if self.select_inline_common_chunks(&mut chunk_graph, &link_state, &mut order_state) {
      link_state = self.compute_cross_chunk_link_state(
        &chunk_graph,
        used_symbol_refs.view(),
        &order_state,
        FinalEsmInitMetadataAvailability::Sealed(&final_esm_init_metadata),
      );
    }
    self.commit_cross_chunk_links(&mut chunk_graph, link_state, &used_symbol_refs, &order_state);
    self.apply_inline_common_chunks_links(&mut chunk_graph);

    self.ensure_lazy_module_initialization_order(&mut chunk_graph);

    self.merge_cjs_namespace(&mut chunk_graph, &order_state);
    self.merge_deferred_cjs_namespaces(&mut chunk_graph);

    // Pre-resolve external paths upfront (#7280) so aggregator deduplication can inspect them.
    if let Some(paths) = &self.options.paths {
      let ids = self
        .link_output
        .module_table
        .modules
        .iter()
        .filter_map(|m| m.as_external().map(|e| e.id.raw_id()));
      self.resolved_paths = Some(paths.resolve_all(ids).await);
    }
    self.create_external_star_aggregator_chunks(&mut chunk_graph);

    // With `import defer`, the trace comes after the plan below, so that it lists the init chunks.
    let import_defer = self.options.experimental.is_import_defer_enabled();
    if !import_defer {
      self.trace_action_chunks_infos(&chunk_graph);
    }

    let mut warnings = vec![];
    self.compute_chunk_output_exports(
      &mut chunk_graph,
      &mut warnings,
      &used_symbol_refs,
      &order_state,
    )?;
    if !warnings.is_empty() {
      self.link_output.diagnostics.extend(warnings);
    }
    // After the export modes: in `cjs` output, a `Named` CommonJS entry runs its module in a
    // getter. Before the names: the plan adds the init chunks.
    self.plan_lazy_host_inits(
      &mut chunk_graph,
      &order_state,
      &used_symbol_refs,
      &final_esm_init_metadata,
    );
    if import_defer {
      self.add_deferred_import_facades(&mut chunk_graph, &order_state);
      self.trace_action_chunks_infos(&chunk_graph);
    }

    let (index_chunk_id_to_name, inline_record_ids) =
      self.generate_chunk_name_and_preliminary_filenames(&mut chunk_graph).await?;
    for (chunk_idx, id) in inline_record_ids {
      self.inline_state.set_record_id(chunk_idx, id);
    }
    set_emitted_chunk_preliminary_filenames(&self.plugin_driver.file_emitter, &chunk_graph);

    // A file names its carried records' modules together with its own.
    // See internal-docs/inline-common-chunks/implementation.md ("Deconflicting").
    let inline_naming_inputs = self.inline_naming_inputs(&chunk_graph);
    let node_require_ref = self
      .options
      .polyfill_require_for_esm_format_with_node_platform()
      .then(|| self.link_output.runtime.resolve_symbol("__require"));
    debug_span!("deconflict_chunk_symbols").in_scope(|| {
      let ChunkGraph { chunk_table, finalized_cjs_ns_map_idx_vec, .. } = &mut chunk_graph;
      let inline_names = chunk_table
        .par_iter_mut_enumerated()
        .filter(|(chunk_idx, _)| !self.inline_state.is_record(*chunk_idx))
        .filter_map(|(chunk_idx, chunk)| {
          let names = deconflict_chunk_symbols(
            chunk_idx,
            chunk,
            self.link_output,
            &order_state,
            self.options.format,
            self.options.experimental.chunk_modules_order.unwrap_or_default(),
            node_require_ref,
            &index_chunk_id_to_name,
            finalized_cjs_ns_map_idx_vec,
            inline_naming_inputs.get(&chunk_idx),
          )?;
          Some((chunk_idx, names))
        })
        .collect::<Vec<_>>();
      for (chunk_idx, names) in inline_names {
        self.inline_state.set_file_names(chunk_idx, names);
      }
    });

    let resolved_file_urls = self.resolve_file_urls(&chunk_graph).await?;
    let defer_placements = self.plan_defer_declarations(&mut chunk_graph, &order_state);
    self.group_deferred_modules(&mut chunk_graph, &final_esm_init_metadata);
    let printed_modules = self.finalize_modules(
      &mut chunk_graph,
      ast_table,
      &resolved_file_urls,
      &used_symbol_refs,
      &order_state,
      &final_esm_init_metadata,
    )?;
    if node_require_ref.is_some() {
      for chunk in chunk_graph.chunk_table.iter_mut() {
        if let Some((module, _)) = chunk.node_require_import() {
          let import = StaticImport::External(module);
          if !chunk.static_imports.contains(&import) {
            chunk.static_imports.push(import);
          }
        }
      }
    }
    Self::place_defer_declarations(&mut chunk_graph, defer_placements);
    self.detect_ineffective_dynamic_imports(&chunk_graph);
    self
      .render_chunk_to_assets(&chunk_graph, printed_modules, &used_symbol_refs, &order_state)
      .await
  }

  /// Routes modules merging 2+ external `export *` sources through a pure-reexport ESM chunk
  /// so native ESM resolves ambiguous bindings (e.g. `then`) before `__reExport`.
  fn create_external_star_aggregator_chunks(&self, chunk_graph: &mut ChunkGraph) {
    if !matches!(self.options.format, OutputFormat::Esm)
      || self.options.code_splitting.is_disabled()
      || self.options.file.is_some()
      || self.options.preserve_modules
    {
      return;
    }
    let mut requests = Vec::new();
    for &chunk_idx in &chunk_graph.sorted_chunk_idx_vec {
      if chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx) {
        continue;
      }
      for &module_idx in &chunk_graph.chunk_table[chunk_idx].modules {
        let meta = &self.link_output.metas[module_idx];
        if !meta.namespace_included || meta.star_exports_from_external_modules.len() < 2 {
          continue;
        }
        let Some(module) = self.link_output.module_table[module_idx].as_normal() else {
          continue;
        };
        let mut externals = Vec::new();
        for &rec_idx in &meta.star_exports_from_external_modules {
          let rec = &module.import_records[rec_idx];
          if !meta.ns_star_external_re_export_emitted(
            chunk_graph.is_entry_level_star_record(module_idx, rec_idx),
            self.options.format,
          ) {
            continue;
          }
          if let Some(ext_idx) = rec.resolved_module
            && self.link_output.module_table[ext_idx].is_external()
            && !externals.contains(&ext_idx)
          {
            externals.push(ext_idx);
          }
        }
        if externals.len() > 1 {
          requests.push((chunk_idx, module_idx, externals));
        }
      }
    }
    // Key by requesting chunk only when a resolved external specifier is relative.
    let mut aggregator_by_key: FxHashMap<(Vec<ModuleIdx>, Option<ChunkIdx>), ChunkIdx> =
      FxHashMap::default();
    for (chunk_idx, module_idx, externals) in requests {
      let has_chunk_relative_external = externals.iter().any(|&ext_idx| {
        self.link_output.module_table[ext_idx].as_external().is_some_and(|ext| {
          !ext.need_renormalize_render_path
            && crate::utils::chunk::is_relative_external_specifier(
              ext.get_file_name(self.resolved_paths.as_ref()).as_str(),
            )
        })
      });
      let key = (externals.clone(), has_chunk_relative_external.then_some(chunk_idx));
      let agg_chunk_idx = *aggregator_by_key.entry(key).or_insert_with(|| {
        let input_base = chunk_graph.chunk_table[chunk_idx].input_base.clone();
        let mut chunk = Chunk::new(
          Some(arcstr::literal!("external-star")),
          None,
          BitSet::default(),
          Vec::new(),
          ChunkKind::Common,
          input_base,
          None,
        );
        chunk.static_imports = externals.iter().copied().map(StaticImport::External).collect();
        chunk.entry_level_external_module_idx = externals;
        let idx = chunk_graph.add_chunk(chunk);
        chunk_graph.sorted_chunk_idx_vec.push(idx);
        if has_chunk_relative_external {
          chunk_graph.external_star_aggregator_origins.insert(idx, chunk_idx);
        }
        idx
      });
      chunk_graph.external_star_aggregator_chunks.insert(module_idx, agg_chunk_idx);
      let import = StaticImport::Chunk(agg_chunk_idx);
      let static_imports = &mut chunk_graph.chunk_table[chunk_idx].static_imports;
      if !static_imports.contains(&import) {
        static_imports.push(import);
      }
    }
  }

  /// Notices:
  /// - Should generate filenames that are stable cross builds and os.
  #[tracing::instrument(level = "debug", skip_all)]
  async fn generate_chunk_name_and_preliminary_filenames(
    &self,
    chunk_graph: &mut ChunkGraph,
  ) -> BuildResult<ChunkNamingResult> {
    let modules = &self.link_output.module_table.modules;

    let mut index_chunk_id_to_representative_name = FxHashMap::default();

    let chunk_table = &chunk_graph.chunk_table;
    let host_by_init_chunk = &chunk_graph.lazy_host_inits.host_by_init_chunk;
    let index_pre_generated_names_futures = chunk_table.iter_enumerated().map(|(idx, chunk)| {
      let is_record = self.inline_state.is_record(idx);
      let loaded_record = self.inline_state.loaded_record(idx);
      let sanitize_filename = self.options.sanitize_filename.clone();
      let preserve_modules_root = self.options.preserve_modules_root.clone();
      let input_base = chunk.input_base.clone();
      let virtual_dirname = self.options.virtual_dirname.clone();
      let cwd = self.options.cwd.clone();
      async move {
        if let Some(name) = &chunk.name {
          let name = sanitize_filename.call(name).await?;
          return anyhow::Ok(PreGeneratedChunkName {
            representative_chunk_name: name.clone(),
            chunk_name: name,
          });
        }
        match chunk.kind {
          ChunkKind::EntryPoint { module: entry_module_id, meta, .. } => {
            let module = &modules[entry_module_id];
            let generated = if self.options.preserve_modules {
              // Import attributes are not part of the file name.
              let module_id = module.id().raw_id();
              // The representative name keeps the file stem of the full id, as before.
              // Rollup also derives the chunk variable name from the full id
              // (`getAliasName(module.id)`).
              let representative_chunk_name =
                module_id.as_path().file_stem().and_then(|f| f.to_str()).unwrap_or(module_id);

              // Like Rollup, the name ignores the id after its first `?` or `#`, also in a
              // directory name (`getPreserveModulesChunkNameFromModule`, `rollup/src/Chunk.ts`).
              // The relative path is built from the raw id, with its extension, and sanitized
              // once at the end: `preserveModulesRoot` and the input base are raw paths, so a
              // sanitized id may no longer start with them, or may start with another directory
              // that sanitizes to the same name.
              let relative_path = {
                let p = PathBuf::from(clean_url(module_id));
                // Besides genuinely absolute paths, `node_style_absolute` anchors
                // a rooted-but-volume-less id (`/favicon`, `\favicon`) to the
                // cwd volume root (a drive or UNC share): Node and Rollup treat
                // such ids as absolute, but Rust's
                // `Path::is_absolute()` reports them as non-absolute on Windows,
                // and letting them fall into the `virtual_dirname` join below
                // would discard the prefix and leak the leading slash into
                // `[name]`.
                if let Some(abs) = node_style_absolute(&p, &cwd) {
                  let stripped_by_root =
                    preserve_modules_root.as_ref().and_then(|preserve_modules_root| {
                      // See internal-docs/module-id/implementation.md: output paths may normalize separators even
                      // when module ids keep native separators.
                      strip_path_prefix_to_slash(&abs, preserve_modules_root.as_path())
                    });
                  if let Some(relative_path) = stripped_by_root {
                    relative_path
                  } else {
                    relative_path_to_slash(abs, input_base.as_str())
                  }
                } else {
                  path_buf_to_slash(PathBuf::from(virtual_dirname.as_str()).join(p))
                }
              };
              // The chunk name is also the `[name]` placeholder. Like Rollup, it keeps the
              // extension unless it is a JS/TS one, and it reads the extension after sanitize:
              // https://github.com/rollup/rollup/pull/4565/files
              let sanitized_path = sanitize_filename.call_relative(&relative_path).await?;
              let chunk_name = match strip_non_asset_extension(&sanitized_path) {
                name if name.len() == sanitized_path.len() => sanitized_path,
                name => ArcStr::from(name),
              };

              let sanitized_representative_chunk_name =
                sanitize_filename.call(representative_chunk_name).await?;
              PreGeneratedChunkName {
                representative_chunk_name: sanitized_representative_chunk_name,
                chunk_name,
              }
            } else if meta.contains(rolldown_common::ChunkMeta::UserDefinedEntry) {
              // try extract meaningful input name from path
              if let Some(file_stem) =
                module.id().raw_id().as_path().file_stem().and_then(|f| f.to_str())
              {
                let name = sanitize_filename.call(file_stem).await?;
                PreGeneratedChunkName { chunk_name: name.clone(), representative_chunk_name: name }
              } else {
                let name = arcstr::literal!("input");
                PreGeneratedChunkName { representative_chunk_name: name.clone(), chunk_name: name }
              }
            } else {
              let chunk_name = sanitize_filename.call(&module.id().representative_name()).await?;

              PreGeneratedChunkName { representative_chunk_name: chunk_name.clone(), chunk_name }
            };
            Ok(generated)
          }
          ChunkKind::Common => {
            // - rollup use the first entered/last executed module as the `[name]` of common chunks.
            // - esbuild always use 'chunk' as the `[name]`. However we try to make the name more meaningful here.
            // The file an `import()` loads for an inline common chunk record has no modules of its
            // own and is named like the record.
            let named_after = loaded_record.map_or(chunk, |record| &chunk_table[record]);
            // An init chunk has no modules. It takes the name of its last deferred module (matching
            // how common chunks are named), and `name_lazy_host_init_chunks` adds `.init`.
            let init_module =
              host_by_init_chunk.get(&idx).and_then(|init_chunk| init_chunk.modules.last());
            if let Some(module_id) = init_module.or_else(|| {
              named_after.modules.iter().rev().find(|each| **each != self.link_output.runtime.id())
            }) {
              let module = &modules[*module_id];
              let name = module.id().representative_name();
              // A record is no file, so the `sanitizeFileName` hook does not run for it.
              let sanitized_filename = if is_record {
                ArcStr::from(name.as_ref())
              } else {
                sanitize_filename.call(&name).await?
              };
              Ok(PreGeneratedChunkName {
                representative_chunk_name: sanitized_filename.clone(),
                chunk_name: sanitized_filename,
              })
            } else {
              let name = arcstr::literal!("chunk");
              Ok(PreGeneratedChunkName {
                representative_chunk_name: name.clone(),
                chunk_name: name,
              })
            }
          }
        }
      }
    });

    let mut index_pre_generated_names: IndexVec<ChunkIdx, PreGeneratedChunkName> =
      try_join_all(index_pre_generated_names_futures).await?.into();
    Self::name_lazy_host_init_chunks(chunk_graph, &mut index_pre_generated_names);
    let lazy_host_init_reserved_names = self.lazy_host_init_reserved_names(chunk_graph);
    let index_record_module_ids: FxHashMap<ChunkIdx, Vec<rolldown_common::ModuleId>> = self
      .inline_state
      .record_indices()
      .map(|record_idx| {
        let module_ids = chunk_graph.chunk_table[record_idx]
          .modules
          .iter()
          .map(|module_idx| modules[*module_idx].id().as_str().into())
          .collect();
        (record_idx, module_ids)
      })
      .collect();

    let mut hash_placeholder_generator = HashPlaceholderGenerator::default();

    let used_name_counts = FxDashMap::default();
    let output_dir = absolutize_path_buf(self.options.cwd.join(&self.options.out_dir));
    let mut record_ids = Vec::new();
    let mut taken_record_ids = FxHashSet::default();

    for chunk_id in &chunk_graph.sorted_chunk_idx_vec {
      let chunk = &mut chunk_graph.chunk_table[*chunk_id];
      if chunk.preliminary_filename.is_some() {
        continue;
      }

      let pre_generated_chunk_name = &mut index_pre_generated_names[*chunk_id];
      // Notice we didn't used deconflict name here, chunk names are allowed to be duplicated.
      index_chunk_id_to_representative_name
        .insert(*chunk_id, pre_generated_chunk_name.representative_chunk_name.clone());
      if self.inline_state.is_record(*chunk_id) {
        // A record is no file: no filename template runs and nothing below is assigned. Its id
        // follows the chunk name and the record's module set, see `record_id`.
        let chunk_name = pre_generated_chunk_name.chunk_name.clone();
        let id = inline_common_chunks::record_id(
          &chunk_name,
          chunk.modules.iter().map(|module_idx| modules[*module_idx].stable_id().as_str()),
          &mut taken_record_ids,
        );
        record_ids.push((*chunk_id, id));
        chunk.name = Some(chunk_name);
        continue;
      }
      let mut pre_rendered_chunk =
        generate_pre_rendered_chunk(chunk, &pre_generated_chunk_name.chunk_name, self.link_output);
      // The modules of every carried record are printed into this file, so `chunkFileNames` and
      // the rendered chunk see them among `moduleIds`.
      for record_idx in self.inline_state.carried_by(*chunk_id) {
        pre_rendered_chunk
          .module_ids
          .extend(index_record_module_ids.get(record_idx).into_iter().flatten().cloned());
      }
      let mut preliminary_filename = chunk
        .generate_preliminary_filename(
          self.options,
          &pre_rendered_chunk,
          &pre_generated_chunk_name.chunk_name,
          &mut hash_placeholder_generator,
          &used_name_counts,
        )
        .await?;
      if chunk_graph.lazy_host_inits.host_by_init_chunk.contains_key(chunk_id) {
        preliminary_filename = lazy_host_inits::avoid_reserved_names(
          preliminary_filename,
          &lazy_host_init_reserved_names,
          &used_name_counts,
        );
      }
      // Defer chunk name assignment to make sure at this point only entry chunk have a name
      // if user provided one.
      chunk.name = Some(pre_generated_chunk_name.chunk_name.clone());

      chunk.absolute_preliminary_filename =
        Some(preliminary_filename.absolutize_with(&output_dir).into_owned().expect_into_string());
      chunk.preliminary_filename = Some(preliminary_filename);
      // Derives its `[chunkhash]` from the just-assigned `preliminary_filename`, so it must run
      // after it.
      let preliminary_sourcemap_filename = chunk
        .generate_preliminary_sourcemap_filename(
          self.options,
          &pre_rendered_chunk,
          &pre_generated_chunk_name.chunk_name,
          &mut hash_placeholder_generator,
          &used_name_counts,
        )
        .await?;
      chunk.preliminary_sourcemap_filename = preliminary_sourcemap_filename;
      chunk.pre_rendered_chunk = Some(pre_rendered_chunk);
    }
    if self.options.file.is_none() {
      self.deconflict_template_filenames(chunk_graph, &output_dir);
    }
    Ok((index_chunk_id_to_representative_name, record_ids))
  }

  fn deconflict_template_filenames(&self, chunk_graph: &mut ChunkGraph, output_dir: &Path) {
    use rolldown_common::{PreliminaryFilename, SourceMapType};
    use rolldown_std_utils::PathExt as _;
    use rolldown_utils::make_unique_name::{
      make_unique_name, release_unique_name, try_reserve_unique_name,
    };

    let normalize = |path: &Path| path.normalize().expect_to_slash();
    let removed = &chunk_graph.post_chunk_optimization_operations;
    let fixed_names: FxHashSet<_> = chunk_graph
      .chunk_idx_to_reference_ids
      .keys()
      .filter(|idx| !removed.contains_key(idx))
      .filter_map(|&idx| chunk_graph.chunk_table[idx].file_name.as_ref())
      .map(|name| normalize(name.as_path()))
      .chain(
        self
          .plugin_driver
          .file_emitter
          .asset_and_prebuilt_chunk_filenames()
          .map(|name| normalize(name.as_path())),
      )
      .collect();
    if fixed_names.is_empty() {
      return;
    }
    let map_files =
      matches!(self.options.sourcemap, Some(SourceMapType::File | SourceMapType::Hidden));
    let map_name = |name: &ArcStr| ArcStr::from(format!("{name}.map"));
    let mut reserved_names = None;
    for idx in &chunk_graph.sorted_chunk_idx_vec {
      let chunk = &chunk_graph.chunk_table[*idx];
      if let Some(name) = chunk.preliminary_filename.as_ref()
        && chunk.file_name.is_none()
        && name.hash_placeholder().is_none()
        && !removed.contains_key(idx)
      {
        let name = normalize(name.as_path());
        if !fixed_names.contains(&name) {
          continue;
        }
        let reserved = reserved_names.get_or_insert_with(|| {
          let reserved = FxDashMap::default();
          let chunk_names = chunk_graph.chunk_table.iter_enumerated().flat_map(|(idx, chunk)| {
            let filename = chunk.preliminary_filename.as_deref();
            // `getFileName` can still return a removed chunk's preliminary filename.
            if removed.contains_key(&idx) {
              return [filename.cloned(), None];
            }
            let map = chunk.preliminary_sourcemap_filename.as_deref().filter(|_| map_files);
            let map = map.cloned().or_else(|| filename.filter(|_| map_files).map(map_name));
            [filename.cloned(), map]
          });
          let emitted_names = self.plugin_driver.file_emitter.asset_and_prebuilt_chunk_filenames();
          for name in chunk_names.flatten().chain(emitted_names) {
            for path in name.as_path().ancestors().filter(|path| !path.as_os_str().is_empty()) {
              try_reserve_unique_name(&normalize(path).into(), &reserved);
            }
          }
          reserved
        });
        let name = ArcStr::from(name);
        let implicit_map = map_files && chunk.preliminary_sourcemap_filename.is_none();
        let mut candidate = make_unique_name(&name, reserved);
        while implicit_map && !try_reserve_unique_name(&map_name(&candidate), reserved) {
          release_unique_name(&candidate, reserved);
          candidate = make_unique_name(&name, reserved);
        }
        let name = PreliminaryFilename::new(candidate, None);
        let chunk = &mut chunk_graph.chunk_table[*idx];
        chunk.absolute_preliminary_filename =
          Some(name.absolutize_with(output_dir).into_owned().expect_into_string());
        chunk.preliminary_filename = Some(name);
      }
    }
  }

  fn compute_chunk_output_exports(
    &self,
    chunk_graph: &mut ChunkGraph,
    warnings: &mut Vec<BuildDiagnostic>,
    used_symbol_refs: &UsedSymbolRefs,
    order_state: &order_wrap_state::OrderWrapState,
  ) -> BuildResult<()> {
    let cyclic_modules = if self.options.preserve_modules {
      order_wrapping::synchronous_cycle_modules(&self.link_output.module_table.modules)
    } else {
      FxHashSet::default()
    };

    // Collect all the chunk data we need first
    let mut chunk_export_data = Vec::new();
    for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
      if let Some(entry_module) = self.export_mode_module(chunk, &cyclic_modules) {
        let export_names = get_chunk_export_names(chunk, self.link_output);
        chunk_export_data.push((chunk_idx, entry_module, export_names));
      }
    }

    // Now compute the export modes for each chunk
    for (chunk_idx, entry_module, export_names) in chunk_export_data {
      let export_mode = determine_export_mode(
        warnings,
        &GenerateContext {
          chunk: &chunk_graph.chunk_table[chunk_idx],
          options: self.options,
          link_output: self.link_output,
          used_symbol_refs,
          order_wrap_state: order_state,
          chunk_graph,
          plugin_driver: self.plugin_driver,
          render_export_items_index_vec: &IndexVec::default(),
          chunk_idx,
          resolved_paths: self.resolved_paths.as_ref(),
          inline_state: &self.inline_state,
          carried_renders: vec![],
          hoisted_keep_names: &self.hoisted_keep_names,
          dev_rows: self.dev_rows,
        },
        entry_module,
        &export_names,
      )?;
      chunk_graph.chunk_table[chunk_idx].output_exports = export_mode;
    }

    // Set common chunks to Named
    for chunk in chunk_graph.chunk_table.iter_mut() {
      if self.export_mode_module(chunk, &cyclic_modules).is_none() {
        chunk.output_exports = OutputExports::Named;
      }
    }

    Ok(())
  }

  /// The module whose exports decide a chunk's `output.exports` mode.
  ///
  /// User-defined entries always resolve their own mode. Rollup also applies `output.exports` to
  /// every other chunk when `preserveModules` is on, since each chunk is a facade for exactly one
  /// module, so those chunks resolve their own mode as well, with exceptions that keep the
  /// `Named` fallback:
  ///
  /// - The synthetic runtime module, an internal detail with named helpers.
  /// - A CommonJS-wrapped module. In `Named` mode its chunk exports a lazy `default` getter, so
  ///   the module runs when an importer reads it, as Node runs it at its `require()` call. A
  ///   `default`-mode chunk would run it as soon as an importer's file loads.
  /// - A chunk that also exposes bindings beyond its declared exports, because a `default`-mode
  ///   chunk can carry nothing else: bundler-internal wrapper or namespace symbols that other
  ///   chunks reach through it, or `export *` that reaches an external module, directly or
  ///   through other preserved modules, whose names are installed on `exports` at runtime from
  ///   the chunk's entry-level external list.
  /// - A module on a static import or `require()` cycle. A `default`-mode chunk replaces
  ///   `module.exports`, so an importer that runs while the module is still executing would keep
  ///   the empty object `require()` returned.
  fn export_mode_module(
    &self,
    chunk: &Chunk,
    cyclic_modules: &FxHashSet<ModuleIdx>,
  ) -> Option<&NormalModule> {
    if let Some(module) = chunk.user_defined_entry_module(&self.link_output.module_table) {
      return Some(module);
    }
    if !self.options.preserve_modules {
      return None;
    }
    let module = chunk.entry_module(&self.link_output.module_table)?;
    if module.idx == self.link_output.runtime.id() || cyclic_modules.contains(&module.idx) {
      return None;
    }
    if !chunk.entry_level_external_module_idx.is_empty() {
      return None;
    }
    let meta = &self.link_output.metas[module.idx];
    if matches!(meta.wrap_kind(), WrapKind::Cjs) {
      return None;
    }
    let is_declared_export =
      |name: &CompactStr| meta.sorted_and_non_ambiguous_resolved_exports.contains_key(name);
    chunk
      .exports_to_other_chunks
      .values()
      .all(|aliases| aliases.iter().all(is_declared_export))
      .then_some(module)
  }

  fn trace_action_chunks_infos(&self, chunk_graph: &ChunkGraph) {
    if trace_action_enabled!() {
      let mut chunk_infos = Vec::new();
      for (idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
        let mut imports = chunk
          .imports_from_other_chunks
          .iter()
          .map(|(importee_idx, _imports)| action::ChunkImport {
            chunk_id: importee_idx.raw(),
            kind: "import-statement",
          })
          .collect::<Vec<_>>();

        imports.extend(chunk.cross_chunk_dynamic_imports.iter().map(|importee_idx| {
          action::ChunkImport { chunk_id: importee_idx.raw(), kind: "dynamic-import" }
        }));

        chunk_infos.push(action::Chunk {
          is_user_defined_entry: chunk.is_user_defined_entry(),
          is_async_entry: chunk.is_async_entry(),
          entry_module: chunk
            .entry_module_idx()
            .map(|idx| self.link_output.module_table[idx].id().to_string()),
          modules: chunk
            .modules
            .iter()
            .map(|idx| self.link_output.module_table[*idx].id().to_string())
            .collect(),
          reason: chunk.chunk_reason_type.as_static_str(),
          advanced_chunk_group_id: chunk.chunk_reason_type.group_index(),
          chunk_id: idx.raw(),
          name: chunk.name.as_ref().map(ArcStr::to_string),
          imports,
        });
      }
      trace_action!(action::ChunkGraphReady { action: "ChunkGraphReady", chunks: chunk_infos });
    }
  }

  /// Per-module rendered sizes (post tree-shaking, pre whole-chunk minification), summed across
  /// every chunk a module was bundled into — the byte weights the metrics sink's dominator-tree
  /// retained-size analysis attributes over the module graph.
  fn trace_action_module_rendered(
    &self,
    instantiated_chunks: &crate::type_alias::IndexInstantiatedChunks,
  ) {
    if trace_action_enabled!() {
      let mut bytes_by_module: FxHashMap<&str, u64> = FxHashMap::default();
      for chunk in instantiated_chunks {
        let ecma_meta = &chunk.ecma_meta;
        for (module_id, rendered_module) in ecma_meta
          .rendered_chunk
          .modules
          .keys
          .iter()
          .zip(ecma_meta.rendered_chunk.modules.values.iter())
        {
          *bytes_by_module.entry(module_id.as_str()).or_default() +=
            rendered_module.rendered_byte_length() as u64;
        }
      }
      let mut modules: Vec<action::ModuleRendered> = bytes_by_module
        .into_iter()
        .map(|(id, bytes)| action::ModuleRendered {
          id: id.to_string(),
          bytes: u32::try_from(bytes).unwrap_or(u32::MAX),
        })
        .collect();
      modules.sort_unstable_by(|a, b| a.id.cmp(&b.id));
      trace_action!(action::ModuleRenderedReady { action: "ModuleRenderedReady", modules });
    }
  }

  fn trace_action_package_graph_ready(
    &self,
    chunk_graph: &ChunkGraph,
    instantiated_chunks: &crate::type_alias::IndexInstantiatedChunks,
  ) {
    if trace_action_enabled!() {
      let mut package_infos: FxHashMap<String, DevtoolsPackageInfoEntry> = FxHashMap::default();
      let mut module_id_to_package_id: FxHashMap<String, String> = FxHashMap::default();
      let cwd = self.options.cwd.to_string_lossy();
      let cwd_slash = self.options.cwd.to_slash_lossy();

      for module in self.link_output.module_table.modules.iter().filter_map(|m| m.as_normal()) {
        let Some(package_json) = module.originative_resolved_id.package_json.as_ref() else {
          continue;
        };

        let Some((package_info, _, _)) =
          ensure_devtools_package_info(&mut package_infos, package_json)
        else {
          continue;
        };

        if module.importers_idx.iter().any(|importer_idx| {
          let importer_id = self.link_output.module_table[*importer_idx].id().as_str();
          is_devtools_source_importer(importer_id, cwd.as_ref(), cwd_slash.as_ref())
        }) {
          package_info.dependency_type = "direct";
        }
      }

      for (chunk_idx, chunk) in chunk_graph.chunk_table.iter_enumerated() {
        for module_idx in &chunk.modules {
          let Some(module) = self.link_output.module_table[*module_idx].as_normal() else {
            continue;
          };
          let Some(package_json) = module.originative_resolved_id.package_json.as_ref() else {
            continue;
          };
          let Some((package_info, modules, chunk_ids)) =
            ensure_devtools_package_info(&mut package_infos, package_json)
          else {
            continue;
          };

          package_info.is_used = true;

          let module_id = module.id.to_string();
          module_id_to_package_id.insert(module_id.clone(), package_info.package_id.clone());
          if modules.insert(module_id.clone()) {
            package_info.modules.push(module_id);
          }
          if chunk_ids.insert(chunk_idx.raw()) {
            package_info.chunk_ids.push(chunk_idx.raw());
          }
        }
      }

      for chunk in instantiated_chunks {
        let ecma_meta = &chunk.ecma_meta;

        for (module_id, rendered_module) in ecma_meta
          .rendered_chunk
          .modules
          .keys
          .iter()
          .zip(ecma_meta.rendered_chunk.modules.values.iter())
        {
          let Some(package_id) = module_id_to_package_id.get(module_id.as_str()) else {
            continue;
          };
          let Some((package_info, _, _)) = package_infos.get_mut(package_id) else {
            continue;
          };

          let rendered_byte_length =
            u32::try_from(rendered_module.rendered_byte_length()).unwrap_or(u32::MAX);
          package_info.size = package_info.size.saturating_add(rendered_byte_length);
        }
      }

      let mut packages = package_infos.into_values().map(|(info, _, _)| info).collect::<Vec<_>>();
      packages.sort_unstable_by(|a, b| {
        a.name
          .cmp(&b.name)
          .then_with(|| a.version.cmp(&b.version))
          .then_with(|| a.package_root.cmp(&b.package_root))
          .then_with(|| a.package_id.cmp(&b.package_id))
      });

      trace_action!(action::PackageGraphReady { action: "PackageGraphReady", packages });
    }
  }
}

fn rendered_module_set(chunk_graph: &ChunkGraph) -> FxHashSet<ModuleIdx> {
  chunk_graph
    .chunk_table
    .iter_enumerated()
    .filter(|(chunk_idx, _)| chunk_graph.chunk_is_live(*chunk_idx))
    .flat_map(|(_, chunk)| chunk.modules.iter().copied())
    .collect()
}

#[cfg(test)]
mod test {
  use super::strip_non_asset_extension;

  #[test]
  fn strip_non_asset_extension_keeps_other_extensions() {
    assert_eq!(strip_non_asset_extension("foo.js"), "foo");
    assert_eq!(strip_non_asset_extension("a/b.mts"), "a/b");
    // Rollup keeps each of these names: the extension is not one of the eight, or the last
    // segment has no extension.
    for name in ["card.json", "card.", "a/.js", "foo.JS", "a.js/b"] {
      assert_eq!(strip_non_asset_extension(name), name);
    }
  }
}
