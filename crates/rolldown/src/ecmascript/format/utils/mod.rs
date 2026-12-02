use itertools::Itertools;
use rolldown_common::{ExternalModule, ModuleIdx, OutputFormat};
use rolldown_sourcemap::{Source, SourceJoiner};
use rolldown_utils::ecmascript::{escape_non_ascii, to_ecma_string_literal};

use crate::{
  ecmascript::ecma_generator::{RenderedModuleSource, RenderedModuleSources},
  types::generator::GenerateContext,
  utils::external_import_interop::{ChunkAssignments, chunk_external_interop_modes},
};

pub mod namespace;

/// Categorizes an external import by how it's used in the chunk.
#[derive(Clone, Copy)]
pub enum ExternalImportKind<'a> {
  /// Exports from this external are actually used in the code.
  Used(&'a ExternalModule),
  /// External is only imported for side effects (no exports used).
  SideEffectOnly(&'a ExternalModule),
}

impl<'a> ExternalImportKind<'a> {
  pub fn module(&self) -> &'a ExternalModule {
    match self {
      ExternalImportKind::Used(m) | ExternalImportKind::SideEffectOnly(m) => m,
    }
  }

  pub fn is_used(&self) -> bool {
    matches!(self, ExternalImportKind::Used(_))
  }
}

pub fn render_factory_parameters(
  ctx: &GenerateContext<'_>,
  externals: &[&ExternalModule],
  has_exports: bool,
) -> String {
  let mut parameters: Vec<String> = if has_exports { vec!["exports".to_string()] } else { vec![] };
  externals.iter().for_each(|external| {
    let symbol_name = ctx
      .link_output
      .symbol_db
      .canonical_name_for_or_original(external.namespace_ref, &ctx.chunk.canonical_names);
    parameters.push(escape_non_ascii(symbol_name, ctx.options.charset.is_ascii()).into_owned());
  });
  parameters.join(", ")
}

pub fn render_chunk_external_imports<'a>(
  ctx: &'a GenerateContext<'_>,
) -> (String, Vec<ExternalImportKind<'a>>) {
  let mut import_code = String::new();

  let externals = ctx
    .chunk
    .direct_imports_from_external_modules
    .iter()
    .filter_map(|(importee_id, named_imports)| {
      let importee = ctx.link_output.module_table[*importee_id]
        .as_external()
        .expect("Should be external module here");

      let external_module_symbol_name = ctx
        .link_output
        .symbol_db
        .canonical_name_for_or_original(importee.namespace_ref, &ctx.chunk.canonical_names);
      let external_module_symbol_name =
        escape_non_ascii(external_module_symbol_name, ctx.options.charset.is_ascii());

      if ctx.link_output.used_external_symbols.contains(&importee.namespace_ref) {
        // `named_imports` only covers imports written by modules that live in this chunk, so the
        // mode set also folds in what the inclusion pass recorded for observers landing here.
        // Deconflicting derives the mixed-mode binding names from this same call.
        let interop_modes = chunk_external_interop_modes(
          ctx.link_output,
          ChunkAssignments::from_graph(ctx.chunk_graph),
          ctx.chunk_idx,
          importee.namespace_ref,
          Some(named_imports.as_slice()),
        );
        if let Some(interop_modes) = interop_modes {
          let to_esm_fn_name = ctx.link_output.symbol_db.canonical_name_for_or_original(
            ctx.link_output.runtime.resolve_symbol("__toESM"),
            &ctx.chunk.canonical_names,
          );
          let canonical_ref = ctx.link_output.symbol_db.canonical_ref_for(importee.namespace_ref);

          if let Some(node_mode_name) = ctx.chunk.node_mode_external_ns_names.get(&canonical_ref) {
            // Mixed-mode: emit two __toESM bindings
            import_code.push_str("let ");
            import_code.push_str(&escape_non_ascii(node_mode_name, ctx.options.charset.is_ascii()));
            import_code.push_str(" = ");
            import_code.push_str(to_esm_fn_name);
            import_code.push('(');
            import_code.push_str(&external_module_symbol_name);
            import_code.push_str(", 1);\n");

            import_code.push_str(&external_module_symbol_name);
            import_code.push_str(" = ");
            import_code.push_str(to_esm_fn_name);
            import_code.push('(');
            import_code.push_str(&external_module_symbol_name);
            import_code.push_str(");\n");
          } else {
            // Single-mode. Both flags can still be set: deconflicting suppresses the node binding
            // when no ESM-format module in the chunk would read it (`chunk_has_node_esm_reader`).
            // Those readers take this plain binding, so non-Node is the mode that matches them.
            let is_node_esm = interop_modes.node_esm && !interop_modes.non_node_esm;
            import_code.push_str(&external_module_symbol_name);
            import_code.push_str(" = ");
            import_code.push_str(to_esm_fn_name);
            import_code.push('(');
            import_code.push_str(&external_module_symbol_name);
            if is_node_esm {
              import_code.push_str(", 1");
            }
            import_code.push_str(");\n");
          }
        }
        Some(ExternalImportKind::Used(importee))
      } else if importee.side_effects.has_side_effects() {
        Some(ExternalImportKind::SideEffectOnly(importee))
      } else {
        None
      }
    })
    .collect_vec();

  (import_code, externals)
}

pub fn render_hoisted_keep_names(ctx: &GenerateContext<'_>, source: &mut SourceJoiner<'_>) {
  render_module_keep_names(ctx, source, ctx.chunk.modules.iter().copied());
}

pub(super) fn render_module_keep_names(
  ctx: &GenerateContext<'_>,
  source: &mut SourceJoiner<'_>,
  modules: impl IntoIterator<Item = ModuleIdx>,
) {
  if ctx.hoisted_keep_names.is_empty() {
    return;
  }
  let mut names =
    modules.into_iter().filter_map(|id| ctx.hoisted_keep_names.get(&id)).flatten().peekable();
  if names.peek().is_none() {
    return;
  }
  let helper = ctx.link_output.runtime.resolve_symbol("__name");
  let helper =
    ctx.finalized_string_pattern_for_symbol_ref(helper, ctx.chunk_idx, &ctx.chunk.canonical_names);
  let ascii = ctx.options.charset.is_ascii();
  let indent =
    if matches!(ctx.options.format, OutputFormat::Iife | OutputFormat::Umd) { "\t" } else { "" };
  let helper = escape_non_ascii(&helper, ascii);
  for (original, renamed) in names {
    let renamed = escape_non_ascii(renamed, ascii);
    let original = to_ecma_string_literal(original, ascii);
    source.append_source(format!("{indent}{helper}({renamed}, {original});"));
  }
}

pub fn render_modules_with_peek_runtime_module_at_first<'a>(
  ctx: &GenerateContext<'_>,
  source_joiner: &mut SourceJoiner<'a>,
  module_sources: &'a RenderedModuleSources,
  import_code: impl Source + Send + 'a,
) {
  let mut module_sources_peekable = module_sources.iter().peekable();
  match module_sources_peekable.peek() {
    Some(RenderedModuleSource { module_idx, .. })
      if *module_idx == ctx.link_output.runtime.id() =>
    {
      if let RenderedModuleSource { sources: Some(emitted_sources), .. } =
        module_sources_peekable.next().expect("Must have module")
      {
        for source in emitted_sources.iter() {
          source_joiner.append_source(source);
        }
      }
    }
    _ => {}
  }

  // An empty import prelude is not a source slot. Appending it would make `SourceJoiner` insert a
  // separator line before the modules.
  if !import_code.content().is_empty() {
    source_joiner.append_source(import_code);
  }
  render_hoisted_keep_names(ctx, source_joiner);

  // chunk content
  module_sources_peekable.for_each(
    |RenderedModuleSource { sources: module_render_output, .. }| {
      if let Some(emitted_sources) = module_render_output {
        for source in emitted_sources.as_ref() {
          source_joiner.append_source(source);
        }
      }
    },
  );
}

/// Share the emitted directive context with chunk AST optimization.
pub fn chunk_directives<'a>(ctx: &GenerateContext<'a>) -> Vec<&'a str> {
  let mut directives: Vec<&str> = ctx
    .chunk
    .user_defined_entry_module(&ctx.link_output.module_table)
    .or_else(|| {
      ctx.options.preserve_modules.then_some({
        let first_idx = *ctx.chunk.modules.first()?;
        ctx.link_output.module_table[first_idx].as_normal()?
      })
    })
    .map(|module| {
      module
        .ecma_view
        .directive_range
        .iter()
        .map(|range| &module.source[range.start as usize..range.end as usize])
        .collect()
    })
    .unwrap_or_default();
  match ctx.options.strict {
    rolldown_common::StrictMode::Always => {
      if !directives.iter().any(|directive| is_use_strict_directive(directive)) {
        directives.insert(0, "\"use strict\"");
      }
    }
    rolldown_common::StrictMode::Never => {
      directives.retain(|directive| !is_use_strict_directive(directive));
    }
    rolldown_common::StrictMode::Auto => {}
  }
  directives
}

pub fn render_chunk_directives<'a, T: Iterator<Item = &'a &'a str>>(directives: T) -> String {
  let mut ret = String::new();
  for d in directives {
    ret.push_str(d);
    if (d).ends_with(';') {
      ret.push('\n');
    } else {
      ret.push_str(";\n");
    }
  }
  ret
}

/// Returns `true` if the given directive string is a `"use strict"` directive.
/// Handles both single-quoted (`'use strict'`) and double-quoted (`"use strict"`) forms,
/// with or without a trailing semicolon.
pub fn is_use_strict_directive(s: &str) -> bool {
  s.trim_start_matches(['\'', '"']).trim_end_matches(['\'', '"', ';']) == "use strict"
}
