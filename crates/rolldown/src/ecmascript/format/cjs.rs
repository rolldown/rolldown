use crate::utils::chunk::namespace_marker::render_namespace_markers;
use crate::utils::chunk::render_chunk_exports::{
  get_chunk_export_names_with_ctx, render_wrapped_entry_chunk,
};
use crate::{
  chunk_graph::LazyHostInits,
  ecmascript::ecma_generator::RenderedModuleSources,
  types::generator::GenerateContext,
  utils::chunk::render_chunk_exports::render_chunk_exports,
  utils::external_import_interop::{ChunkAssignments, chunk_external_interop_modes},
};
use itertools::Either;
use rolldown_common::{
  AddonRenderContext, EsModuleFlag, ExportsKind, ModuleIdx, NormalModule, OutputExports,
  StaticImport, SymbolRef,
};
use rolldown_sourcemap::SourceJoiner;
use rolldown_utils::{
  concat_string,
  ecmascript::{escape_non_ascii, property_access_str_with_ascii, to_ecma_string_literal},
};
use rustc_hash::{FxHashMap, FxHashSet};

use super::utils::{
  external_import_kind, render_chunk_directives, render_modules_with_peek_runtime_module_at_first,
};

#[expect(clippy::needless_pass_by_value)]
pub fn render_cjs<'code>(
  ctx: &GenerateContext<'_>,
  addon_render_context: AddonRenderContext<'code>,
  module_sources: &mut RenderedModuleSources,
) -> SourceJoiner<'code> {
  let mut source_joiner = SourceJoiner::default();
  let AddonRenderContext { hashbang, banner, intro, outro, footer, directives } =
    addon_render_context;

  if let Some(hashbang) = hashbang {
    source_joiner.append_source(hashbang);
  }
  if let Some(banner) = banner {
    source_joiner.append_source(banner);
  }

  if !directives.is_empty() {
    let rendered_chunk_directives = render_chunk_directives(directives.iter());
    if !rendered_chunk_directives.is_empty() {
      source_joiner.append_source(rendered_chunk_directives);
    }
  }

  if let Some(intro) = intro {
    source_joiner.append_source(intro);
  }

  // Use pre-computed output_exports from the chunk
  let export_mode = ctx.chunk.output_exports;

  // Handle namespace markers for entry chunks
  if let (Some(entry_module), OutputExports::Named) =
    (ctx.chunk.user_defined_entry_module(&ctx.link_output.module_table), export_mode)
  {
    let export_names = get_chunk_export_names_with_ctx(ctx);
    let has_default_export = export_names.iter().any(|name| name.as_str() == "default");

    // Only `named` export can we render the namespace markers.
    if entry_module.exports_kind.is_esm() {
      if let Some(marker) = render_namespace_markers(
        ctx.options.es_module,
        has_default_export,
        &ctx.options.generated_code,
      ) {
        source_joiner.append_source(marker);
      }
    }
  } else if matches!(export_mode, OutputExports::Named)
    && ctx.options.generated_code.symbols
    && let Some(entry_module) = ctx.chunk.entry_module(&ctx.link_output.module_table)
    && (is_dynamic_import_namespace(ctx, entry_module)
      || ctx.link_output.metas[entry_module.idx].is_native_namespace(
        &ctx.link_output.module_table[entry_module.idx],
        entry_module.namespace_object_ref,
      ))
    && let Some(marker) =
      render_namespace_markers(EsModuleFlag::Never, false, &ctx.options.generated_code)
  {
    source_joiner.append_source(marker);
  }

  // Runtime module should be placed before the generated `requires` in CJS format.
  // Because, we might need to generate `__toESM(require(...))` that relies on the runtime module.
  render_modules_with_peek_runtime_module_at_first(
    ctx,
    &mut source_joiner,
    module_sources,
    render_cjs_chunk_imports(ctx),
  );

  if let Some(source) = render_wrapped_entry_chunk(ctx, Some(&export_mode)) {
    source_joiner.append_source(source);
  }

  if let Some(exports) = render_chunk_exports(ctx, Some(&export_mode)) {
    source_joiner.append_source(exports);
  }

  if let Some(outro) = outro {
    source_joiner.append_source(outro);
  }

  if let Some(footer) = footer {
    source_joiner.append_source(footer);
  }

  source_joiner
}

/// Whether `import()` of the entry module gives the `exports` object of this chunk, and not a
/// namespace object that the chunk exports. Like Rollup, a chunk without exports does not count.
fn is_dynamic_import_namespace(ctx: &GenerateContext<'_>, entry_module: &NormalModule) -> bool {
  let entry_idx = entry_module.idx;
  let has_exports = !ctx.render_export_items_index_vec[ctx.chunk_idx].is_empty()
    || !ctx.chunk.entry_level_external_module_idx.is_empty();
  let exports_namespace_object = ctx
    .chunk_graph
    .common_chunk_exported_facade_chunk_namespace
    .get(&ctx.chunk_idx)
    .is_some_and(|modules| modules.contains(&entry_idx))
    || ctx.chunk_graph.dynamic_import_reads_defer_bindings(
      entry_idx,
      &ctx.link_output.metas[entry_idx],
      false,
    );
  ctx.chunk.is_async_entry()
    && entry_module.exports_kind.is_esm()
    && has_exports
    && !exports_namespace_object
}

/// Declares the namespace object of a chunk that only has a default export. Such a chunk is written
/// as `module.exports = value`, so its `require()` result is the default export, not a namespace.
fn render_default_only_namespace(
  ctx: &GenerateContext<'_>,
  namespace_ref: SymbolRef,
  default_binding: &str,
) -> String {
  let namespace = ctx
    .link_output
    .symbol_db
    .canonical_name_for_or_original(namespace_ref, &ctx.chunk.canonical_names);
  let namespace = escape_non_ascii(namespace, ctx.options.charset.is_ascii());
  let (before, after) = if ctx.options.generated_code.symbols {
    ("Object.defineProperty(", ", Symbol.toStringTag, { value: 'Module' })")
  } else {
    ("", "")
  };
  concat_string!(
    "const ",
    namespace,
    " = Object.freeze(",
    before,
    "{ __proto__: null, default: ",
    default_binding,
    " }",
    after,
    ");\n"
  )
}

// Make sure the imports generate stmts keep live bindings.
fn render_cjs_chunk_imports(ctx: &GenerateContext<'_>) -> String {
  let mut s = String::new();
  let ascii_only = ctx.options.charset.is_ascii();

  // `__toESM` can come from a chunk that this list requires after the external module, so the
  // conversions of the external modules go after all the `require()` calls.
  let mut conversions = String::new();
  let direct_external_imports = ctx
    .chunk
    .direct_imports_from_external_modules
    .iter()
    .map(|(importee_idx, named_imports)| (*importee_idx, named_imports))
    .collect::<FxHashMap<_, _>>();
  let hoisted_symbol_externals =
    collect_hoisted_cjs_symbol_externals(ctx, &direct_external_imports);
  // The chunk imports and the external imports in the order of `static_imports`, then the external
  // modules that the chunk takes symbols from without importing them directly. An entry-level
  // `export *` from an external module that the chunk does not import otherwise is not written
  // here.
  ctx
    .chunk
    .static_imports
    .iter()
    .filter_map(|static_import| match *static_import {
      StaticImport::Chunk(exporter_id) => Some(Either::Left(exporter_id)),
      StaticImport::External(importee_idx) => direct_external_imports
        .get(&importee_idx)
        .map(|named_imports| Either::Right((importee_idx, Some(*named_imports), false)))
        .or_else(|| {
          ctx
            .chunk_graph
            .hoisted_entry_external_imports
            .contains(&(ctx.chunk_idx, importee_idx))
            .then_some(Either::Right((
              importee_idx,
              None,
              !hoisted_symbol_externals.contains(&importee_idx),
            )))
        }),
    })
    .chain(
      ctx
        .chunk
        .import_symbol_from_external_modules
        .iter()
        .filter(|importee_idx| !hoisted_symbol_externals.contains(importee_idx))
        .map(|importee_idx| Either::Right((*importee_idx, None, false))),
    )
    .for_each(|import| match import {
      Either::Left(exporter_id) => {
        let importee_chunk = &ctx.chunk_graph.chunk_table[exporter_id];
        let import_path =
          to_ecma_string_literal(&ctx.chunk.import_path_for(importee_chunk), ascii_only);
        let require_path_str = concat_string!("require(", import_path, ");\n");
        let items = ctx
          .chunk
          .imports_from_other_chunks
          .get(&exporter_id)
          .expect("every chunk of `static_imports` is in `imports_from_other_chunks`");
        if items.is_empty() {
          let forwards_cjs_entry =
            ctx.chunk.entry_module(&ctx.link_output.module_table).is_some_and(|entry| {
              matches!(entry.exports_kind, ExportsKind::CommonJs)
                && ctx.link_output.metas[entry.idx].wrap_kind().is_none()
                && ctx.chunk_graph.module_to_chunk[entry.idx] == Some(exporter_id)
                && importee_chunk.entry_module_idx() == Some(entry.idx)
            });
          if forwards_cjs_entry {
            s.push_str("module.exports = ");
          }
          s.push_str(&require_path_str);
        } else {
          let binding = &ctx.chunk.require_binding_names_for_other_chunks[&exporter_id];
          s.push_str("const ");
          s.push_str(binding);
          s.push_str(" = ");
          s.push_str(&require_path_str);
          if matches!(importee_chunk.output_exports, OutputExports::Default)
            && let Some(item) = items.iter().find(|item| item.import_chunk_namespace)
          {
            s.push_str(&render_default_only_namespace(ctx, item.import_ref, binding));
          }
        }
        // The chunk initializes deferred modules right after this `require()`, before the later
        // imports run (`plan_lazy_host_inits`). The host is this chunk or an earlier import, so
        // its binding exists here.
        // See internal-docs/import-defer/implementation.md ("Init after the import of a host").
        for init in ctx.chunk_graph.lazy_host_inits.inits_after(ctx.chunk_idx, exporter_id) {
          if let Some(name) = LazyHostInits::init_export_name(
            ctx.chunk_graph,
            ctx.link_output,
            init.host,
            init.module,
          ) {
            let binding = &ctx.chunk.require_binding_names_for_other_chunks[&init.host];
            s.push_str(&property_access_str_with_ascii(binding, &name, ascii_only));
            s.push_str("();\n");
          }
        }
      }
      Either::Right((importee_idx, named_imports, hoisted_entry_star)) => {
        let importee = ctx.link_output.module_table[importee_idx]
          .as_external()
          .expect("Should be external module here");

        let file_name = importee.get_file_name(ctx.resolved_paths);
        let import_path = to_ecma_string_literal(
          &importee.import_path_from_file_name(ctx.chunk, file_name.clone()),
          ascii_only,
        );
        let require_path_str = concat_string!("require(", import_path, ")");

        if hoisted_entry_star {
          render_cjs_entry_star_require(ctx, importee, &require_path_str, ascii_only, &mut s);
          return;
        }

        let Some(kind) = external_import_kind(ctx, importee, std::iter::empty()) else { return };
        if kind.is_used() {
          let external_module_symbol_name = ctx
            .link_output
            .symbol_db
            .canonical_name_for_or_original(importee.namespace_ref, &ctx.chunk.canonical_names);
          let external_module_symbol_name =
            escape_non_ascii(external_module_symbol_name, ascii_only);
          // `named_imports` only covers imports written by modules that live in this chunk, so the
          // mode set also folds in what the inclusion pass recorded for observers landing here.
          // Deconflicting derives the mixed-mode binding names from this same call.
          let interop_modes = chunk_external_interop_modes(
            ctx.link_output,
            ChunkAssignments::from_graph(ctx.chunk_graph),
            ctx.chunk_idx,
            importee.namespace_ref,
            named_imports.map(Vec::as_slice),
          );
          if let Some(interop_modes) = interop_modes {
            // A module of a deferred closure loads the external lazily with `__toESMCached`, in
            // this chunk or in another chunk (`has_lazy_namespace_load`). The binding of each chunk
            // uses the same helper and key, so all loads give one namespace object. The key is the
            // file name of the external, which is the same in all chunks.
            let cache_key = ctx.link_output.metas[importee_idx]
              .has_lazy_namespace_load
              .then(|| to_ecma_string_literal(&file_name, ascii_only));
            let to_esm_fn = ctx.finalized_string_pattern_for_symbol_ref(
              ctx.link_output.runtime.resolve_symbol(if cache_key.is_some() {
                "__toESMCached"
              } else {
                "__toESM"
              }),
              ctx.chunk_idx,
              &ctx.chunk.canonical_names,
            );
            // `__toESMCached("ext", ` or `__toESM(`.
            let to_esm_call_start = match &cache_key {
              Some(cache_key) => concat_string!(to_esm_fn, "(", cache_key, ", "),
              None => concat_string!(to_esm_fn, "("),
            };
            let canonical_ref = ctx.link_output.symbol_db.canonical_ref_for(importee.namespace_ref);
            if let Some(node_mode_name) = ctx.chunk.node_mode_external_ns_names.get(&canonical_ref)
            {
              // Mixed-mode: emit two __toESM bindings (node-mode and non-node-mode)
              s.push_str(&concat_string!(
                "let ",
                external_module_symbol_name.as_ref(),
                " = ",
                require_path_str,
                ";\n"
              ));
              conversions.push_str(&concat_string!(
                "let ",
                escape_non_ascii(node_mode_name, ascii_only),
                " = ",
                to_esm_call_start,
                external_module_symbol_name.as_ref(),
                ", 1);\n",
                external_module_symbol_name.as_ref(),
                " = ",
                to_esm_call_start,
                external_module_symbol_name.as_ref(),
                ");\n"
              ));
            } else {
              // Single-mode. Both flags can still be set: deconflicting suppresses the node binding
              // when no ESM-format module in the chunk would read it (`chunk_has_node_esm_reader`).
              // Those readers take this plain binding, so non-Node is the mode that matches them.
              let node_mode_arg =
                if interop_modes.node_esm && !interop_modes.non_node_esm { ", 1" } else { "" };
              s.push_str(&concat_string!(
                "let ",
                external_module_symbol_name.as_ref(),
                " = ",
                require_path_str,
                ";\n"
              ));
              conversions.push_str(&concat_string!(
                external_module_symbol_name.as_ref(),
                " = ",
                to_esm_call_start,
                external_module_symbol_name.as_ref(),
                node_mode_arg,
                ");\n"
              ));
            }
          } else {
            // generate code like:
            // let external_module_symbol_name = require("external-module");
            let require_external = concat_string!(
              "let ",
              external_module_symbol_name.as_ref(),
              " = ",
              require_path_str,
              ";\n"
            );
            s.push_str(&require_external);
          }
        } else if ctx.chunk.is_entry_level_external(importee_idx) {
          render_cjs_entry_star_require(ctx, importee, &require_path_str, ascii_only, &mut s);
        } else {
          s.push_str(&require_path_str);
          s.push_str(";\n");
        }
      }
    });

  s.push_str(&conversions);
  s
}

fn collect_hoisted_cjs_symbol_externals(
  ctx: &GenerateContext<'_>,
  direct_external_imports: &FxHashMap<ModuleIdx, &Vec<(ModuleIdx, rolldown_common::NamedImport)>>,
) -> FxHashSet<ModuleIdx> {
  ctx
    .chunk
    .static_imports
    .iter()
    .filter_map(|static_import| match *static_import {
      StaticImport::External(importee_idx)
        if !direct_external_imports.contains_key(&importee_idx)
          && ctx
            .chunk_graph
            .hoisted_entry_external_imports
            .contains(&(ctx.chunk_idx, importee_idx))
          && ctx.chunk.import_symbol_from_external_modules.contains(&importee_idx) =>
      {
        Some(importee_idx)
      }
      _ => None,
    })
    .collect()
}

fn render_cjs_entry_star_require(
  ctx: &GenerateContext<'_>,
  importee: &rolldown_common::ExternalModule,
  require_path_str: &str,
  ascii_only: bool,
  out: &mut String,
) {
  let external_module_symbol_name = ctx
    .link_output
    .symbol_db
    .canonical_name_for_or_original(importee.namespace_ref, &ctx.chunk.canonical_names);
  let external_module_symbol_name = escape_non_ascii(external_module_symbol_name, ascii_only);
  out.push_str(&concat_string!(
    "var ",
    external_module_symbol_name.as_ref(),
    " = ",
    require_path_str,
    ";\n"
  ));
}
