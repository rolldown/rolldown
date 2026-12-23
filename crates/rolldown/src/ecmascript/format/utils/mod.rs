use itertools::Itertools;
use oxc_str::CompactStr;
use rolldown_common::{ExternalInteropUse, ExternalModule, ModuleIdx, OutputFormat, SymbolRef};
use rolldown_sourcemap::SourceJoiner;
use rolldown_utils::ecmascript::{escape_non_ascii, to_ecma_string_literal};

use crate::{
  ecmascript::ecma_generator::{RenderedModuleSource, RenderedModuleSources},
  types::generator::GenerateContext,
  utils::external_import_interop::{
    ChunkAssignments, chunk_external_interop_modes, to_esm_flags_arg,
  },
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

pub fn external_import_kind<'a>(
  ctx: &GenerateContext<'_>,
  importee: &'a ExternalModule,
  mut named_imports: impl Iterator<Item = SymbolRef>,
) -> Option<ExternalImportKind<'a>> {
  let used = match ctx.options.format {
    // Merged external imports share a canonical binding across chunks, so check liveness on the
    // original import binding. Re-exported imports that skip the merger use their local canonical
    // binding.
    OutputFormat::Esm => named_imports.any(|local| {
      let canonical = ctx.link_output.symbol_db.canonical_ref_for(local);
      let binding =
        if ctx.link_output.module_table[canonical.owner].is_external() { local } else { canonical };
      ctx.used_symbol_refs.contains(&binding)
    }),
    _ => ctx.link_output.used_external_symbols.contains(&importee.namespace_ref),
  };
  if used {
    return Some(ExternalImportKind::Used(importee));
  }
  importee.side_effects.has_side_effects().then_some(ExternalImportKind::SideEffectOnly(importee))
}

pub fn render_factory_parameters(
  ctx: &GenerateContext<'_>,
  externals: &[&ExternalModule],
  has_exports: bool,
) -> String {
  let mut parameters: Vec<String> = if has_exports { vec!["exports".to_string()] } else { vec![] };
  externals.iter().for_each(|external| {
    let canonical_ref = ctx.link_output.symbol_db.canonical_ref_for(external.namespace_ref);
    let symbol_name = ctx.chunk.raw_external_ns_names.get(&canonical_ref).map_or_else(
      || {
        ctx
          .link_output
          .symbol_db
          .canonical_name_for_or_original(external.namespace_ref, &ctx.chunk.canonical_names)
      },
      CompactStr::as_str,
    );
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

      let kind = external_import_kind(ctx, importee, std::iter::empty())?;
      if kind.is_used() {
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
          let raw_name = ctx
            .chunk
            .raw_external_ns_names
            .get(&canonical_ref)
            .map(|name| escape_non_ascii(name, ctx.options.charset.is_ascii()));
          let raw_source = raw_name.as_deref().unwrap_or(&external_module_symbol_name);
          let decl_prefix = if raw_name.is_some() { "let " } else { "" };

          if let Some(node_mode_name) = ctx.chunk.node_mode_external_ns_names.get(&canonical_ref) {
            let node_flags_arg = to_esm_flags_arg(
              true,
              ctx.options.generated_code.symbols
                && interop_modes.contains(ExternalInteropUse::NODE_ESM_NAMESPACE),
            );
            let plain_flags_arg = to_esm_flags_arg(
              false,
              ctx.options.generated_code.symbols
                && interop_modes.contains(ExternalInteropUse::NON_NODE_ESM_NAMESPACE),
            );
            // Mixed-mode: emit two __toESM bindings, tagging only the view(s) actually exposed as
            // a namespace object so a sibling default-only view keeps its untagged receiver shape.
            import_code.push_str("let ");
            import_code.push_str(&escape_non_ascii(node_mode_name, ctx.options.charset.is_ascii()));
            import_code.push_str(" = ");
            import_code.push_str(to_esm_fn_name);
            import_code.push('(');
            import_code.push_str(raw_source);
            import_code.push_str(node_flags_arg);
            import_code.push_str(");\n");

            import_code.push_str(decl_prefix);
            import_code.push_str(&external_module_symbol_name);
            import_code.push_str(" = ");
            import_code.push_str(to_esm_fn_name);
            import_code.push('(');
            import_code.push_str(raw_source);
            import_code.push_str(plain_flags_arg);
            import_code.push_str(");\n");
          } else {
            // Single-mode. Both flags can still be set: deconflicting suppresses the node binding
            // when no ESM-format module in the chunk would read it (`chunk_has_node_esm_reader`).
            // Those readers take this plain binding, so non-Node is the mode that matches them,
            // while either view's namespace observation requires `Symbol.toStringTag` on it.
            let is_node_esm = interop_modes.contains(ExternalInteropUse::NODE_ESM)
              && !interop_modes.contains(ExternalInteropUse::NON_NODE_ESM);
            let needs_to_string_tag = ctx.options.generated_code.symbols
              && interop_modes.intersects(
                ExternalInteropUse::NODE_ESM_NAMESPACE | ExternalInteropUse::NON_NODE_ESM_NAMESPACE,
              );
            let flags_arg = to_esm_flags_arg(is_node_esm, needs_to_string_tag);
            import_code.push_str(decl_prefix);
            import_code.push_str(&external_module_symbol_name);
            import_code.push_str(" = ");
            import_code.push_str(to_esm_fn_name);
            import_code.push('(');
            import_code.push_str(raw_source);
            import_code.push_str(flags_arg);
            import_code.push_str(");\n");
          }
        }
      }
      Some(kind)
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

pub fn render_modules_with_peek_runtime_module_at_first(
  ctx: &GenerateContext<'_>,
  source_joiner: &mut SourceJoiner<'_>,
  module_sources: &mut RenderedModuleSources,
  import_code: String,
) {
  let mut module_sources_peekable = module_sources.iter_mut().peekable();
  match module_sources_peekable.peek() {
    Some(RenderedModuleSource { module_idx, .. })
      if *module_idx == ctx.link_output.runtime.id() =>
    {
      module_sources_peekable.next().expect("Must have module").append_all_to(source_joiner);
    }
    _ => {}
  }

  // An empty import prelude is not a source slot. Appending it would make `SourceJoiner` insert a
  // separator line before the modules.
  if !import_code.is_empty() {
    source_joiner.append_source(import_code);
  }
  render_hoisted_keep_names(ctx, source_joiner);

  // chunk content
  module_sources_peekable.for_each(|module_source| {
    module_source.append_all_to(source_joiner);
  });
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
