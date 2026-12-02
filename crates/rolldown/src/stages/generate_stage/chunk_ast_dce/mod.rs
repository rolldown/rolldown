//! Chunk-level optimization on an AST assembled from finalized module ASTs and generated glue.
//!
//! Flat chunks optimize before their preliminary render. Wrapped, inline, dev, and complete-text
//! chunks retain a complete program until hooks finish. `minify_chunks` reparses only actual text
//! changed by `renderChunk` or arbitrary executable addons; it never falls back to the original
//! module-printing pipeline. See internal-docs/chunk-ast-minify/implementation.md.

use oxc::{
  allocator::{Allocator, Vec as ArenaVec},
  ast::ast::{Program, Statement},
  minifier::MinifierOptions as OxcMinifierOptions,
  parser::{ParseOptions, Parser},
  span::SourceType,
};
use oxc_str::CompactStr;
use rolldown_common::{
  AddonOutputOption, Chunk, ChunkIdx, MinifyOptions, ModuleIdx, NormalizedBundlerOptions,
  OutputFormat,
};
use rolldown_plugin::SharedPluginDriver;
use rolldown_utils::concat_string;
use rustc_hash::FxHashMap;

use crate::{
  chunk_graph::ChunkGraph,
  ecmascript::{
    format_cjs::{render_cjs_chunk_imports, render_cjs_namespace_markers},
    format_esm::{render_esm_chunk_imports, render_esm_external_star_exports},
  },
  stages::generate_stage::InlineCommonChunksState,
  types::generator::GenerateContext,
  utils::chunk::render_chunk_exports::{render_chunk_exports, render_wrapped_entry_chunk},
};

#[cfg(feature = "testing")]
mod coverage;
mod global;
mod owned;

#[cfg(feature = "testing")]
pub(super) use coverage::record as record_coverage;

macro_rules! reject {
  ($condition:expr, $options:expr, $stage:literal, $reason:literal, $chunk:expr, $result:expr) => {
    if $condition {
      #[cfg(feature = "testing")]
      coverage::record($options, $stage, $reason, $chunk);
      return $result;
    }
  };
}

pub use global::final_chunk_map;
pub use owned::PendingChunk;
pub(super) use owned::{ChunkAst, PrintedChunk};

#[derive(Clone, Copy)]
pub(super) enum FinalTextSource {
  Hook,
  Addon,
}

impl FinalTextSource {
  #[cfg(feature = "testing")]
  pub(super) fn coverage_reason(self) -> &'static str {
    match self {
      Self::Hook => "hook_text",
      Self::Addon => "addon_text",
    }
  }
}

/// Retain finalized inline copies for the direct AST input path.
/// Builds with inline common chunks take the text route (`ast_route_allowed`), so carried copies
/// are never retained.
pub(super) fn retain_inline_asts(
  _options: &NormalizedBundlerOptions,
  _plugin_driver: &SharedPluginDriver,
) -> bool {
  false
}

pub fn complete_program(
  options: &NormalizedBundlerOptions,
  plugin_driver: &SharedPluginDriver,
) -> bool {
  options.intro.is_some()
    || options.outro.is_some()
    || !addon_is_comment_only(options.banner.as_ref())
    || !addon_is_comment_only(options.footer.as_ref())
    || !plugin_driver.order_by_intro_meta.is_empty()
    || !plugin_driver.order_by_outro_meta.is_empty()
    || !plugin_driver.order_by_banner_meta.is_empty()
    || !plugin_driver.order_by_footer_meta.is_empty()
}

pub(super) fn defer_for_render_hooks(ctx: &GenerateContext<'_>) -> bool {
  complete_program(ctx.options, ctx.plugin_driver)
    || user_render_chunk_plugins(ctx.plugin_driver) != 0
    || ctx.chunk.modules.iter().any(|idx| {
      ctx.link_output.module_table[*idx]
        .as_normal()
        .is_some_and(|module| has_emitted_file_placeholder(&module.source))
    })
    || has_emitted_file_placeholder(&render_cjs_or_esm_imports(ctx))
    || render_esm_external_star_exports(ctx).as_deref().is_some_and(has_emitted_file_placeholder)
    || render_wrapped_entry_chunk(
      ctx,
      matches!(ctx.options.format, OutputFormat::Cjs).then_some(&ctx.chunk.output_exports),
    )
    .as_deref()
    .is_some_and(has_emitted_file_placeholder)
    || render_chunk_exports(
      ctx,
      matches!(ctx.options.format, OutputFormat::Cjs).then_some(&ctx.chunk.output_exports),
    )
    .as_deref()
    .is_some_and(has_emitted_file_placeholder)
}

fn render_cjs_or_esm_imports(ctx: &GenerateContext<'_>) -> String {
  if matches!(ctx.options.format, OutputFormat::Cjs) {
    render_cjs_chunk_imports(ctx)
  } else {
    render_esm_chunk_imports(ctx).unwrap_or_default()
  }
}

/// The generated head/tail of an optimized chunk.
#[derive(Debug, Default)]
pub struct ChunkAstDceOutput {
  /// Replaces `render_esm_chunk_imports`.
  pub imports: Option<String>,
  /// Replaces `render_wrapped_entry_chunk` + `render_chunk_exports`.
  pub exports: Option<String>,
  /// `global` mode: maps of `imports`/`exports`, which can hold code moved out of modules.
  pub imports_map: Option<rolldown_sourcemap::SourceMap>,
  pub exports_map: Option<rolldown_sourcemap::SourceMap>,
  /// `global` mode: the chunk's shared source space; modules are printed against it. Released
  /// once they are printed (`PreparedChunk::into_printed`).
  pub space: Option<std::sync::Arc<global::ChunkSourceSpace>>,
  /// `global` mode: module maps may name other modules of the chunk as sources.
  pub global: bool,
  pub property_mangle_cache: Option<oxc::minifier::ManglePropertyCache>,
}

/// The chunk's generated import and export text, as `render_esm` would emit it.
pub struct GeneratedText<'a> {
  /// Statements before runtime initialization, such as CJS namespace markers.
  pub prefix: Option<&'a str>,
  pub imports: Option<&'a str>,
  pub exports: Option<&'a str>,
  /// CJS requires run after the runtime helper module, before user modules.
  pub imports_after_runtime: bool,
}

/// Returns the optimizer options unless this build explicitly disables minification.
pub fn build_minify_options(options: &NormalizedBundlerOptions) -> Option<&OxcMinifierOptions> {
  let minify_options = match &options.minify {
    MinifyOptions::DeadCodeEliminationOnly(minify_options) => minify_options,
    MinifyOptions::Enabled(minify) => &minify.options,
    MinifyOptions::Disabled => {
      #[cfg(feature = "testing")]
      coverage::record(options, "build", "minify_disabled", None);
      return None;
    }
  };
  #[cfg(feature = "testing")]
  coverage::record(options, "build", "eligible", None);
  Some(minify_options)
}

fn addon_is_comment_only(addon: Option<&AddonOutputOption>) -> bool {
  match addon {
    None | Some(AddonOutputOption::String(None)) => true,
    Some(AddonOutputOption::String(Some(text))) => {
      let allocator = Allocator::default();
      let ret = Parser::new(&allocator, text, SourceType::mjs()).parse();
      !ret.fatal_error
        && ret.diagnostics.is_empty()
        && ret.program.body.is_empty()
        && ret.program.directives.is_empty()
        && ret.program.hashbang.is_none()
    }
    Some(AddonOutputOption::Fn(_)) => false,
  }
}

/// `renderChunk` plugins other than the builtin asset/copy plugins (chunks with emitted-file
/// placeholders are excluded by `chunk_eligible`) and the test harness's region-marker plugin,
/// which only rewrites comment lines. Concrete identity prevents custom plugins from bypassing
/// the gate by using one of their names.
fn user_render_chunk_plugins(plugin_driver: &SharedPluginDriver) -> usize {
  plugin_driver
    .order_by_render_chunk_meta
    .iter()
    .filter(|idx| !render_chunk_plugin_is_safe(&plugin_driver.plugins()[**idx]))
    .count()
}

fn render_chunk_plugin_is_safe(plugin: &rolldown_plugin::Pluginable) -> bool {
  if plugin.is::<rolldown_plugin_asset_module::AssetModulePlugin>()
    || plugin.is::<rolldown_plugin_copy_module::CopyModulePlugin>()
  {
    return true;
  }
  #[cfg(feature = "testing")]
  if plugin.is::<rolldown_plugin_utils::hidden_module_markers::HiddenModuleMarkersPlugin>() {
    return true;
  }
  false
}

/// How the code fragments of a chunk printed from its module ASTs (imports, module segments,
/// exports) are joined, so the chunk reads like one printed program, as when main minified the
/// joined chunk text: without whitespace, a fragment continues the previous line; otherwise each
/// fragment starts on a new line, without a blank line between.
/// See internal-docs/chunk-ast-minify/implementation.md.
pub fn code_separator(options: &NormalizedBundlerOptions) -> rolldown_sourcemap::Separator {
  if matches!(&options.minify, MinifyOptions::Enabled(minify) if minify.remove_whitespace) {
    rolldown_sourcemap::Separator::None
  } else {
    rolldown_sourcemap::Separator::LineBreak
  }
}

/// Declaration chunks have no executable program to retain.
/// Whether the chunk holds generated glue that only the text renderers build. Such a chunk is
/// rendered as text and its actual text enters the shared optimizer after the render hooks, like
/// addon text (`FinalTextSource::Addon`):
/// - deferred groups (`import defer`, `group_deferred_modules`),
/// - hoisted `keepNames` calls (`render_hoisted_keep_names`),
/// - the `createRequire` factory of `node_require_import`,
/// - the lazy host init call (`render_lazy_host_init_call`),
/// - async consumer layers (`render_async_consumers`).
pub fn needs_text_route(ctx: &GenerateContext<'_>) -> bool {
  text_route_before_finalize(ctx.chunk_graph, ctx.chunk_idx)
    || text_route_after_finalize(ctx.chunk, ctx.hoisted_keep_names)
}

/// The text-route glue that is known before the modules are finalized.
fn text_route_before_finalize(chunk_graph: &ChunkGraph, chunk_idx: ChunkIdx) -> bool {
  !chunk_graph.chunk_table[chunk_idx].module_groups.is_empty()
    || chunk_graph.lazy_host_inits.host_by_init_chunk.contains_key(&chunk_idx)
    || chunk_graph.async_consumer_layers.contains_key(&chunk_idx)
}

/// The text-route glue that the finalizers decide: hoisted `keepNames` calls, and the
/// `createRequire` factory, whose module a finalizer resolves on first use.
pub fn text_route_after_finalize(
  chunk: &Chunk,
  hoisted_keep_names: &FxHashMap<ModuleIdx, Vec<(CompactStr, CompactStr)>>,
) -> bool {
  (!hoisted_keep_names.is_empty()
    && chunk.modules.iter().any(|idx| hoisted_keep_names.contains_key(idx)))
    || chunk.node_require_import().is_some()
}

/// Whether the build lets any chunk take the AST route. Only where it measured no slower and no
/// larger than main's text route: ESM or CJS output outside dev mode and inline common chunks,
/// minification on, and no `renderChunk` hook or addon that needs the unminified render. With a
/// hook, retaining ASTs across it cost time and memory; IIFE/UMD wrappers, dev graphs and inline
/// carriers held more memory. Every other build takes main's text route: modules are printed at
/// finalization and each chunk is optimized from its rendered text after the hooks.
/// See internal-docs/chunk-ast-minify/implementation.md ("Routing").
pub fn ast_route_allowed(
  options: &NormalizedBundlerOptions,
  plugin_driver: &SharedPluginDriver,
  inline_state: &InlineCommonChunksState,
) -> bool {
  !matches!(options.minify, MinifyOptions::Disabled)
    && matches!(options.format, OutputFormat::Esm | OutputFormat::Cjs)
    && !options.is_dev_mode_enabled()
    && !inline_state.has_records()
    && !complete_program(options, plugin_driver)
    && user_render_chunk_plugins(plugin_driver) == 0
}

/// Whether `finalize_modules` keeps a chunk's finalized module ASTs for the chunk AST
/// minifier instead of printing them, as far as it is known before finalization. A chunk that
/// `text_route_after_finalize` then rejects is printed once its modules are finalized.
/// See internal-docs/chunk-ast-minify/implementation.md ("Module printing").
pub fn may_retain_chunk_asts(
  chunk_graph: &ChunkGraph,
  inline_state: &InlineCommonChunksState,
  module_table: &rolldown_common::ModuleTable,
  chunk_idx: ChunkIdx,
) -> bool {
  if chunk_graph.post_chunk_optimization_operations.contains_key(&chunk_idx)
    || inline_state.is_record(chunk_idx)
  {
    return false;
  }
  let chunk = &chunk_graph.chunk_table[chunk_idx];
  let filename =
    chunk.preliminary_filename.as_deref().map(arcstr::ArcStr::as_str).unwrap_or_default();
  if is_declaration_file(filename) || text_route_before_finalize(chunk_graph, chunk_idx) {
    return false;
  }
  // A builtin asset/copy hook rewrites placeholders in the rendered text.
  !chunk
    .modules
    .iter()
    .filter_map(|idx| module_table[*idx].as_normal())
    .any(|module| has_emitted_file_placeholder(&module.source))
}

/// Copies a finalized module AST that the chunk AST minifier retains into a fresh arena and frees
/// the original, unless the original is already dense. A finalized module's arena holds about
/// twice what the program reaches: bump-chunk growth slack, and nodes that tree shaking and the
/// transforms dropped. Main frees each arena once the module is printed; keeping it would make
/// every retained chunk hold that surplus until it is optimized. A dense arena is kept as is: its
/// slack absorbs the vectors the optimizer grows in place, which in an exactly sized copy would
/// add a chunk as large as the whole arena. A copy that is still sparse (dead nodes count toward
/// `used_bytes`) is copied once more into its used size plus 1/16 for that growth.
/// See internal-docs/chunk-ast-minify/implementation.md ("Memory").
pub fn compact(ast: rolldown_ecmascript::EcmaAst) -> rolldown_ecmascript::EcmaAst {
  let dense = |allocator: &Allocator| allocator.used_bytes() * 8 >= allocator.capacity() * 7;
  if dense(&ast.program.borrow_owner().allocator) {
    return ast;
  }
  let first = ast.clone_with_another_arena();
  drop(ast);
  let allocator = &first.program.borrow_owner().allocator;
  if dense(allocator) {
    return first;
  }
  let used = allocator.used_bytes();
  first.clone_with_arena(Allocator::with_capacity(used + used / 16))
}

fn is_declaration_file(filename: &str) -> bool {
  filename.ends_with(".d.ts") || filename.ends_with(".d.cts") || filename.ends_with(".d.mts")
}

pub fn chunk_eligible(ctx: &GenerateContext<'_>) -> bool {
  let filename =
    ctx.chunk.preliminary_filename.as_deref().map(arcstr::ArcStr::as_str).unwrap_or_default();
  reject!(
    is_declaration_file(filename),
    ctx.options,
    "chunk",
    "declaration",
    Some(filename),
    false
  );
  reject!(needs_text_route(ctx), ctx.options, "chunk", "text_route", Some(filename), false);
  #[cfg(feature = "testing")]
  coverage::record(ctx.options, "chunk", "eligible", Some(filename));
  true
}

fn has_emitted_file_placeholder(text: &str) -> bool {
  text.contains("__ROLLDOWN_ASSET__#") || text.contains("__ROLLDOWN_COPY_MODULE__#")
}

/// Prepares roots exclusively owned by `ChunkAst`. Its intact donor cells and stable scratch
/// arena outlive all roots, including unwinding. No mixed program is put back into `EcmaAst`.
fn generated_text<'a>(ctx: &GenerateContext<'_>, allocator: &'a Allocator) -> GeneratedText<'a> {
  let is_cjs = matches!(ctx.options.format, OutputFormat::Cjs);
  let imports = if is_cjs {
    Some(render_cjs_chunk_imports(ctx))
  } else {
    match (render_esm_chunk_imports(ctx), render_esm_external_star_exports(ctx)) {
      (None, None) => None,
      (imports, stars) => {
        Some(concat_string!(imports.unwrap_or_default(), stars.unwrap_or_default()))
      }
    }
  }
  .map(|code| allocator.alloc_str(&code) as &str);
  let export_mode = is_cjs.then_some(&ctx.chunk.output_exports);
  let exports =
    match (render_wrapped_entry_chunk(ctx, export_mode), render_chunk_exports(ctx, export_mode)) {
      (None, None) => None,
      (entry, exports) => Some(
        allocator.alloc_str(&concat_string!(entry.unwrap_or_default(), exports.unwrap_or_default()))
          as &str,
      ),
    };
  GeneratedText {
    prefix: if is_cjs { render_cjs_namespace_markers(ctx) } else { None },
    imports,
    exports,
    imports_after_runtime: is_cjs,
  }
}

fn dce_chunk(
  ctx: &GenerateContext<'_>,
  allocator: &Allocator,
  asts: &mut [owned::ChunkProgram],
  assembled: &mut Option<owned::ChunkProgram>,
  source_text: &mut Option<std::sync::Arc<str>>,
  minify_options: &OxcMinifierOptions,
) -> rolldown_error::BuildResult<ChunkAstDceOutput> {
  #[cfg(feature = "testing")]
  coverage::record(
    ctx.options,
    "execute",
    "global",
    ctx.chunk.preliminary_filename.as_deref().map(arcstr::ArcStr::as_str),
  );
  let generated = generated_text(ctx, allocator);
  let modules: Vec<_> = ctx
    .chunk
    .modules
    .iter()
    .filter_map(|idx| ctx.link_output.module_table[*idx].as_normal())
    .collect();
  let (program, layout) =
    global::assemble_chunk(ctx, allocator, asts, &modules, &generated, source_text)?;
  // SAFETY: the complete program is private to ChunkAst, whose stable donors, scratch allocator
  // and source text outlive both assembled and split roots, including unwinding.
  *assembled = Some(owned::ChunkProgram(unsafe {
    std::mem::transmute::<Program<'_>, Program<'static>>(program)
  }));
  let output = global::optimize_chunk(
    &global::OptimizeContext {
      options: ctx.options,
      module_table: &ctx.link_output.module_table,
      #[cfg(feature = "testing")]
      filename: ctx.chunk.preliminary_filename.as_deref().map(arcstr::ArcStr::as_str),
    },
    allocator,
    asts,
    // SAFETY: shorten the private root's erased lifetime to the stable scratch borrow.
    // The optimizer cannot return AST references; ChunkAst retains every backing owner.
    unsafe {
      std::mem::transmute::<&mut Program<'static>, &mut Program<'_>>(
        &mut assembled.as_mut().expect("assembled chunk program").0,
      )
    },
    layout,
    minify_options,
  );
  *assembled = None;
  Ok(output)
}

pub(super) fn parse_generated<'a>(
  allocator: &'a Allocator,
  text: &'a str,
  source_type: SourceType,
  filename: &str,
  body: &mut ArenaVec<'a, Statement<'a>>,
) -> rolldown_error::BuildResult<()> {
  let ret = Parser::new(allocator, text, source_type)
    .with_options(ParseOptions { preserve_parens: false, ..ParseOptions::default() })
    .parse();
  if ret.fatal_error || !ret.diagnostics.is_empty() {
    return Err(
      rolldown_error::BuildDiagnostic::from_oxc_diagnostics(
        ret.diagnostics,
        &arcstr::ArcStr::from(text),
        filename,
        rolldown_error::Severity::Error,
        rolldown_error::EventKind::ParseError,
      )
      .into(),
    );
  }
  body.extend(ret.program.body);
  Ok(())
}

#[cfg(test)]
mod tests {
  use rolldown_plugin::Plugin;

  use super::{Allocator, ArenaVec, SourceType, parse_generated, render_chunk_plugin_is_safe};

  #[test]
  fn invalid_generated_text_returns_parse_diagnostic() {
    let allocator = &Allocator::default();
    let mut body = ArenaVec::new_in(&allocator);
    let errors =
      parse_generated(allocator, "const = ;", SourceType::mjs(), "generated.cjs", &mut body)
        .expect_err("invalid generated text must return diagnostics");
    assert!(
      errors.iter().all(|error| matches!(error.kind(), rolldown_error::EventKind::ParseError))
    );
  }

  #[test]
  fn builtin_render_chunk_plugins_are_safe_by_concrete_identity() {
    let module_types = rustc_hash::FxHashMap::default();
    let asset =
      Plugin::new_shared(rolldown_plugin_asset_module::AssetModulePlugin::new(&module_types));
    let copy =
      Plugin::new_shared(rolldown_plugin_copy_module::CopyModulePlugin::new(&module_types));
    assert!(render_chunk_plugin_is_safe(&asset));
    assert!(render_chunk_plugin_is_safe(&copy));
  }

  #[cfg(feature = "testing")]
  #[test]
  fn harness_render_chunk_plugin_is_safe_by_concrete_identity() {
    let marker =
      Plugin::new_shared(rolldown_plugin_utils::hidden_module_markers::HiddenModuleMarkersPlugin {
        hide_runtime_module: true,
      });
    assert!(render_chunk_plugin_is_safe(&marker));
  }
}
