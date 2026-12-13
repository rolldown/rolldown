use std::sync::Arc;

use crate::{
  stages::link_stage::LinkStageOutput,
  types::{
    generator::{DeferredWriteStrictCheck, GenerateContext, GenerateOutput},
    linking_metadata::LinkingMetadataVec,
  },
  utils::{
    chunk::generate_rendered_chunk,
    render_ecma_module::{RenderEcmaModuleOutput, render_ecma_module},
  },
};

use anyhow::Result;
use arcstr::ArcStr;
use oxc_str::CompactStr;
use rolldown_common::{
  AddonRenderContext, Chunk, ChunkIdx, EcmaAssetMeta, IndexModules, InstantiatedChunk,
  MemberExprProp, MemberExprRef, MemberExprWriteKind, ModuleId, ModuleIdx, NormalModule,
  OutputFormat, RenderedModule, RollupRenderedChunk, StaticImport, StrictMode,
  SymbolOrMemberExprRef, SymbolRef, SymbolRefDb,
};
use rolldown_error::{BuildDiagnostic, BuildResult};
use rolldown_plugin::HookAddonArgs;
use rolldown_sourcemap::{Source, SourceJoiner, SourceMap};
use rolldown_utils::{concat_string, ecmascript::escape_line_terminators, indexmap::FxIndexSet};
use rustc_hash::{FxHashMap, FxHashSet};

use super::format::utils::{external_import_kind, is_use_strict_directive};
use super::format::{cjs::render_cjs, esm::render_esm, iife::render_iife, umd::render_umd};

pub type RenderedModuleSources = Vec<RenderedModuleSource>;

/// The export names of a module that survive tree shaking, reported on its `RenderedModule`.
fn retained_export_names(link_output: &LinkStageOutput, module_idx: ModuleIdx) -> Vec<CompactStr> {
  link_output.metas[module_idx]
    .resolved_exports
    .iter()
    .filter(|(_, export)| link_output.retained_export_symbols.contains(&export.symbol_ref))
    .map(|(name, _)| name.clone())
    .collect()
}

pub struct RenderedModuleSource {
  pub module_idx: ModuleIdx,
  pub declarations: Vec<Box<dyn Source + Send + Sync>>,
  /// For a root or a member of a deferred group: the sources of its body, which goes in the init
  /// wrapper of the root (`render_esm`). Empty otherwise.
  pub body: Vec<Box<dyn Source + Send + Sync>>,
}

impl RenderedModuleSource {
  pub fn new(
    module_idx: ModuleIdx,
    mut sources: Vec<Box<dyn Source + Send + Sync>>,
    group_split: Option<usize>,
  ) -> Self {
    let body = match group_split {
      Some(split) => sources.split_off(split.min(sources.len())),
      None => Vec::new(),
    };
    Self { module_idx, declarations: sources, body }
  }

  /// Moves all owned sources of this module into `out`, preserving zero-copy `take_sourcemap`.
  pub fn append_all_to(&mut self, out: &mut SourceJoiner<'_>) {
    for source in self.declarations.drain(..) {
      out.append_source_dyn(source);
    }
    for source in self.body.drain(..) {
      out.append_source_dyn(source);
    }
  }

  /// Moves the declaration sources into `out`; returns `true` if at least one source was appended.
  pub fn append_declarations_to(&mut self, out: &mut SourceJoiner<'_>) -> bool {
    let had_any = !self.declarations.is_empty();
    for source in self.declarations.drain(..) {
      out.append_source_dyn(source);
    }
    had_any
  }

  pub fn has_body(&self) -> bool {
    !self.body.is_empty()
  }

  /// Moves the deferred-group body sources into `out`.
  pub fn append_body_to(&mut self, out: &mut SourceJoiner<'_>) {
    for source in self.body.drain(..) {
      out.append_source_dyn(source);
    }
  }
}

struct PendingDeferredWrites {
  diagnostics: Vec<BuildDiagnostic>,
  writes: Vec<(CompactStr, CompactStr)>,
  initially_strict: bool,
}

pub struct ChunkAddons<'a> {
  hashbang: Option<&'a str>,
  directives: Vec<&'a str>,
  banner: Option<String>,
  intro: Option<String>,
  outro: Option<String>,
  footer: Option<String>,
  post_banner: Option<String>,
  post_footer: Option<String>,
  pending_deferred_writes: Option<PendingDeferredWrites>,
}

impl ChunkAddons<'_> {
  fn render_context(&self) -> AddonRenderContext<'_> {
    AddonRenderContext {
      hashbang: self.hashbang,
      banner: self.banner.as_deref(),
      intro: self.intro.as_deref(),
      outro: self.outro.as_deref(),
      footer: self.footer.as_deref(),
      directives: &self.directives,
    }
  }
}

pub struct EcmaGenerator<'a> {
  ctx: GenerateContext<'a>,
  rendered_chunk: Arc<RollupRenderedChunk>,
  static_imports: Vec<StaticImport>,
  rendered_module_sources: RenderedModuleSources,
  carried_sources: Vec<(ChunkIdx, RenderedModuleSources)>,
  warnings: Vec<BuildDiagnostic>,
}

impl<'a> EcmaGenerator<'a> {
  pub fn new(
    mut ctx: GenerateContext<'a>,
    module_renders: Vec<Option<RenderEcmaModuleOutput>>,
  ) -> Self {
    let mut sourcemap_broken_warnings = Vec::new();
    let mut rendered_modules: FxHashMap<ModuleId, RenderedModule> =
      FxHashMap::with_capacity_and_hasher(ctx.chunk.modules.len(), rustc_hash::FxBuildHasher);
    let mut rendered_module_sources: RenderedModuleSources = ctx
      .chunk
      .modules
      .iter()
      .copied()
      .zip(module_renders)
      .filter_map(|(idx, render)| {
        let render = render?;
        let module = &ctx.link_output.module_table[idx];
        let module_id = module.id().clone();
        let exec_order = module.exec_order();
        sourcemap_broken_warnings.extend(render.warnings);
        let rendered_exports = retained_export_names(ctx.link_output, idx);
        rendered_modules
          .insert(module_id, RenderedModule::new(render.code, rendered_exports, exec_order));
        Some(RenderedModuleSource::new(idx, render.sources, render.group_split))
      })
      .collect();
    if !ctx.options.is_strict_execution_order_enabled() && ctx.order_wrap_state.has_order_wrappers()
    {
      rendered_module_sources.sort_by_key(|source| {
        source.module_idx != ctx.link_output.runtime.id()
          && !ctx.order_wrap_state.has_order_wrapper(source.module_idx)
      });
    }

    // The inline common chunk records this file carries were finalized and printed for it; their
    // modules are part of this file like its own.
    let carried_renders = std::mem::take(&mut ctx.carried_renders);
    let carried_sources: Vec<(ChunkIdx, RenderedModuleSources)> = carried_renders
      .into_iter()
      .map(|carried| {
        let sources = ctx.chunk_graph.chunk_table[carried.record]
          .modules
          .iter()
          .zip(carried.modules)
          .map(|(module_idx, codegen_ret)| {
            let module = ctx.link_output.module_table[*module_idx]
              .as_normal()
              .expect("a record holds only normal modules");
            let render = render_ecma_module(module, ctx.options, codegen_ret);
            sourcemap_broken_warnings.extend(render.warnings);
            let rendered_exports = retained_export_names(ctx.link_output, *module_idx);
            rendered_modules.insert(
              module.id.clone(),
              RenderedModule::new(render.code, rendered_exports, module.exec_order),
            );
            RenderedModuleSource::new(module.idx, render.sources, render.group_split)
          })
          .collect();
        (carried.record, sources)
      })
      .collect();

    let chunk = ctx.chunk;
    let indirect = &chunk.import_symbol_from_external_modules;
    let mut emitted: FxIndexSet<_> = chunk.body_external_imports.iter().copied().collect();
    let mut stars: FxIndexSet<_> = chunk.entry_level_external_module_idx.iter().copied().collect();
    stars.retain(|id| ctx.options.format.is_esm() || !indirect.contains(id));
    let emitted_id = |id: ModuleIdx, names: &[(ModuleIdx, rolldown_common::NamedImport)]| {
      let importee = ctx.link_output.module_table[id].as_external().unwrap();
      let kind = external_import_kind(&ctx, importee, names.iter().map(|(_, i)| i.imported_as))?;
      (!matches!(ctx.options.format, OutputFormat::Iife) || kind.is_used()).then_some(id)
    };
    for (id, names) in &chunk.direct_imports_from_external_modules {
      if !ctx.options.format.is_esm() {
        stars.swap_remove(id);
      }
      emitted.extend(emitted_id(*id, names));
    }
    if matches!(ctx.options.format, OutputFormat::Cjs) {
      emitted.extend(indirect.iter().filter_map(|&id| emitted_id(id, &[])));
    }
    emitted.extend(stars);
    emitted.extend(chunk.node_require_import().map(|(id, _)| id));
    let mut static_imports = chunk.static_imports.clone();
    static_imports.retain(|import| match import {
      StaticImport::External(id) => emitted.swap_remove(id),
      StaticImport::Chunk(_) => true,
    });
    emitted.sort_unstable_by_key(|&id| ctx.link_output.module_table[id].exec_order());
    static_imports.extend(emitted.into_iter().map(StaticImport::External));
    let rendered_chunk = Arc::new(generate_rendered_chunk(&ctx, rendered_modules, &static_imports));
    Self {
      ctx,
      rendered_chunk,
      static_imports,
      rendered_module_sources,
      carried_sources,
      warnings: sourcemap_broken_warnings,
    }
  }

  pub(crate) async fn addons(&mut self) -> Result<ChunkAddons<'a>> {
    let ctx = &self.ctx;
    let hashbang = ctx.chunk.user_defined_entry_module(&ctx.link_output.module_table).and_then(
      |normal_module| {
        normal_module
          .ecma_view
          .hashbang_range
          .map(|range| &normal_module.source[range.start as usize..range.end as usize])
      },
    );

    let mut directives: Vec<&str> = ctx
      .chunk
      .user_defined_entry_module(&ctx.link_output.module_table)
      .or_else(|| {
        ctx.options.preserve_modules.then_some({
          let first_idx = *ctx.chunk.modules.first()?;
          ctx.link_output.module_table[first_idx].as_normal()?
        })
      })
      .map(|normal_module| {
        normal_module
          .ecma_view
          .directive_range
          .iter()
          .map(|range| &normal_module.source[range.start as usize..range.end as usize])
          .collect::<_>()
      })
      .unwrap_or_default();

    // Apply output.strict option
    match ctx.options.strict {
      StrictMode::Always => {
        let has_use_strict = directives.iter().any(|d| is_use_strict_directive(d));
        if !has_use_strict {
          directives.insert(0, "\"use strict\"");
        }
      }
      StrictMode::Never => {
        directives.retain(|d| !is_use_strict_directive(d));
      }
      StrictMode::Auto => {}
    }

    let banner = {
      let injection = match ctx.options.banner.as_ref() {
        Some(hook) => hook.call(Arc::clone(&self.rendered_chunk)).await?,
        None => None,
      };
      ctx
        .plugin_driver
        .banner(
          HookAddonArgs { chunk: Arc::clone(&self.rendered_chunk) },
          injection.unwrap_or_default(),
        )
        .await?
    };

    let intro = {
      let injection = match ctx.options.intro.as_ref() {
        Some(hook) => hook.call(Arc::clone(&self.rendered_chunk)).await?,
        None => None,
      };
      ctx
        .plugin_driver
        .intro(
          HookAddonArgs { chunk: Arc::clone(&self.rendered_chunk) },
          injection.unwrap_or_default(),
        )
        .await?
    };

    let outro = {
      let injection = match ctx.options.outro.as_ref() {
        Some(hook) => hook.call(Arc::clone(&self.rendered_chunk)).await?,
        None => None,
      };
      ctx
        .plugin_driver
        .outro(
          HookAddonArgs { chunk: Arc::clone(&self.rendered_chunk) },
          injection.unwrap_or_default(),
        )
        .await?
    };

    let footer = {
      let injection = match ctx.options.footer.as_ref() {
        Some(hook) => hook.call(Arc::clone(&self.rendered_chunk)).await?,
        None => None,
      };
      ctx
        .plugin_driver
        .footer(
          HookAddonArgs { chunk: Arc::clone(&self.rendered_chunk) },
          injection.unwrap_or_default(),
        )
        .await?
    };

    let post_banner = match ctx.options.post_banner.as_ref() {
      Some(hook) => hook.call(Arc::clone(&self.rendered_chunk)).await?,
      None => None,
    }
    .filter(|banner| !banner.is_empty());

    let post_footer = match ctx.options.post_footer.as_ref() {
      Some(hook) => hook.call(Arc::clone(&self.rendered_chunk)).await?,
      None => None,
    }
    .filter(|footer| !footer.is_empty());

    let mut pending_deferred_writes = None;
    // In non-ESM output, a Proxy `set` or `deleteProperty` trap returning `false` throws
    // `TypeError` only in strict mode. Emit `"use strict"` under `output.strict: 'auto'` when
    // every non-runtime module in the chunk is ESM or already strict and no emitted addon adds
    // code; defer reporting `ASSIGN_TO_IMPORT` until after `renderChunk`, minification, and
    // `postBanner`/`postFooter` so the final emitted chunk can be checked for strictness.
    // See internal-docs/import-defer/implementation.md.
    if ctx.options.experimental.is_import_defer_enabled() && !ctx.options.format.is_esm() {
      let writes = collect_chunk_deferred_namespace_writes(ctx);
      if writes.needs_strict {
        let addons_allow_strict = [
          banner.as_deref(),
          intro.as_deref(),
          outro.as_deref(),
          footer.as_deref(),
          post_banner.as_deref(),
          post_footer.as_deref(),
        ]
        .into_iter()
        .all(addon_is_whitespace_or_comments);
        let mut initially_strict = false;
        if addons_allow_strict {
          if directives.iter().any(|d| is_use_strict_directive(d)) {
            initially_strict = true;
          } else if matches!(ctx.options.strict, StrictMode::Auto)
            && chunk_can_emit_use_strict(
              &ctx.link_output.module_table.modules,
              ctx.link_output.runtime.id(),
              ctx.chunk,
            )
          {
            directives.insert(0, "\"use strict\"");
            initially_strict = true;
          }
        } else if banner.is_none()
          && post_banner.is_none()
          && directives.iter().any(|d| is_use_strict_directive(d))
        {
          initially_strict = true;
        }
        if !writes.diagnostics.is_empty() {
          pending_deferred_writes = Some(PendingDeferredWrites {
            diagnostics: writes.diagnostics,
            writes: writes.writes,
            initially_strict,
          });
        }
      }
    }

    // Warn when multiple shebang sources would produce duplicate shebangs in the output.
    // UMD format silently drops the entry hashbang, so it doesn't count as a shebang source.
    let entry_has_shebang = hashbang.is_some() && !matches!(ctx.options.format, OutputFormat::Umd);
    let banner_has_shebang = banner.as_ref().is_some_and(|b| b.starts_with("#!"));
    let post_banner_has_shebang = post_banner.as_ref().is_some_and(|pb| pb.starts_with("#!"));

    if (entry_has_shebang && (banner_has_shebang || post_banner_has_shebang))
      || (banner_has_shebang && post_banner_has_shebang)
    {
      let filename = ctx
        .chunk
        .preliminary_filename
        .as_deref()
        .expect("chunk file name should be generated before rendering")
        .to_string();
      if entry_has_shebang && banner_has_shebang {
        self.warnings.push(
          BuildDiagnostic::duplicate_shebang(filename.clone(), "banner").with_severity_warning(),
        );
      }
      if entry_has_shebang && post_banner_has_shebang {
        self.warnings.push(
          BuildDiagnostic::duplicate_shebang(filename.clone(), "postBanner")
            .with_severity_warning(),
        );
      }
      if banner_has_shebang && post_banner_has_shebang {
        self.warnings.push(
          BuildDiagnostic::duplicate_shebang(filename, "banner and postBanner")
            .with_severity_warning(),
        );
      }
    }

    Ok(ChunkAddons {
      hashbang,
      directives,
      banner,
      intro,
      outro,
      footer,
      post_banner,
      post_footer,
      pending_deferred_writes,
    })
  }

  pub(crate) fn assemble_module(mut self, addons: ChunkAddons<'_>) -> GenerateOutput {
    let (joiner, module_slots) = match self.ctx.options.format {
      OutputFormat::Esm => (
        render_esm(
          &self.ctx,
          addons.render_context(),
          &mut self.rendered_module_sources,
          &mut self.carried_sources,
        ),
        None,
      ),
      OutputFormat::Cjs => {
        let (joiner, slots) =
          render_cjs(&self.ctx, addons.render_context(), &mut self.rendered_module_sources);
        (joiner, Some(slots))
      }
      _ => unreachable!("module assembly requires ESM or CommonJS"),
    };
    let module_slots = addons.pending_deferred_writes.is_some().then_some(module_slots).flatten();
    let (code, map, module_byte_range) = self.join_sources(joiner, module_slots);
    self.finish(code, map, addons, module_byte_range)
  }

  pub(crate) async fn instantiate_wrapped(mut self) -> Result<BuildResult<GenerateOutput>> {
    let addons = self.addons().await?;
    let (code, map, module_byte_range) = {
      let rendered = match self.ctx.options.format {
        OutputFormat::Iife => {
          render_iife(
            &self.ctx,
            addons.render_context(),
            &mut self.rendered_module_sources,
            &mut self.warnings,
          )
          .await
        }
        OutputFormat::Umd => {
          render_umd(
            &self.ctx,
            addons.render_context(),
            &mut self.rendered_module_sources,
            &mut self.warnings,
          )
          .await
        }
        _ => unreachable!("wrapped assembly requires IIFE or UMD"),
      };
      let (joiner, module_slots) = match rendered {
        Ok(rendered) => rendered,
        Err(errors) => return Ok(Err(errors)),
      };
      let module_slots = addons.pending_deferred_writes.is_some().then_some(module_slots);
      self.join_sources(joiner, module_slots)
    };
    Ok(Ok(self.finish(code, map, addons, module_byte_range)))
  }

  fn join_sources(
    &self,
    mut source_joiner: SourceJoiner<'_>,
    module_slots: Option<std::ops::Range<usize>>,
  ) -> (String, Option<SourceMap>, Option<std::ops::Range<usize>>) {
    let ctx = &self.ctx;
    if ctx.options.experimental.is_attach_debug_info_full() && !ctx.chunk.debug_info.is_empty() {
      // Module ids and chunk names can hold line terminators. Escape them, so that each item
      // stays on its own `//!` line.
      let debug_info_str = ctx
        .chunk
        .debug_info
        .iter()
        .map(|info| escape_line_terminators(info.to_string()))
        .collect::<Vec<_>>()
        .join("\n//! ");
      source_joiner.prepend_source(concat_string!("//! ", debug_info_str));
    }

    let module_byte_range =
      module_slots.and_then(|range| source_joiner.inner_source_byte_range(range));
    let (code, map) = source_joiner.join();
    (code, map, module_byte_range)
  }

  fn finish(
    self,
    content: String,
    map: Option<SourceMap>,
    addons: ChunkAddons<'_>,
    module_byte_range: Option<std::ops::Range<usize>>,
  ) -> GenerateOutput {
    let Self {
      ctx,
      rendered_chunk,
      static_imports,
      rendered_module_sources,
      carried_sources,
      warnings,
    } = self;
    let ChunkAddons { post_banner, post_footer, pending_deferred_writes, .. } = addons;
    let deferred_write_check = pending_deferred_writes.map(|pending| DeferredWriteStrictCheck {
      diagnostics: pending.diagnostics,
      writes: pending.writes,
      module_byte_range,
      initially_strict: pending.initially_strict,
      strict_inner_before_minify: false,
      code_modified: false,
    });
    drop(rendered_module_sources);
    drop(carried_sources);
    // Here file path is generated by chunk file name template, it maybe including path segments.
    // So here need to read it's parent directory as file_dir.
    let file_path = ctx.options.cwd.as_path().join(&ctx.options.out_dir).join(
      ctx
        .chunk
        .preliminary_filename
        .as_deref()
        .expect("chunk file name should be generated before rendering")
        .as_str(),
    );
    let file_dir = file_path.parent().expect("chunk file name should have a parent");

    GenerateOutput {
      chunk: InstantiatedChunk {
        originate_from: ctx.chunk_idx,
        content: content.into(),
        map,
        ecma_meta: Box::new(EcmaAssetMeta {
          rendered_chunk,
          debug_id: 0,
          imports: vec![],
          static_imports,
          dynamic_imports: vec![],
          file_dir: file_dir.to_path_buf(),
          sourcemap_filename: None,
          preliminary_filename: ctx
            .chunk
            .preliminary_filename
            .clone()
            .expect("should have preliminary filename"),
        }),
        preliminary_filename: ctx
          .chunk
          .preliminary_filename
          .clone()
          .expect("should have preliminary filename"),
        preliminary_sourcemap_filename: ctx.chunk.preliminary_sourcemap_filename.clone(),
        augment_chunk_hash: None,
        post_banner,
        post_footer,
      },
      warnings,
      deferred_write_check,
    }
  }
}

#[derive(Default)]
struct ChunkDeferredNamespaceWrites {
  needs_strict: bool,
  diagnostics: Vec<BuildDiagnostic>,
  writes: Vec<(CompactStr, CompactStr)>,
}

enum DeferredWriteEffect {
  /// Unconditionally invalid on a module namespace (assignment, or `delete` of a known static ESM
  /// export): emit `"use strict"` if safe, otherwise report `ASSIGN_TO_IMPORT`.
  AlwaysInvalid(BuildDiagnostic),
  /// May fail at runtime depending on runtime exports (`delete` on a CommonJS, external, or
  /// dynamic-export namespace): emit `"use strict"` if safe, otherwise stay on the runtime path.
  NeedsStrictOnly,
}

struct EnclosingStrictScopeFinder {
  target_start: u32,
  target_end: u32,
  found: bool,
}

impl<'a> oxc::ast_visit::VisitJs<'a> for EnclosingStrictScopeFinder {
  fn visit_statement(&mut self, it: &oxc::ast::ast::Statement<'a>) {
    let span = oxc::span::GetSpan::span(it);
    if self.found || span.end < self.target_end || span.start >= self.target_start {
      return;
    }
    oxc::ast_visit::walk_js::walk_statement(self, it);
  }

  fn visit_function_body(&mut self, it: &oxc::ast::ast::FunctionBody<'a>) {
    if self.found || it.span.end < self.target_end || it.span.start >= self.target_start {
      return;
    }
    if it.has_use_strict_directive() {
      self.found = true;
      return;
    }
    oxc::ast_visit::walk_js::walk_function_body(self, it);
  }

  fn visit_class(&mut self, it: &oxc::ast::ast::Class<'a>) {
    if self.found || it.span.end < self.target_end || it.span.start >= self.target_start {
      return;
    }
    self.found = true;
  }
}

fn member_root_ident_ref<'a>(
  expr: &'a oxc::ast::ast::Expression<'a>,
) -> Option<&'a oxc::ast::ast::IdentifierReference<'a>> {
  let mut cur = expr.without_parentheses();
  loop {
    match cur {
      oxc::ast::ast::Expression::Identifier(ident) => return Some(ident),
      oxc::ast::ast::Expression::ChainExpression(chain) => {
        cur = chain.expression.as_member_expression()?.object().without_parentheses();
      }
      _ => {
        cur = cur.as_member_expression()?.object().without_parentheses();
      }
    }
  }
}

fn member_root_ident<'a>(expr: &'a oxc::ast::ast::Expression<'a>) -> Option<&'a str> {
  member_root_ident_ref(expr).map(|ident| ident.name.as_str())
}

struct StrictWriteScopeFinder<'w> {
  writes: &'w [(CompactStr, CompactStr)],
  matched_in_strict: Vec<bool>,
  strict_depth: usize,
  found_in_sloppy: bool,
}

impl StrictWriteScopeFinder<'_> {
  fn check_member_expr(&mut self, member: &oxc::ast::ast::MemberExpression<'_>) {
    if self.found_in_sloppy {
      return;
    }
    let Some(root) = member_root_ident(member.object()) else {
      return;
    };
    match member {
      oxc::ast::ast::MemberExpression::StaticMemberExpression(expr) => {
        self.record_match(root, expr.property.name.as_str());
      }
      oxc::ast::ast::MemberExpression::ComputedMemberExpression(expr) => {
        let static_name = match &expr.expression {
          oxc::ast::ast::Expression::StringLiteral(lit) => Some(lit.value.display().to_string()),
          oxc::ast::ast::Expression::TemplateLiteral(lit) if lit.quasis.len() == 1 => {
            lit.quasis[0].value.cooked.map(|cooked| cooked.display().to_string())
          }
          _ => None,
        };
        match static_name {
          Some(name) => self.record_match(root, name.as_str()),
          // Conservative only when the dynamic key writes to a deferred namespace receiver.
          None => {
            if self.strict_depth == 0
              && self.writes.iter().any(|(expected_root, _)| expected_root.as_str() == root)
            {
              self.found_in_sloppy = true;
            }
          }
        }
      }
      oxc::ast::ast::MemberExpression::PrivateFieldExpression(_) => {}
    }
  }

  fn record_match(&mut self, root: &str, prop_name: &str) {
    for (idx, (expected_root, expected_prop)) in self.writes.iter().enumerate() {
      if expected_root.as_str() == root && expected_prop.as_str() == prop_name {
        if self.strict_depth > 0 {
          self.matched_in_strict[idx] = true;
        } else {
          self.found_in_sloppy = true;
        }
      }
    }
  }

  fn check_assignment_target(&mut self, target: &oxc::ast::ast::AssignmentTarget<'_>) {
    if self.found_in_sloppy {
      return;
    }
    if let Some(member) = target.as_member_expression() {
      self.check_member_expr(member);
      return;
    }
    match target {
      oxc::ast::ast::AssignmentTarget::ArrayAssignmentTarget(arr) => {
        for elem in &arr.elements {
          if let Some(target) = elem.as_assignment_target_maybe_default() {
            self.check_assignment_target_maybe_default(target);
          }
        }
        if let Some(rest) = &arr.rest {
          self.check_assignment_target(&rest.target);
        }
      }
      oxc::ast::ast::AssignmentTarget::ObjectAssignmentTarget(obj) => {
        for prop in &obj.properties {
          if let oxc::ast::ast::AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) = prop
          {
            self.check_assignment_target_maybe_default(&p.binding);
          }
        }
        if let Some(rest) = &obj.rest {
          self.check_assignment_target(&rest.target);
        }
      }
      _ => {}
    }
  }

  fn check_assignment_target_maybe_default(
    &mut self,
    target: &oxc::ast::ast::AssignmentTargetMaybeDefault<'_>,
  ) {
    match target {
      oxc::ast::ast::AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(with_default) => {
        self.check_assignment_target(&with_default.binding);
      }
      _ => {
        if let Some(inner) = target.as_assignment_target() {
          self.check_assignment_target(inner);
        }
      }
    }
  }
}

impl<'a> oxc::ast_visit::VisitJs<'a> for StrictWriteScopeFinder<'_> {
  fn visit_function_body(&mut self, it: &oxc::ast::ast::FunctionBody<'a>) {
    if self.found_in_sloppy {
      return;
    }
    let enters_strict = it.has_use_strict_directive();
    if enters_strict {
      self.strict_depth += 1;
    }
    oxc::ast_visit::walk_js::walk_function_body(self, it);
    if enters_strict {
      self.strict_depth -= 1;
    }
  }

  fn visit_class(&mut self, it: &oxc::ast::ast::Class<'a>) {
    if self.found_in_sloppy {
      return;
    }
    self.strict_depth += 1;
    oxc::ast_visit::walk_js::walk_class(self, it);
    self.strict_depth -= 1;
  }

  fn visit_assignment_expression(&mut self, it: &oxc::ast::ast::AssignmentExpression<'a>) {
    if self.found_in_sloppy {
      return;
    }
    if !it.operator.is_logical() {
      self.check_assignment_target(&it.left);
    }
    if !self.found_in_sloppy {
      oxc::ast_visit::walk_js::walk_assignment_expression(self, it);
    }
  }

  fn visit_update_expression(&mut self, it: &oxc::ast::ast::UpdateExpression<'a>) {
    if self.found_in_sloppy {
      return;
    }
    if let Some(member) = it.argument.as_member_expression() {
      self.check_member_expr(member);
    }
    if !self.found_in_sloppy {
      oxc::ast_visit::walk_js::walk_update_expression(self, it);
    }
  }

  fn visit_unary_expression(&mut self, it: &oxc::ast::ast::UnaryExpression<'a>) {
    if self.found_in_sloppy {
      return;
    }
    if it.operator == oxc::syntax::operator::UnaryOperator::Delete {
      let arg = it.argument.without_parentheses();
      if let oxc::ast::ast::Expression::ChainExpression(chain) = arg
        && let Some(member) = chain.expression.as_member_expression()
      {
        self.check_member_expr(member);
      } else if let Some(member) = arg.as_member_expression() {
        self.check_member_expr(member);
      }
    }
    if !self.found_in_sloppy {
      oxc::ast_visit::walk_js::walk_unary_expression(self, it);
    }
  }
}

/// Checks whether unminified post-`renderChunk` code places its unconditional deferred namespace
/// writes inside an enclosing strict `FunctionBody` or `Class` (which minification and valid
/// `postBanner`/`postFooter` preserve).
pub fn is_unminified_chunk_enclosed_in_strict_scope(
  format: OutputFormat,
  source: &str,
  module_byte_range: Option<std::ops::Range<usize>>,
  writes: &[(CompactStr, CompactStr)],
) -> bool {
  let source_type = format.source_type().with_jsx(true);
  let allocator = oxc::allocator::Allocator::default();
  let ret = oxc::parser::Parser::new(&allocator, source, source_type).parse();
  if !ret.diagnostics.is_empty() {
    return false;
  }

  if let Some(range) = module_byte_range {
    let (Ok(target_start), Ok(target_end)) = (u32::try_from(range.start), u32::try_from(range.end))
    else {
      return false;
    };
    let mut finder = EnclosingStrictScopeFinder { target_start, target_end, found: false };
    oxc::ast_visit::VisitJs::visit_program(&mut finder, &ret.program);
    return finder.found;
  }

  let mut finder = StrictWriteScopeFinder {
    writes,
    matched_in_strict: vec![false; writes.len()],
    strict_depth: 0,
    found_in_sloppy: false,
  };
  oxc::ast_visit::VisitJs::visit_program(&mut finder, &ret.program);
  !finder.found_in_sloppy
    && !finder.matched_in_strict.is_empty()
    && finder.matched_in_strict.iter().all(|&matched| matched)
}

fn is_provably_non_namespace_binding(
  semantic: &oxc::semantic::Semantic<'_>,
  sym_id: oxc::semantic::SymbolId,
) -> bool {
  let scoping = semantic.scoping();
  if scoping.get_resolved_references(sym_id).any(oxc::semantic::Reference::is_write) {
    return false;
  }
  let decl_node = semantic.nodes().get_node(scoping.symbol_declaration(sym_id));
  matches!(
    decl_node.kind(),
    oxc::ast::AstKind::VariableDeclarator(decl)
      if matches!(
        decl.init.as_ref().map(oxc::ast::ast::Expression::without_parentheses),
        Some(
          oxc::ast::ast::Expression::ObjectExpression(_)
            | oxc::ast::ast::Expression::ArrayExpression(_)
            | oxc::ast::ast::Expression::FunctionExpression(_)
            | oxc::ast::ast::Expression::ArrowFunctionExpression(_)
            | oxc::ast::ast::Expression::ClassExpression(_)
            | oxc::ast::ast::Expression::StringLiteral(_)
            | oxc::ast::ast::Expression::NumericLiteral(_)
            | oxc::ast::ast::Expression::BooleanLiteral(_)
            | oxc::ast::ast::Expression::NullLiteral(_)
        )
      )
  )
}

/// Checks whether a transformed chunk (modified by `renderChunk` or minification) still contains
/// any sloppy-scope write or delete targeting a locally bound non-literal receiver on one of the
/// chunk's deferred write property names.
struct SloppyBoundWriteFinder<'s, 'w> {
  semantic: &'s oxc::semantic::Semantic<'s>,
  writes: &'w [(CompactStr, CompactStr)],
  found: bool,
}

impl SloppyBoundWriteFinder<'_, '_> {
  fn check_member_expr(&mut self, member: &oxc::ast::ast::MemberExpression<'_>) {
    if self.found {
      return;
    }
    let Some(ident) = member_root_ident_ref(member.object()) else {
      return;
    };
    let Some(sym_id) = self.semantic.scoping().get_reference(ident.reference_id()).symbol_id()
    else {
      return;
    };
    if is_provably_non_namespace_binding(self.semantic, sym_id) {
      return;
    }
    match member {
      oxc::ast::ast::MemberExpression::StaticMemberExpression(expr) => {
        let name = expr.property.name.as_str();
        if self.writes.iter().any(|(_, prop)| prop.as_str() == name) {
          self.found = true;
        }
      }
      oxc::ast::ast::MemberExpression::ComputedMemberExpression(expr) => {
        let static_name = match &expr.expression {
          oxc::ast::ast::Expression::StringLiteral(lit) => Some(lit.value.display().to_string()),
          oxc::ast::ast::Expression::TemplateLiteral(lit) if lit.quasis.len() == 1 => {
            lit.quasis[0].value.cooked.map(|cooked| cooked.display().to_string())
          }
          _ => None,
        };
        match static_name {
          Some(name) => {
            if self.writes.iter().any(|(_, prop)| prop.as_str() == name.as_str()) {
              self.found = true;
            }
          }
          None => self.found = true,
        }
      }
      oxc::ast::ast::MemberExpression::PrivateFieldExpression(_) => {}
    }
  }

  fn check_assignment_target(&mut self, target: &oxc::ast::ast::AssignmentTarget<'_>) {
    if self.found {
      return;
    }
    if let Some(member) = target.as_member_expression() {
      self.check_member_expr(member);
      return;
    }
    match target {
      oxc::ast::ast::AssignmentTarget::ArrayAssignmentTarget(arr) => {
        for elem in &arr.elements {
          if let Some(target) = elem.as_assignment_target_maybe_default() {
            self.check_assignment_target_maybe_default(target);
          }
        }
        if let Some(rest) = &arr.rest {
          self.check_assignment_target(&rest.target);
        }
      }
      oxc::ast::ast::AssignmentTarget::ObjectAssignmentTarget(obj) => {
        for prop in &obj.properties {
          if let oxc::ast::ast::AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) = prop
          {
            self.check_assignment_target_maybe_default(&p.binding);
          }
        }
        if let Some(rest) = &obj.rest {
          self.check_assignment_target(&rest.target);
        }
      }
      _ => {}
    }
  }

  fn check_assignment_target_maybe_default(
    &mut self,
    target: &oxc::ast::ast::AssignmentTargetMaybeDefault<'_>,
  ) {
    match target {
      oxc::ast::ast::AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(with_default) => {
        self.check_assignment_target(&with_default.binding);
      }
      _ => {
        if let Some(inner) = target.as_assignment_target() {
          self.check_assignment_target(inner);
        }
      }
    }
  }
}

impl<'a> oxc::ast_visit::VisitJs<'a> for SloppyBoundWriteFinder<'_, '_> {
  fn visit_function_body(&mut self, it: &oxc::ast::ast::FunctionBody<'a>) {
    if self.found || it.has_use_strict_directive() {
      return;
    }
    oxc::ast_visit::walk_js::walk_function_body(self, it);
  }

  fn visit_class(&mut self, _it: &oxc::ast::ast::Class<'a>) {}

  fn visit_assignment_expression(&mut self, it: &oxc::ast::ast::AssignmentExpression<'a>) {
    if self.found {
      return;
    }
    if !it.operator.is_logical() {
      self.check_assignment_target(&it.left);
    }
    if !self.found {
      oxc::ast_visit::walk_js::walk_assignment_expression(self, it);
    }
  }

  fn visit_update_expression(&mut self, it: &oxc::ast::ast::UpdateExpression<'a>) {
    if self.found {
      return;
    }
    if let Some(member) = it.argument.as_member_expression() {
      self.check_member_expr(member);
    }
    if !self.found {
      oxc::ast_visit::walk_js::walk_update_expression(self, it);
    }
  }

  fn visit_unary_expression(&mut self, it: &oxc::ast::ast::UnaryExpression<'a>) {
    if self.found {
      return;
    }
    if it.operator == oxc::syntax::operator::UnaryOperator::Delete {
      let arg = it.argument.without_parentheses();
      if let oxc::ast::ast::Expression::ChainExpression(chain) = arg
        && let Some(member) = chain.expression.as_member_expression()
      {
        self.check_member_expr(member);
      } else if let Some(member) = arg.as_member_expression() {
        self.check_member_expr(member);
      }
    }
    if !self.found {
      oxc::ast_visit::walk_js::walk_unary_expression(self, it);
    }
  }
}

/// Checks whether the final emitted chunk (after `renderChunk`, minification, and
/// `postBanner`/`postFooter`) executes its unconditional deferred namespace writes in strict mode.
pub fn is_final_chunk_deferred_writes_strict(
  format: OutputFormat,
  source: &str,
  module_byte_range: Option<std::ops::Range<usize>>,
  strict_inner_before_minify: bool,
  code_modified: bool,
  writes: &[(CompactStr, CompactStr)],
) -> bool {
  let source_type = format.source_type().with_jsx(true);
  let allocator = oxc::allocator::Allocator::default();
  let ret = oxc::parser::Parser::new(&allocator, source, source_type).parse();
  if !ret.diagnostics.is_empty() {
    return false;
  }
  if ret.program.has_use_strict_directive() || strict_inner_before_minify {
    return true;
  }

  if let Some(range) = module_byte_range
    && let (Ok(target_start), Ok(target_end)) =
      (u32::try_from(range.start), u32::try_from(range.end))
  {
    let mut finder = EnclosingStrictScopeFinder { target_start, target_end, found: false };
    oxc::ast_visit::VisitJs::visit_program(&mut finder, &ret.program);
    if finder.found {
      return true;
    }
  }

  if !code_modified {
    return false;
  }

  let semantic =
    oxc::semantic::SemanticBuilder::new().with_build_nodes(true).build(&ret.program).semantic;
  let mut finder = SloppyBoundWriteFinder { semantic: &semantic, writes, found: false };
  oxc::ast_visit::VisitJs::visit_program(&mut finder, &ret.program);
  !finder.found
}

fn addon_is_whitespace_or_comments(addon: Option<&str>) -> bool {
  let Some(mut rest) = addon else {
    return true;
  };
  loop {
    rest = rest.trim_start();
    if rest.is_empty() {
      return true;
    }
    if let Some(after) = rest.strip_prefix("//") {
      rest = after.split_once(['\n', '\r', '\u{2028}', '\u{2029}']).map_or("", |(_, tail)| tail);
    } else if let Some(after) = rest.strip_prefix("/*") {
      let Some((_, tail)) = after.split_once("*/") else {
        return false;
      };
      rest = tail;
    } else {
      return false;
    }
  }
}

fn chunk_can_emit_use_strict(modules: &IndexModules, runtime_id: ModuleIdx, chunk: &Chunk) -> bool {
  chunk.modules.iter().all(|&module_idx| {
    if module_idx == runtime_id {
      return true;
    }
    let Some(module) = modules[module_idx].as_normal() else {
      return true;
    };
    module.exports_kind.is_esm()
      || module.ecma_view.directive_range.iter().any(|range| {
        is_use_strict_directive(&module.source[range.start as usize..range.end as usize])
      })
  })
}

fn is_static_esm_deferred_import(
  metas: &LinkingMetadataVec,
  symbol_db: &SymbolRefDb,
  module: &NormalModule,
  object_ref: SymbolRef,
) -> bool {
  if metas[module.idx].deferred_cjs_namespace_imports.contains_key(&object_ref) {
    return false;
  }
  let canonical = symbol_db.canonical_ref_for(object_ref);
  let owner_meta = &metas[canonical.owner];
  owner_meta.deferred_namespace_ref == Some(canonical) && !owner_meta.has_dynamic_exports
}

fn classify_deferred_namespace_write(
  modules: &IndexModules,
  metas: &LinkingMetadataVec,
  symbol_db: &SymbolRefDb,
  module: &NormalModule,
  member: &MemberExprRef,
) -> Option<DeferredWriteEffect> {
  if member.in_strict_scope {
    return None;
  }
  let write_kind = member.write_target?;
  let prop_count = member.prop_and_span_list.len();
  if prop_count == 0 {
    return None;
  }

  let is_deferred_cjs = |sym: SymbolRef| {
    metas[sym.owner].deferred_cjs_namespaces.values().any(|ns| ns.symbol_ref == sym)
  };
  let make_diag = |prop: &MemberExprProp| {
    BuildDiagnostic::assign_to_import(
      module.id.as_arc_str().clone(),
      module.source.clone(),
      prop.span,
      ArcStr::from(prop.name.as_str()),
      module.named_imports.get(&member.object_ref).map(|import| import.span_imported),
      Some(ArcStr::from(member.object_ref.name(symbol_db))),
    )
  };
  let cjs_target_effect = |prop: &MemberExprProp| match write_kind {
    MemberExprWriteKind::Assign => Some(DeferredWriteEffect::AlwaysInvalid(make_diag(prop))),
    MemberExprWriteKind::ConditionalAssign => Some(DeferredWriteEffect::NeedsStrictOnly),
    MemberExprWriteKind::Delete => {
      (prop.name.as_str() != "then").then_some(DeferredWriteEffect::NeedsStrictOnly)
    }
  };

  if metas[module.idx].deferred_cjs_namespace_imports.contains_key(&member.object_ref) {
    return (prop_count == 1).then(|| cjs_target_effect(&member.prop_and_span_list[0])).flatten();
  }
  let canonical = symbol_db.canonical_ref_for(member.object_ref);
  if is_deferred_cjs(canonical) {
    return (prop_count == 1).then(|| cjs_target_effect(&member.prop_and_span_list[0])).flatten();
  }

  let mut owner_idx = canonical.owner;
  let mut saw_deferred = metas[owner_idx].deferred_namespace_ref == Some(canonical);
  let mut cur_is_deferred = saw_deferred;
  if !saw_deferred
    && modules[owner_idx].as_normal().is_none_or(|m| m.namespace_object_ref != canonical)
  {
    return None;
  }

  for (cursor, prop) in member.prop_and_span_list.iter().enumerate() {
    let meta = &metas[owner_idx];
    if cursor + 1 == prop_count {
      if !saw_deferred {
        return None;
      }
      return match write_kind {
        MemberExprWriteKind::Assign => Some(DeferredWriteEffect::AlwaysInvalid(make_diag(prop))),
        MemberExprWriteKind::ConditionalAssign => Some(DeferredWriteEffect::NeedsStrictOnly),
        MemberExprWriteKind::Delete => {
          if cur_is_deferred && prop.name.as_str() == "then" {
            return None;
          }
          let is_static_esm_export =
            meta.resolved_exports.get(&prop.name).is_some_and(|export| !export.came_from_commonjs)
              && meta.sorted_and_non_ambiguous_resolved_exports.contains_key(&prop.name);
          if is_static_esm_export {
            Some(DeferredWriteEffect::AlwaysInvalid(make_diag(prop)))
          } else if meta.has_dynamic_exports {
            Some(DeferredWriteEffect::NeedsStrictOnly)
          } else {
            None
          }
        }
      };
    }

    // Reading `then` on a deferred namespace always yields `undefined` without evaluating it, so
    // any deeper access (`ns.then.a = 2`, `delete ns.then?.a`) does not reach an exported `then`.
    if cur_is_deferred && prop.name.as_str() == "then" {
      return None;
    }

    let export = meta.resolved_exports.get(&prop.name).filter(|export| {
      !export.came_from_commonjs
        && meta.sorted_and_non_ambiguous_resolved_exports.contains_key(&prop.name)
    })?;
    let next = symbol_db.canonical_ref_for(export.symbol_ref);
    if is_deferred_cjs(next) {
      return (cursor + 2 == prop_count)
        .then(|| cjs_target_effect(&member.prop_and_span_list[cursor + 1]))
        .flatten();
    }
    if metas[next.owner].deferred_namespace_ref == Some(next) {
      saw_deferred = true;
      cur_is_deferred = true;
      owner_idx = next.owner;
    } else if modules[next.owner].as_normal().is_some_and(|m| m.namespace_object_ref == next) {
      cur_is_deferred = false;
      owner_idx = next.owner;
    } else {
      return None;
    }
  }
  None
}

fn collect_chunk_deferred_namespace_writes(
  ctx: &GenerateContext<'_>,
) -> ChunkDeferredNamespaceWrites {
  let link_output = ctx.link_output;
  let chunk = ctx.chunk;
  let modules = &link_output.module_table.modules;
  let metas = &link_output.metas;
  let symbol_db = &link_output.symbol_db;
  let receiver_root = |sym: SymbolRef| -> CompactStr {
    let pattern =
      ctx.finalized_string_pattern_for_symbol_ref(sym, ctx.chunk_idx, &chunk.canonical_names);
    CompactStr::from(pattern.split(['.', '[']).next().unwrap_or(pattern.as_str()))
  };
  let mut result = ChunkDeferredNamespaceWrites::default();
  let mut inspected_write_spans = FxHashSet::default();

  for &module_idx in &chunk.modules {
    let Some(module) = modules[module_idx].as_normal() else {
      continue;
    };
    let meta = &metas[module_idx];
    inspected_write_spans.clear();
    for (stmt_idx, stmt_info) in link_output.stmt_infos[module_idx].iter_enumerated() {
      if !meta.stmt_info_included.has_bit(stmt_idx) {
        continue;
      }
      for reference in &stmt_info.referenced_symbols {
        let SymbolOrMemberExprRef::MemberExpr(member) = reference else {
          continue;
        };
        if member.write_target.is_some()
          && let Some(prop) = member.prop_and_span_list.last()
        {
          inspected_write_spans.insert(prop.span);
          match classify_deferred_namespace_write(modules, metas, symbol_db, module, member) {
            Some(DeferredWriteEffect::AlwaysInvalid(diag)) => {
              result.needs_strict = true;
              result.diagnostics.push(diag);
              let receiver = member
                .represent_symbol_ref(&meta.resolved_member_expr_refs)
                .unwrap_or(member.object_ref);
              result.writes.push((receiver_root(receiver), prop.name.clone()));
            }
            Some(DeferredWriteEffect::NeedsStrictOnly) => {
              result.needs_strict = true;
            }
            None => {}
          }
        }
      }
    }
    // Also cover direct writes whose property name could not be represented as a UTF-8
    // `MemberExprRef` (e.g. lone UTF-16 surrogates like `ns['\ud800'] = 1`).
    if let Some(scan) = module.ecma_view.import_defer_scan.as_deref() {
      for write in &scan.namespace_writes {
        if !write.in_strict_scope
          && meta.stmt_info_included.has_bit(write.stmt_idx)
          && !inspected_write_spans.contains(&write.span)
        {
          match write.write_kind {
            MemberExprWriteKind::Assign => {
              result.needs_strict = true;
              result
                .writes
                .push((receiver_root(write.object_ref), CompactStr::from(write.name.as_str())));
              result.diagnostics.push(BuildDiagnostic::assign_to_import(
                module.id.as_arc_str().clone(),
                module.source.clone(),
                write.span,
                write.name.clone(),
                Some(write.import_decl_span),
                Some(write.imported_name.clone()),
              ));
            }
            MemberExprWriteKind::ConditionalAssign => {
              result.needs_strict = true;
            }
            MemberExprWriteKind::Delete => {
              // Lone surrogates are never valid static ESM export names, so `delete` on a static
              // ESM namespace always returns `true`; only CJS/dynamic targets may need strict
              // mode, and unknown export existence stays on the runtime path.
              if !is_static_esm_deferred_import(metas, symbol_db, module, write.object_ref) {
                result.needs_strict = true;
              }
            }
          }
        }
      }
    }
  }
  result
}
