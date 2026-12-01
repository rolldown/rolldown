use std::sync::Arc;

use crate::{
  stages::link_stage::LinkStageOutput,
  types::generator::{GenerateContext, GenerateOutput},
  utils::{
    chunk::generate_rendered_chunk,
    render_ecma_module::{RenderEcmaModuleOutput, render_ecma_module},
  },
};

use anyhow::Result;
use oxc_str::CompactStr;
use rolldown_common::{
  AddonRenderContext, ChunkIdx, EcmaAssetMeta, InstantiatedChunk, ModuleId, ModuleIdx,
  OutputFormat, RenderedModule, RollupRenderedChunk, StrictMode,
};
use rolldown_error::{BuildDiagnostic, BuildResult};
use rolldown_plugin::HookAddonArgs;
use rolldown_sourcemap::{Source, SourceJoiner, SourceMap};
use rolldown_utils::{concat_string, ecmascript::escape_line_terminators};
use rustc_hash::FxHashMap;

use super::format::utils::is_use_strict_directive;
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
  pub module_id: ModuleId,
  pub exec_order: u32,
  pub sources: Option<Arc<[Box<dyn Source + Send + Sync>]>>,
  /// For a root or a member of a deferred group: the number of sources of its declarations. The
  /// sources after them are its body, which goes in the init wrapper of the root (`render_esm`).
  pub group_split: Option<usize>,
}

impl RenderedModuleSource {
  pub fn new(
    module_idx: ModuleIdx,
    module_id: ModuleId,
    exec_order: u32,
    sources: Option<Arc<[Box<dyn Source + Send + Sync>]>>,
  ) -> Self {
    Self { module_idx, module_id, exec_order, sources, group_split: None }
  }

  /// All sources of the module.
  pub fn all_sources(&self) -> &[Box<dyn Source + Send + Sync>] {
    self.sources.as_deref().unwrap_or_default()
  }

  /// The sources of the declarations of a root or a member of a deferred group, or all sources.
  pub fn sources_of_group_declarations(&self) -> &[Box<dyn Source + Send + Sync>] {
    let sources = self.sources.as_deref().unwrap_or_default();
    &sources[..self.group_split.unwrap_or(sources.len()).min(sources.len())]
  }

  /// The sources of the body of a root or a member of a deferred group, or no sources.
  pub fn sources_of_group_body(&self) -> &[Box<dyn Source + Send + Sync>] {
    let sources = self.sources.as_deref().unwrap_or_default();
    &sources[self.group_split.unwrap_or(sources.len()).min(sources.len())..]
  }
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
    let mut rendered_module_sources: RenderedModuleSources = ctx
      .chunk
      .modules
      .iter()
      .copied()
      .zip(module_renders)
      .filter_map(|(idx, render)| {
        let render = render?;
        let module = &ctx.link_output.module_table[idx];
        sourcemap_broken_warnings.extend(render.warnings);
        Some(RenderedModuleSource {
          module_idx: idx,
          module_id: module.id().clone(),
          exec_order: module.exec_order(),
          sources: render.sources,
          group_split: render.group_split,
        })
      })
      .collect();
    if !ctx.options.is_strict_execution_order_enabled() && ctx.order_wrap_state.has_order_wrappers()
    {
      rendered_module_sources.sort_by_key(|source| {
        source.module_idx != ctx.link_output.runtime.id()
          && !ctx.order_wrap_state.has_order_wrapper(source.module_idx)
      });
    }

    let mut rendered_modules: FxHashMap<ModuleId, RenderedModule> = rendered_module_sources
      .iter()
      .map(|rendered_module_source| {
        let RenderedModuleSource { module_idx, module_id, exec_order, sources, .. } =
          rendered_module_source;
        let rendered_exports = retained_export_names(ctx.link_output, *module_idx);
        (module_id.clone(), RenderedModule::new(sources.clone(), rendered_exports, *exec_order))
      })
      .collect();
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
              RenderedModule::new(render.sources.clone(), rendered_exports, module.exec_order),
            );
            RenderedModuleSource::new(
              module.idx,
              module.id.clone(),
              module.exec_order,
              render.sources,
            )
          })
          .collect();
        (carried.record, sources)
      })
      .collect();

    let rendered_chunk = Arc::new(generate_rendered_chunk(&ctx, rendered_modules));
    Self {
      ctx,
      rendered_chunk,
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
    };

    let post_footer = match ctx.options.post_footer.as_ref() {
      Some(hook) => hook.call(Arc::clone(&self.rendered_chunk)).await?,
      None => None,
    };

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

    Ok(ChunkAddons { hashbang, directives, banner, intro, outro, footer, post_banner, post_footer })
  }

  pub(crate) fn assemble_module(self, addons: ChunkAddons<'_>) -> GenerateOutput {
    let ctx = &self.ctx;
    let joiner = match ctx.options.format {
      OutputFormat::Esm => render_esm(
        ctx,
        addons.render_context(),
        &self.rendered_module_sources,
        &self.carried_sources,
      ),
      OutputFormat::Cjs => render_cjs(ctx, addons.render_context(), &self.rendered_module_sources),
      _ => unreachable!("module assembly requires ESM or CommonJS"),
    };
    let (code, map) = self.join_sources(joiner);
    self.finish(code, map, addons)
  }

  pub(crate) async fn instantiate_wrapped(mut self) -> Result<BuildResult<GenerateOutput>> {
    let addons = self.addons().await?;
    let ctx = &self.ctx;
    let (code, map) = {
      let rendered = match ctx.options.format {
        OutputFormat::Iife => {
          render_iife(
            ctx,
            addons.render_context(),
            &self.rendered_module_sources,
            &mut self.warnings,
          )
          .await
        }
        OutputFormat::Umd => {
          render_umd(
            ctx,
            addons.render_context(),
            &self.rendered_module_sources,
            &mut self.warnings,
          )
          .await
        }
        _ => unreachable!("wrapped assembly requires IIFE or UMD"),
      };
      let joiner = match rendered {
        Ok(joiner) => joiner,
        Err(errors) => return Ok(Err(errors)),
      };
      self.join_sources(joiner)
    };
    Ok(Ok(self.finish(code, map, addons)))
  }

  fn join_sources(&self, mut source_joiner: SourceJoiner<'_>) -> (String, Option<SourceMap>) {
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

    source_joiner.join()
  }

  fn finish(
    self,
    content: String,
    map: Option<SourceMap>,
    addons: ChunkAddons<'_>,
  ) -> GenerateOutput {
    let Self { ctx, mut rendered_chunk, rendered_module_sources, carried_sources, warnings } = self;
    let ChunkAddons { post_banner, post_footer, .. } = addons;
    // Release the generator's references before dropping maps from unshared module metadata.
    drop(rendered_module_sources);
    drop(carried_sources);
    if let Some(chunk) = Arc::get_mut(&mut rendered_chunk) {
      for module in &mut chunk.modules.values {
        if let Some(module) = Arc::get_mut(module) {
          module.drop_sourcemaps();
        }
      }
    }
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
    }
  }
}
