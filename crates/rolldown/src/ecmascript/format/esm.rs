use itertools::Itertools;
use rolldown_common::{
  AddonRenderContext, Chunk, ChunkIdx, ConcatenateWrappedModuleKind, ConcatenatedGroupEvent,
  ExportsKind, ExternalModule, ImportKind, ImportRecordIdx, ModuleIdx, NamedImport, OutputFormat,
  RUNTIME_MODULE_KEY, Specifier, StaticImport, SymbolRef, UsedSymbolRefs, WrapKind,
};
use rolldown_sourcemap::SourceJoiner;
use rolldown_utils::{
  concat_string,
  ecmascript::{escape_non_ascii, to_ecma_string_literal, to_module_import_export_name_with_ascii},
};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{
  share_factory::render_inline_records,
  utils::{
    external_import_kind, is_esm_external_binding_used, is_use_strict_directive,
    render_chunk_directives, render_hoisted_keep_names, render_module_keep_names,
  },
};
use crate::{
  chunk_graph::ChunkGraph,
  ecmascript::ecma_generator::{RenderedModuleSource, RenderedModuleSources},
  hmr::module_graph_delta::RowsSession,
  stages::link_stage::LinkStageOutput,
  types::generator::GenerateContext,
  utils::{
    chunk::render_chunk_exports::{render_chunk_exports, render_wrapped_entry_chunk},
    render_ecma_module::module_debug_comment,
  },
};

/// `carried_sources`: the inline common chunk records this file carries, finalized and printed
/// for it; empty unless this file carries a record.
#[expect(clippy::needless_pass_by_value)]
pub fn render_esm<'code>(
  ctx: &GenerateContext<'code>,
  addon_render_context: AddonRenderContext<'code>,
  module_sources: &mut RenderedModuleSources,
  carried_sources: &mut [(ChunkIdx, RenderedModuleSources)],
) -> SourceJoiner<'code> {
  let mut source_joiner = SourceJoiner::with_capacity(module_sources.len().saturating_mul(2) + 16);
  let AddonRenderContext { hashbang, banner, intro, outro, footer, directives } =
    addon_render_context;

  if let Some(hashbang) = hashbang {
    source_joiner.append_source(hashbang);
  }

  if let Some(banner) = banner {
    source_joiner.append_source(banner);
  }

  // https://github.com/evanw/esbuild/blob/d34e79e2a998c21bb71d57b92b0017ca11756912/internal/linker/linker.go#L5686-L5698
  if !directives.is_empty() {
    let rendered_chunk_directives =
      render_chunk_directives(directives.iter().filter(|d| !is_use_strict_directive(d)));
    if !rendered_chunk_directives.is_empty() {
      source_joiner.append_source(rendered_chunk_directives);
    }
  }

  if let Some(intro) = intro {
    source_joiner.append_source(intro);
  }

  if let Some(imports) = render_esm_chunk_imports(ctx) {
    source_joiner.append_source(imports);
  }
  if !ctx.chunk_graph.async_consumer_layers.contains_key(&ctx.chunk_idx)
    && module_sources.first().is_none_or(|m| m.module_idx != ctx.link_output.runtime.id())
  {
    render_hoisted_keep_names(ctx, &mut source_joiner);
  }

  if let Some((_, factory)) = ctx.chunk.node_require_import() {
    let name = ctx.link_output.symbol_db.canonical_name_for_or_original(
      ctx.link_output.runtime.resolve_symbol("__require"),
      &ctx.chunk.canonical_names,
    );
    // The function is hoisted so a wrapper in a cycle can use it before this file's body runs.
    source_joiner.append_source(format!(
      "function {name}() {{\n\tconst require = {factory}(import.meta.url);\n\t{name} = () => require;\n\treturn require;\n}}\n"
    ));
  }

  // Register inline common chunk records and initialize their bridges before this file's module bodies run.
  render_inline_records(ctx, &mut source_joiner, carried_sources);

  if let Some(entry_module) = ctx.chunk.entry_module(&ctx.link_output.module_table) {
    if matches!(entry_module.exports_kind, ExportsKind::Esm) {
      for importee_idx in ctx.chunk.entry_level_external_module_idx.iter().copied() {
        if ctx.chunk_graph.hoisted_entry_external_imports.contains(&(ctx.chunk_idx, importee_idx)) {
          continue;
        }
        if let Some(stmt) = render_esm_entry_star_reexport(ctx, importee_idx, false) {
          source_joiner.append_source(stmt);
        }
      }
    }
  }

  // chunk content
  render_chunk_content(ctx, module_sources, &mut source_joiner);

  if let Some(source) = render_wrapped_entry_chunk(ctx, None) {
    source_joiner.append_source(source);
  }

  if let Some(source) = render_lazy_host_init_call(ctx) {
    source_joiner.append_source(source);
  }

  if let Some(exports) = render_chunk_exports(ctx, None) {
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

fn render_chunk_content(
  ctx: &GenerateContext<'_>,
  module_sources: &mut [RenderedModuleSource],
  source_joiner: &mut SourceJoiner<'_>,
) {
  if let Some(layers) = ctx.chunk_graph.async_consumer_layers.get(&ctx.chunk_idx) {
    render_async_consumers(ctx, layers, module_sources, source_joiner);
    return;
  }
  // Dev chunks register graph rows for HMR after the runtime is available and before the user modules run.
  let mut dev_graph_prelude = ctx.dev_rows.and_then(|dev_rows| {
    crate::hmr::module_graph_delta::render_register_graph_source(
      &ctx.link_output.module_table,
      ctx.chunk.modules.iter().copied(),
      &ctx.link_output.user_defined_entry_modules,
      RowsSession::Build(dev_rows),
    )
  });
  // The per-module runtime checks below are reached through `take_if`, so they run only
  // while a prelude is still pending — never in production, and at most until the runtime
  // module is found in dev.
  let is_runtime_module =
    |idx: ModuleIdx| ctx.link_output.module_table[idx].id().as_str() == RUNTIME_MODULE_KEY;
  let chunk_carries_runtime =
    dev_graph_prelude.is_some() && ctx.chunk.modules.iter().copied().any(is_runtime_module);
  if !chunk_carries_runtime {
    if let Some(prelude) = dev_graph_prelude.take() {
      source_joiner.append_source(prelude);
    }
  }

  // If there is no concatenate_wrapping_modules, just concate all modules by exec order.
  if ctx.chunk.module_groups.is_empty() {
    module_sources.iter_mut().for_each(|module_source| {
      let module_idx = module_source.module_idx;
      module_source.append_all_to(source_joiner);
      if let Some(prelude) = dev_graph_prelude.take_if(|_| is_runtime_module(module_idx)) {
        source_joiner.append_source(prelude);
      }
      if module_idx == ctx.link_output.runtime.id() {
        render_hoisted_keep_names(ctx, source_joiner);
      }
    });
    return;
  }
  // `group_deferred_modules` makes no groups in dev mode, so no prelude is pending here.
  debug_assert!(dev_graph_prelude.is_none());
  render_deferred_groups(ctx, module_sources, source_joiner);
}

/// ESM resumes the synchronous ancestors of a fulfilled async module in one job, in
/// evaluation order. A thrown value rejects that consumer's ancestors; its ready siblings
/// still run. See internal-docs/import-defer/implementation.md.
fn render_async_consumers(
  ctx: &GenerateContext<'_>,
  widths: &[usize],
  module_sources: &mut [RenderedModuleSource],
  out: &mut SourceJoiner<'_>,
) {
  // If the runtime merged into this entry after planning, it is first in execution order.
  let mut consumers = module_sources;
  if consumers.first().is_some_and(|first| first.module_idx == ctx.link_output.runtime.id()) {
    let (first, rest) = consumers.split_first_mut().expect("checked non-empty");
    let first_idx = first.module_idx;
    first.append_all_to(out);
    render_module_keep_names(ctx, out, [first_idx]);
    consumers = rest;
  }
  if !ctx.hoisted_keep_names.is_empty() {
    // Only single-consumer layers declare their functions in the file scope. Siblings
    // declare theirs inside the callbacks below.
    let mut offset = 0;
    let file_scope: Vec<ModuleIdx> = widths
      .iter()
      .filter_map(|&width| {
        let first = offset;
        offset += width;
        (width == 1).then(|| consumers[first].module_idx)
      })
      .collect();
    render_module_keep_names(ctx, out, file_scope);
  }
  for &width in widths {
    let (layer, rest) = consumers.split_at_mut(width);
    consumers = rest;
    if let [module] = layer {
      module.append_all_to(out);
      continue;
    }
    out.append_source(
      ";((inits) => {
	let failure;
	for (let i = 0; i < inits.length; i++) {
		try { inits[i](); } catch (error) { if (!failure) failure = [error]; }
	}
	if (failure) throw failure[0];
})([",
    );
    for module in layer {
      out.append_source("() => {");
      render_module_keep_names(ctx, out, [module.module_idx]);
      module.append_all_to(out);
      out.append_source("},");
    }
    out.append_source("]);");
  }
  debug_assert!(consumers.is_empty());
}

/// Renders a chunk with deferred groups (`group_deferred_modules`):
/// - A member adds, at its own place, only its declarations.
/// - A root adds its declarations and the start of its wrapper, then the CommonJS wrappers of
///   the group, the bodies of the members in the order of evaluation, its own body, and the end
///   of its wrapper.
///
/// See internal-docs/import-defer/implementation.md ("Deferred groups").
fn render_deferred_groups(
  ctx: &GenerateContext<'_>,
  module_sources: &mut [RenderedModuleSource],
  source_joiner: &mut SourceJoiner<'_>,
) {
  let idx_by_module = module_sources
    .iter()
    .enumerate()
    .map(|(idx, source)| (source.module_idx, idx))
    .collect::<FxHashMap<_, _>>();
  // The CommonJS modules of a group keep their `require_*` wrapper, and the whole wrapper
  // declaration goes in the wrapper of the root (`commonjs_modules_of_groups`).
  let mut commonjs_by_root: FxHashMap<ModuleIdx, Vec<ModuleIdx>> = FxHashMap::default();
  for group in &ctx.chunk.module_groups {
    let commonjs = group
      .modules
      .iter()
      .copied()
      .filter(|&idx| matches!(ctx.link_output.metas[idx].wrap_kind(), WrapKind::Cjs))
      .collect_vec();
    if !commonjs.is_empty() {
      commonjs_by_root.insert(group.entry, commonjs);
    }
  }
  let moved_commonjs = commonjs_by_root.values().flatten().copied().collect::<FxHashSet<_>>();
  for source_idx in 0..module_sources.len() {
    let module_idx = module_sources[source_idx].module_idx;
    if moved_commonjs.contains(&module_idx) {
      continue;
    }
    let had_declarations = module_sources[source_idx].append_declarations_to(source_joiner);
    if module_idx == ctx.link_output.runtime.id() {
      render_hoisted_keep_names(ctx, source_joiner);
    }
    if !matches!(
      ctx.link_output.metas[module_idx].concatenated_wrapped_module_kind,
      ConcatenateWrappedModuleKind::Root
    ) {
      continue;
    }
    let Some((wrapper_start, wrapper_end)) = ctx
      .chunk
      .module_idx_to_render_concatenated_module
      .get(&module_idx)
      .and_then(|parts| parts.root_wrapper.as_ref())
    else {
      debug_assert!(false, "the finalizer gives each root the text of its wrapper");
      continue;
    };
    // The debug comment of a module comes with its first source. A root with no declarations
    // starts at its wrapper.
    if !had_declarations && let Some(comment) = group_debug_comment(ctx, module_idx) {
      source_joiner.append_source(comment);
    }
    source_joiner.append_source(wrapper_start.clone());
    // The wrapper declarations come first: the member bodies and the pre-calls can call them.
    let mut after_members = false;
    for commonjs in commonjs_by_root.get(&module_idx).into_iter().flatten() {
      if let Some(&cjs_idx) = idx_by_module.get(commonjs) {
        let cjs_source = &mut module_sources[cjs_idx];
        let has_any = !cjs_source.declarations.is_empty() || !cjs_source.body.is_empty();
        cjs_source.append_all_to(source_joiner);
        after_members |= has_any;
      }
    }
    let (members_appended, root_steps) =
      append_group_member_bodies(ctx, module_idx, &idx_by_module, module_sources, source_joiner);
    after_members |= members_appended;
    let has_body = module_sources[source_idx].has_body();
    if after_members
      && (!root_steps.is_empty() || has_body)
      && let Some(comment) = group_debug_comment(ctx, module_idx)
    {
      source_joiner.append_source(comment);
    }
    if !root_steps.is_empty() {
      source_joiner.append_source(root_steps.join("\n"));
    }
    module_sources[source_idx].append_body_to(source_joiner);
    source_joiner.append_source(wrapper_end.clone());
  }
}

/// The debug comment of the part of a module that is in the wrapper of a root.
fn group_debug_comment(ctx: &GenerateContext<'_>, module_idx: ModuleIdx) -> Option<String> {
  ctx.link_output.module_table[module_idx]
    .as_normal()
    .and_then(|module| module_debug_comment(module, ctx.options))
}

/// Adds the body of each member that the group of `root` evaluates, depth first in the order of
/// the steps (`ConcatenatedGroupEvent`), as the spec `InnerModuleEvaluation` does: a member body
/// comes after the bodies of the members that it imports. Before a member body, it adds the
/// pending steps of the importer, in their order:
/// - the calls of the functions outside the group that the importer calls before that member
///   (the pre-calls), so that those modules still evaluate first. The importer calls them again
///   in its body, and the second call does nothing. A pre-call that an earlier pre-call of the
///   same group already made is not added again.
/// - the statements that the finalizer moved out of the body of the importer (`Init`), so that
///   the member body can read their bindings.
///
/// A moved statement with no member body after it comes before the body of its module, after
/// the pending pre-calls before it. Returns true if it added a source, and the steps that come
/// before the body of the root.
fn append_group_member_bodies<'ctx>(
  ctx: &'ctx GenerateContext<'_>,
  root: ModuleIdx,
  idx_by_module: &FxHashMap<ModuleIdx, usize>,
  module_sources: &mut [RenderedModuleSource],
  source_joiner: &mut SourceJoiner<'_>,
) -> (bool, Vec<&'ctx str>) {
  let mut appended = false;
  let events_of = |module_idx: ModuleIdx| {
    ctx
      .chunk
      .module_idx_to_render_concatenated_module
      .get(&module_idx)
      .map_or(&[][..], |parts| parts.group_events.as_slice())
  };
  let mut visited = FxHashSet::from_iter([root]);
  let mut pre_called: FxHashSet<&str> = FxHashSet::default();
  let mut root_steps = vec![];
  // (module, index of the next step, the pending steps)
  let mut stack: Vec<(ModuleIdx, usize, Vec<&ConcatenatedGroupEvent>)> = vec![(root, 0, vec![])];
  while let Some(top) = stack.last_mut() {
    let events = events_of(top.0);
    let Some(event) = events.get(top.1) else {
      let (module_idx, _, pending) = stack.pop().expect("the stack is not empty");
      let steps = group_steps_to_write(&pending, &mut pre_called, true);
      if module_idx == root {
        root_steps = steps;
        continue;
      }
      let has_body = idx_by_module
        .get(&module_idx)
        .is_some_and(|&member_idx| module_sources[member_idx].has_body());
      if has_body || !steps.is_empty() {
        if let Some(comment) = group_debug_comment(ctx, module_idx) {
          source_joiner.append_source(comment);
        }
        appended = true;
      }
      if !steps.is_empty() {
        source_joiner.append_source(steps.join("\n"));
      }
      if let Some(&member_idx) = idx_by_module.get(&module_idx) {
        module_sources[member_idx].append_body_to(source_joiner);
      }
      continue;
    };
    top.1 += 1;
    match event {
      ConcatenatedGroupEvent::Call(_) | ConcatenatedGroupEvent::Init(_) => top.2.push(event),
      ConcatenatedGroupEvent::Member(member) => {
        if !visited.insert(*member) {
          continue;
        }
        let steps = group_steps_to_write(&top.2, &mut pre_called, false);
        top.2.clear();
        if !steps.is_empty() {
          source_joiner.append_source(steps.join("\n"));
          appended = true;
        }
        stack.push((*member, 0, vec![]));
      }
    }
  }
  (appended, root_steps)
}

/// The texts of the pending steps of a module to write now, in their order. A pre-call that the
/// group already made is not written again. Each moved statement is written, because each one
/// is pending only one time. With `until_last_init`, the steps end at the last moved statement:
/// the body of the module makes the calls after it.
fn group_steps_to_write<'ctx>(
  pending: &[&'ctx ConcatenatedGroupEvent],
  pre_called: &mut FxHashSet<&'ctx str>,
  until_last_init: bool,
) -> Vec<&'ctx str> {
  let end = if until_last_init {
    pending
      .iter()
      .rposition(|event| matches!(event, ConcatenatedGroupEvent::Init(_)))
      .map_or(0, |idx| idx + 1)
  } else {
    pending.len()
  };
  pending[..end]
    .iter()
    .filter_map(|event| match event {
      ConcatenatedGroupEvent::Call(call) => pre_called.insert(call).then_some(call.as_str()),
      ConcatenatedGroupEvent::Init(init) => Some(init.as_str()),
      ConcatenatedGroupEvent::Member(_) => None,
    })
    .collect()
}

fn render_esm_chunk_imports(ctx: &GenerateContext<'_>) -> Option<String> {
  let mut s = String::new();
  let ascii_only = ctx.options.charset.is_ascii();
  let require_import = ctx.chunk.node_require_import();
  let local_require = require_import.map(|_| ctx.link_output.runtime.resolve_symbol("__require"));
  let direct_external_imports = ctx
    .chunk
    .direct_imports_from_external_modules
    .iter()
    .map(|(importee_id, named_imports)| (*importee_id, named_imports))
    .collect::<FxHashMap<_, _>>();
  let mut rendered_external_import_namespace_modules = FxHashSet::default();
  // The chunk imports and the external imports in the order of `static_imports`. An entry-level
  // `export *` from an external module is written after the imports.
  for static_import in &ctx.chunk.static_imports {
    let exporter_id = match *static_import {
      StaticImport::Chunk(exporter_id) => exporter_id,
      StaticImport::External(importee_id) => {
        let named_imports = direct_external_imports.get(&importee_id);
        let factory = require_import.filter(|&(module, _)| module == importee_id);
        let hoisted_star =
          ctx.chunk_graph.hoisted_entry_external_imports.contains(&(ctx.chunk_idx, importee_id));
        if named_imports.is_none() && factory.is_none() && !hoisted_star {
          continue;
        }
        let importee = &ctx.link_output.module_table[importee_id]
          .as_external()
          .expect("Should be external module here");
        if let Some(named_imports) = named_imports {
          let mut has_importee_imported = false;
          s += &render_named_imports(
            ctx,
            importee,
            named_imports.iter(),
            &mut has_importee_imported,
            &mut rendered_external_import_namespace_modules,
            has_evaluation_phase_import(ctx, importee_id, named_imports),
          );
        }
        if let Some((_, name)) = factory {
          s += &create_import_declaration(
            vec![format!("createRequire as {name}")],
            &[],
            &importee.get_import_path(ctx.chunk, ctx.resolved_paths),
            importee.attributes.to_with_clause(ascii_only),
            ascii_only,
          );
        }
        if hoisted_star && let Some(stmt) = render_esm_entry_star_reexport(ctx, importee_id, true) {
          s += &stmt;
        }
        continue;
      }
    };
    let items = ctx
      .chunk
      .imports_from_other_chunks
      .get(&exporter_id)
      .expect("every chunk of `static_imports` is in `imports_from_other_chunks`");
    let importee_chunk = &ctx.chunk_graph.chunk_table[exporter_id];
    let import_path = ctx.chunk.import_path_for(importee_chunk);
    let mut namespace_imported = false;
    let mut default_alias = vec![];
    // Track seen canonical refs to avoid duplicate imports.
    // Multiple import_refs can resolve to the same canonical_ref (e.g., re-exports from CJS modules),
    // and we only need to import once per unique canonical symbol.
    let mut seen_canonical_refs: FxHashSet<SymbolRef> = FxHashSet::default();
    let mut specifiers = items
      .iter()
      .filter_map(|item| {
        let canonical_ref = ctx.link_output.symbol_db.canonical_ref_for(item.import_ref);
        // This chunk declares `__require` locally. The static import evaluates the runtime chunk.
        if Some(canonical_ref) == local_require {
          return None;
        }
        // Skip if we've already processed this canonical symbol
        if !seen_canonical_refs.insert(canonical_ref) {
          return None;
        }
        let imported = ctx
          .link_output
          .symbol_db
          .canonical_name_for_or_original(canonical_ref, &ctx.chunk.canonical_names);
        let rendered_imported = escape_non_ascii(imported, ascii_only);
        if item.import_chunk_namespace {
          s.push_str("import * as ");
          s.push_str(&rendered_imported);
          s.push_str(" from ");
          s.push_str(&to_ecma_string_literal(&import_path, ascii_only));
          s.push_str(";\n");
          namespace_imported = true;
          return None;
        }
        let alias = &ctx.render_export_items_index_vec[exporter_id]
          .get(&item.import_ref)
          .expect("should have export item index")[0];
        if alias.as_str() == imported {
          Some(to_module_import_export_name_with_ascii(alias.as_str(), ascii_only))
        } else {
          if alias.as_str() == "default" {
            default_alias.push(rendered_imported.into_owned());
            return None;
          }
          Some(concat_string!(
            to_module_import_export_name_with_ascii(alias, ascii_only),
            " as ",
            rendered_imported
          ))
        }
      })
      .collect::<Vec<_>>();
    specifiers.sort_unstable();

    if !namespace_imported || !specifiers.is_empty() || !default_alias.is_empty() {
      s.push_str(&create_import_declaration(
        specifiers,
        &default_alias,
        &import_path,
        None,
        ascii_only,
      ));
    }
  }
  (!s.is_empty()).then_some(s)
}

fn render_esm_entry_star_reexport(
  ctx: &GenerateContext<'_>,
  importee_idx: ModuleIdx,
  semicolon: bool,
) -> Option<String> {
  let m = ctx.link_output.module_table[importee_idx].as_external()?;
  let ext_name = m.get_import_path(ctx.chunk, ctx.resolved_paths);
  let ascii_only = ctx.options.charset.is_ascii();
  // The attributes are part of the external module in both modes, so every import and re-export of
  // it carries them.
  let with_clause = m.attributes.to_with_clause(ascii_only);
  Some(concat_string!(
    "export * from ",
    to_ecma_string_literal(&ext_name, ascii_only),
    with_clause.map(|attr| concat_string!(" ", attr)).unwrap_or_default(),
    if semicolon { ";\n" } else { "\n" }
  ))
}

/// The calls in the init chunk of one or more deferred modules (`plan_lazy_host_inits`):
/// `init_x();`, or `await init_x();` when the module can evaluate top-level await. The init chunk
/// imports each `init_x` from the host of the modules.
/// See internal-docs/import-defer/implementation.md ("Init after the import of a host").
fn render_lazy_host_init_call(ctx: &GenerateContext<'_>) -> Option<String> {
  let init_chunk = ctx.chunk_graph.lazy_host_inits.host_by_init_chunk.get(&ctx.chunk_idx)?;
  let mut code = String::new();
  for &module in &init_chunk.modules {
    let Some(target) = ctx.esm_init_target(module) else { continue };
    let name = ctx.finalized_string_pattern_for_symbol_ref(
      target.wrapper_ref,
      ctx.chunk_idx,
      &ctx.chunk.canonical_names,
    );
    let name = escape_non_ascii(&name, ctx.options.charset.is_ascii());
    if target.tla_tainted {
      code.push_str("await ");
    }
    code.push_str(&name);
    code.push_str("();\n");
  }
  (!code.is_empty()).then_some(code)
}

/// Whether `named_import` comes from `import defer * as ns from '...'`.
fn is_defer_phase_import(
  link_output: &LinkStageOutput,
  importer: ModuleIdx,
  named_import: &NamedImport,
) -> bool {
  link_output.module_table[importer]
    .as_normal()
    .is_some_and(|module| module.import_records[named_import.record_idx].is_defer_phase())
}

/// Whether `named_import` comes from `import source x from '...'`.
fn is_source_phase_import(
  link_output: &LinkStageOutput,
  importer: ModuleIdx,
  named_import: &NamedImport,
) -> bool {
  link_output.module_table[importer]
    .as_normal()
    .is_some_and(|module| module.import_records[named_import.record_idx].is_source_phase())
}

/// Whether `chunk` imports `external_idx` in the evaluation phase. A source phase import never
/// evaluates the external, and `import defer` does not evaluate it when the chunk loads. Thus, an
/// external that this chunk imports only in these phases gets no bare `import 'ext'` for its side
/// effects. See internal-docs/source-phase-imports/implementation.md.
pub fn has_evaluation_phase_import_for_chunk(
  chunk: &Chunk,
  link_output: &LinkStageOutput,
  format: OutputFormat,
  entry_level_star_records: &FxHashSet<(ModuleIdx, ImportRecordIdx)>,
  entry_level_star_records_needing_chunk_import: &FxHashSet<(ModuleIdx, ImportRecordIdx)>,
  external_idx: ModuleIdx,
  named_imports: &[(ModuleIdx, NamedImport)],
) -> bool {
  // Only an evaluation phase record adds an external without named imports.
  if named_imports.is_empty()
    || named_imports.iter().any(|(importer, named_import)| {
      !is_source_phase_import(link_output, *importer, named_import)
        && !is_defer_phase_import(link_output, *importer, named_import)
    })
  {
    return true;
  }
  chunk.modules.iter().any(|&module_idx| {
    link_output.module_table[module_idx].as_normal().is_some_and(|module| {
      let meta = &link_output.metas[module_idx];
      module.import_records.iter_enumerated().any(|(rec_idx, rec)| {
        rec.kind == ImportKind::Import
          && rec.resolved_module == Some(external_idx)
          && !rec.is_source_phase()
          && !rec.is_defer_phase()
          && ChunkGraph::external_star_needs_chunk_import_for_chunk(
            chunk,
            meta,
            module_idx,
            rec_idx,
            rec.meta,
            external_idx,
            format,
            entry_level_star_records,
            entry_level_star_records_needing_chunk_import,
          )
      })
    })
  })
}

fn has_evaluation_phase_import(
  ctx: &GenerateContext<'_>,
  external_idx: ModuleIdx,
  named_imports: &[(ModuleIdx, NamedImport)],
) -> bool {
  has_evaluation_phase_import_for_chunk(
    ctx.chunk,
    ctx.link_output,
    ctx.options.format,
    &ctx.chunk_graph.entry_level_star_records,
    &ctx.chunk_graph.entry_level_star_records_needing_chunk_import,
    external_idx,
    named_imports,
  )
}

/// Returns the first deferred namespace binding of `importee` that must stay in `esm` output even
/// when unused, so the runtime still links `importee` and executes its top-level `await`.
///
/// Only applies when `importee` may have side effects, the chunk has no evaluation-phase import of
/// `importee`, and no deferred import binding of `importee` is already used.
/// See internal-docs/import-defer/implementation.md ("External modules").
#[expect(clippy::too_many_arguments)]
pub fn unused_deferred_external_import(
  chunk: &Chunk,
  link_output: &LinkStageOutput,
  used_symbol_refs: &UsedSymbolRefs,
  format: OutputFormat,
  import_defer_enabled: bool,
  entry_level_star_records: &FxHashSet<(ModuleIdx, ImportRecordIdx)>,
  entry_level_star_records_needing_chunk_import: &FxHashSet<(ModuleIdx, ImportRecordIdx)>,
  importee: &ExternalModule,
  named_imports: &[(ModuleIdx, NamedImport)],
) -> Option<SymbolRef> {
  if !import_defer_enabled
    || !matches!(format, OutputFormat::Esm)
    || !importee.side_effects.has_side_effects()
    || has_evaluation_phase_import_for_chunk(
      chunk,
      link_output,
      format,
      entry_level_star_records,
      entry_level_star_records_needing_chunk_import,
      importee.idx,
      named_imports,
    )
  {
    return None;
  }
  let mut first_deferred = None;
  for (importer, named_import) in named_imports {
    if !is_defer_phase_import(link_output, *importer, named_import) {
      continue;
    }
    if is_esm_external_binding_used(link_output, used_symbol_refs, named_import.imported_as) {
      return None;
    }
    if first_deferred.is_none() {
      first_deferred = Some(named_import.imported_as);
    }
  }
  first_deferred
}

fn push_deferred_import_decl(
  s: &mut String,
  ctx: &GenerateContext<'_>,
  importee: &ExternalModule,
  rendered_alias: &str,
  ascii_only: bool,
) {
  s.push_str("import defer * as ");
  s.push_str(rendered_alias);
  s.push_str(" from ");
  s.push_str(&to_ecma_string_literal(
    &importee.get_import_path(ctx.chunk, ctx.resolved_paths),
    ascii_only,
  ));
  if let Some(with_clause) = importee.attributes.to_with_clause(ascii_only) {
    s.push(' ');
    s.push_str(&with_clause);
  }
  s.push_str(";\n");
}

fn create_import_declaration(
  mut specifiers: Vec<String>,
  default_alias: &[String],
  path: &str,
  with_clause: Option<String>,
  ascii_only: bool,
) -> String {
  let mut ret = String::new();
  let first_default_alias = match &default_alias {
    [] => None,
    [first] => Some(first),
    [first, rest @ ..] => {
      specifiers.extend(rest.iter().map(|item| concat_string!("default as ", item)));
      Some(first)
    }
  };
  if !specifiers.is_empty() {
    ret.push_str("import ");
    if let Some(first_default_alias) = first_default_alias {
      ret.push_str(first_default_alias);
      ret.push_str(", ");
    }
    ret.push_str("{ ");
    ret.push_str(&specifiers.join(", "));
    ret.push_str(" } from ");
    ret.push_str(&to_ecma_string_literal(path, ascii_only));
  } else if let Some(first_default_alias) = first_default_alias {
    ret.push_str("import ");
    ret.push_str(first_default_alias);
    ret.push_str(" from ");
    ret.push_str(&to_ecma_string_literal(path, ascii_only));
  } else {
    ret.push_str("import ");
    ret.push_str(&to_ecma_string_literal(path, ascii_only));
  }

  if let Some(with_clause) = with_clause {
    ret.push(' ');
    ret.push_str(&with_clause);
  }
  ret.push_str(";\n");
  ret
}

/// `import source x from 'path'`, with the `with` clause of the external when it has one.
fn create_source_import_declaration(
  alias: &str,
  path: &str,
  with_clause: Option<String>,
  ascii_only: bool,
) -> String {
  concat_string!(
    "import source ",
    alias,
    " from ",
    to_ecma_string_literal(path, ascii_only),
    with_clause.map(|attr| concat_string!(" ", attr)).unwrap_or_default(),
    ";\n"
  )
}

fn render_named_imports<'a, I>(
  ctx: &GenerateContext<'_>,
  importee: &ExternalModule,
  named_imports: I,
  is_importee_rendered: &mut bool,
  rendered_external_import_namespace_modules: &mut FxHashSet<ModuleIdx>,
  has_evaluation_phase_import: bool,
) -> String
where
  I: Iterator<Item = &'a (ModuleIdx, rolldown_common::NamedImport)>,
{
  let mut s = String::new();
  let ascii_only = ctx.options.charset.is_ascii();
  let mut default_alias = vec![];
  let mut rendered_deferred_aliases = FxHashSet::default();
  let mut rendered_source_aliases = FxHashSet::default();
  let mut first_unused_deferred = None;
  let specifiers = named_imports
    .filter_map(|(importer, named_import)| {
      let is_deferred = is_defer_phase_import(ctx.link_output, *importer, named_import);
      let kind = external_import_kind(ctx, importee, std::iter::once(named_import.imported_as));
      if !kind.is_some_and(|kind| kind.is_used()) {
        if is_deferred && first_unused_deferred.is_none() {
          first_unused_deferred = Some(named_import.imported_as);
        }
        return None;
      }
      let alias = ctx
        .link_output
        .symbol_db
        .canonical_name_for_or_original(named_import.imported_as, &ctx.chunk.canonical_names);
      let rendered_alias = escape_non_ascii(alias, ascii_only);
      if is_deferred {
        // `import defer * as ns from 'ext'`. It is a separate declaration, and it does not
        // evaluate the external.
        if rendered_deferred_aliases.insert(rendered_alias.to_string()) {
          push_deferred_import_decl(&mut s, ctx, importee, &rendered_alias, ascii_only);
        }
        return None;
      }
      if is_source_phase_import(ctx.link_output, *importer, named_import) {
        // `import source x from 'ext'` has exactly one binding, so it is a separate declaration.
        // It does not count as an import of the external: it does not evaluate it.
        if rendered_source_aliases.insert(rendered_alias.to_string()) {
          s.push_str(&create_source_import_declaration(
            &rendered_alias,
            &importee.get_import_path(ctx.chunk, ctx.resolved_paths),
            importee.attributes.to_with_clause(ascii_only),
            ascii_only,
          ));
        }
        return None;
      }
      match &named_import.imported {
        Specifier::Star => {
          if rendered_external_import_namespace_modules.contains(&importee.idx) {
            return None;
          }
          rendered_external_import_namespace_modules.insert(importee.idx);
          *is_importee_rendered = true;
          s.push_str("import * as ");
          s.push_str(&rendered_alias);
          s.push_str(" from ");
          s.push_str(&to_ecma_string_literal(
            &importee.get_import_path(ctx.chunk, ctx.resolved_paths),
            ascii_only,
          ));
          if let Some(with_clause) = importee.attributes.to_with_clause(ascii_only) {
            s.push(' ');
            s.push_str(&with_clause);
          }
          s.push_str(";\n");
          None
        }
        Specifier::Literal(imported) => {
          if alias == imported.as_str() {
            Some(rendered_alias.into_owned())
          } else {
            if imported.as_str() == "default" {
              default_alias.push(rendered_alias.into_owned());
              return None;
            }
            let imported = to_module_import_export_name_with_ascii(imported, ascii_only);
            Some(concat_string!(imported, " as ", rendered_alias))
          }
        }
      }
    })
    .sorted_unstable()
    .dedup()
    .collect::<Vec<_>>();
  default_alias.sort_unstable();
  default_alias.dedup();

  if !specifiers.is_empty()
    || !default_alias.is_empty()
    || (!*is_importee_rendered
      && has_evaluation_phase_import
      && external_import_kind(ctx, importee, std::iter::empty()).is_some())
  {
    *is_importee_rendered = true;
    s.push_str(&create_import_declaration(
      specifiers,
      &default_alias,
      &importee.get_import_path(ctx.chunk, ctx.resolved_paths),
      importee.attributes.to_with_clause(ascii_only),
      ascii_only,
    ));
  } else if !*is_importee_rendered
    && rendered_deferred_aliases.is_empty()
    && !has_evaluation_phase_import
    && external_import_kind(ctx, importee, std::iter::empty()).is_some()
    && let Some(unused_deferred) = first_unused_deferred
  {
    // Keep one `import defer * as ns from 'ext'` even when `ns` is unused so the runtime still
    // gathers and runs any top-level `await` in `ext` without evaluating its synchronous body.
    let alias = ctx
      .link_output
      .symbol_db
      .canonical_name_for_or_original(unused_deferred, &ctx.chunk.canonical_names);
    let rendered_alias = escape_non_ascii(alias, ascii_only);
    push_deferred_import_decl(&mut s, ctx, importee, &rendered_alias, ascii_only);
  }
  s
}
