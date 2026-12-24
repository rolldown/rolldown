use std::sync::Arc;

use super::skipped_by_hook_filter;
use crate::types::hook_close_bundle_args::HookCloseBundleArgs;
use crate::types::hook_render_error::HookRenderErrorArgs;
use crate::{HookAddonArgs, HookResolveFileUrlArgs, HookResolveFileUrlOutput, PluginDriver};
use crate::{
  HookAugmentChunkHashReturn, HookFilterArgs, HookNoopReturn, HookRenderBundleArgs,
  HookRenderChunkArgs, HookTransformOutputMap, RenderBundleChunk,
};
use anyhow::{Context, Ok, Result};
use oxc_index::IndexVec;
use rolldown_common::{
  ChunkSourceType, ChunkTable, InsChunkIdx, ModuleTable, Output, RenderedChunk,
  SharedNormalizedBundlerOptions,
};
use rolldown_devtools::{action, trace_action, trace_action_enabled};
use rolldown_error::{BuildDiagnostic, CausedPlugin};
use rolldown_sourcemap::SourceMap;
use tracing::Instrument;

pub struct RenderChunkResult {
  #[expect(clippy::rc_buffer, reason = "Share the code with unread renderBundle getters")]
  pub code: Arc<String>,
  pub source_type: ChunkSourceType,
  pub sourcemaps: Vec<SourceMap>,
  pub warnings: Vec<BuildDiagnostic>,
}

impl PluginDriver {
  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::render_start",
    skip_all
  )]
  pub async fn render_start(&self, opts: &SharedNormalizedBundlerOptions) -> HookNoopReturn {
    for (_, plugin, ctx) in self.iter_plugin_with_context_by_order(&self.order_by_render_start_meta)
    {
      let result =
        plugin.call_render_start(ctx, &crate::HookRenderStartArgs { options: opts }).await;
      result.with_context(|| CausedPlugin::new(plugin.call_name()))?;
    }
    Ok(())
  }

  /// Resolves `import.meta.ROLLDOWN_FILE_URL_<referenceId>` via the `resolveFileUrl`
  /// hook. The first plugin returning a non-null string wins.
  ///
  /// The returned code is not parsed here. It is parsed exactly once, later, into the
  /// arena of the module that references the file. The winning plugin's name travels
  /// with the code so that a parse failure there can still be attributed to it.
  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::resolve_file_url",
    skip_all
  )]
  pub async fn resolve_file_url(
    &self,
    args: &HookResolveFileUrlArgs<'_>,
  ) -> Result<Option<HookResolveFileUrlOutput>> {
    for (_, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_resolve_file_url_meta)
    {
      let result = plugin.call_resolve_file_url(ctx, args).await;
      if let Some(code) = result.with_context(|| CausedPlugin::new(plugin.call_name()))? {
        return Ok(Some(HookResolveFileUrlOutput { code, plugin_name: plugin.call_name() }));
      }
    }
    Ok(None)
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::banner",
    skip_all
  )]
  pub async fn banner(&self, args: HookAddonArgs, mut banner: String) -> Result<Option<String>> {
    for (_, plugin, ctx) in self.iter_plugin_with_context_by_order(&self.order_by_banner_meta) {
      let result = plugin.call_banner(ctx, &args).await;
      if let Some(r) = result.with_context(|| CausedPlugin::new(plugin.call_name()))? {
        if !banner.is_empty() {
          banner.push('\n');
        }
        banner.push_str(r.as_str());
      }
    }
    if banner.is_empty() {
      return Ok(None);
    }
    Ok(Some(banner))
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::footer",
    skip_all
  )]
  pub async fn footer(&self, args: HookAddonArgs, mut footer: String) -> Result<Option<String>> {
    for (_, plugin, ctx) in self.iter_plugin_with_context_by_order(&self.order_by_footer_meta) {
      let result = plugin.call_footer(ctx, &args).await;
      if let Some(r) = result.with_context(|| CausedPlugin::new(plugin.call_name()))? {
        if !footer.is_empty() {
          footer.push('\n');
        }
        footer.push_str(r.as_str());
      }
    }
    if footer.is_empty() {
      return Ok(None);
    }
    Ok(Some(footer))
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::intro",
    skip_all
  )]
  pub async fn intro(&self, args: HookAddonArgs, mut intro: String) -> Result<Option<String>> {
    for (_, plugin, ctx) in self.iter_plugin_with_context_by_order(&self.order_by_intro_meta) {
      let result = plugin.call_intro(ctx, &args).await;
      if let Some(r) = result.with_context(|| CausedPlugin::new(plugin.call_name()))? {
        if !intro.is_empty() {
          intro.push('\n');
        }
        intro.push_str(r.as_str());
      }
    }
    if intro.is_empty() {
      return Ok(None);
    }
    Ok(Some(intro))
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::outro",
    skip_all
  )]
  pub async fn outro(&self, args: HookAddonArgs, mut outro: String) -> Result<Option<String>> {
    for (_, plugin, ctx) in self.iter_plugin_with_context_by_order(&self.order_by_outro_meta) {
      let result = plugin.call_outro(ctx, &args).await;
      if let Some(r) = result.with_context(|| CausedPlugin::new(plugin.call_name()))? {
        if !outro.is_empty() {
          outro.push('\n');
        }
        outro.push_str(r.as_str());
      }
    }
    if outro.is_empty() {
      return Ok(None);
    }
    Ok(Some(outro))
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::render_chunk",
    skip_all
  )]
  pub async fn render_chunk(&self, mut args: HookRenderChunkArgs<'_>) -> Result<RenderChunkResult> {
    let mut sourcemap_chain = vec![];
    let mut warnings = vec![];
    let sourcemap_enabled = args.options.is_sourcemap_enabled();
    for (plugin_idx, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_render_chunk_meta)
    {
      if skipped_by_hook_filter(plugin, ctx, HookFilterArgs::RenderChunk(&args)) {
        continue;
      }
      async {
        if trace_action_enabled!() {
          trace_action!(action::HookRenderChunkStart {
            action: "HookRenderChunkStart",
            chunk_id: args.chunk_idx.raw(),
            plugin_name: plugin.call_name().to_string(),
            plugin_id: plugin_idx.raw(),
            call_id: "${call_id}",
            content: args.code.as_str().to_string(),
          });
        }
        let result = plugin.call_render_chunk(ctx, &args).await;
        if let Some(r) = result.with_context(|| CausedPlugin::new(plugin.call_name()))? {
          if matches!(r.map, HookTransformOutputMap::Omitted) && sourcemap_enabled {
            warnings.push(
              BuildDiagnostic::sourcemap_broken(plugin.call_name().to_string(), None)
                .with_severity_warning(),
            );
          }
          args.code = Arc::new(r.code);
          if let Some(source_type) = r.source_type {
            args.chunk.source_type = source_type;
          }
          if sourcemap_enabled && let Some(map) = r.map.into_sourcemap() {
            sourcemap_chain.push(map);
          }
          if trace_action_enabled!() {
            trace_action!(action::HookRenderChunkEnd {
              action: "HookRenderChunkEnd",
              chunk_id: args.chunk_idx.raw(),
              plugin_name: plugin.call_name().to_string(),
              plugin_id: plugin_idx.raw(),
              call_id: "${call_id}",
              content: Some(args.code.as_str().to_string()),
            });
          }
        } else if trace_action_enabled!() {
          trace_action!(action::HookRenderChunkEnd {
            action: "HookRenderChunkEnd",
            chunk_id: args.chunk_idx.raw(),
            plugin_name: plugin.call_name().to_string(),
            plugin_id: plugin_idx.raw(),
            call_id: "${call_id}",
            content: None,
          });
        }

        Ok(())
      }
      .instrument(tracing::trace_span!(
        "HookRenderChunk",
        CONTEXT_call_id = rolldown_utils::uuid::uuid_v4()
      ))
      .await?;
    }
    Ok(RenderChunkResult {
      code: args.code,
      source_type: args.chunk.source_type,
      sourcemaps: sourcemap_chain,
      warnings,
    })
  }

  pub fn has_render_bundle_hooks(&self) -> bool {
    !self.order_by_render_bundle_meta.is_empty()
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::render_bundle",
    skip_all
  )]
  pub async fn render_bundle(
    &self,
    options: &SharedNormalizedBundlerOptions,
    chunk_table: &ChunkTable,
    module_table: &ModuleTable,
    chunks: &mut IndexVec<InsChunkIdx, RenderBundleChunk>,
  ) -> Result<Vec<BuildDiagnostic>> {
    let mut warnings = vec![];
    let sourcemap_enabled = options.is_sourcemap_enabled();
    for (_, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_render_bundle_meta)
    {
      let args = HookRenderBundleArgs { options, chunk_table, module_table, chunks };
      let result = plugin.call_render_bundle(ctx, args).await;
      let Some(edits) = result.with_context(|| CausedPlugin::new(plugin.call_name()))? else {
        continue;
      };
      for (index, edit) in edits {
        let chunk = chunks
          .get_mut(index)
          .with_context(|| {
            format!("renderBundle returned an edit for an unknown chunk index: {index:?}")
          })
          .with_context(|| CausedPlugin::new(plugin.call_name()))?;
        if matches!(edit.map, HookTransformOutputMap::Omitted) && sourcemap_enabled {
          warnings.push(
            BuildDiagnostic::sourcemap_broken(plugin.call_name().to_string(), None)
              .with_severity_warning(),
          );
        }
        chunk.code = Arc::new(edit.code);
        if let Some(source_type) = edit.source_type {
          chunk.chunk.source_type = source_type;
        }
        if sourcemap_enabled && let Some(map) = edit.map.into_sourcemap() {
          chunk.sourcemaps.push(map);
        }
      }
    }
    Ok(warnings)
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::augment_chunk_hash",
    skip_all
  )]
  pub async fn augment_chunk_hash(&self, chunk: RenderedChunk) -> HookAugmentChunkHashReturn {
    let mut hash = None;
    for (_, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_augment_chunk_hash_meta)
    {
      let result = plugin.call_augment_chunk_hash(ctx, chunk.clone()).await;
      if let Some(plugin_hash) = result.with_context(|| CausedPlugin::new(plugin.call_name()))? {
        hash.get_or_insert_with(String::default).push_str(&plugin_hash);
      }
    }
    Ok(hash)
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::render_error",
    skip_all
  )]
  pub async fn render_error(&self, args: &HookRenderErrorArgs<'_>) -> HookNoopReturn {
    for (_, plugin, ctx) in self.iter_plugin_with_context_by_order(&self.order_by_render_error_meta)
    {
      let result = plugin.call_render_error(ctx, args).await;
      result.with_context(|| CausedPlugin::new(plugin.call_name()))?;
    }
    Ok(())
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::generate_bundle",
    skip_all
  )]
  pub async fn generate_bundle(
    &self,
    bundle: &mut Vec<Output>,
    is_write: bool,
    opts: &SharedNormalizedBundlerOptions,
    warnings: &mut Vec<BuildDiagnostic>,
  ) -> HookNoopReturn {
    for (_, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_generate_bundle_meta)
    {
      let mut args = crate::HookGenerateBundleArgs { is_write, bundle, options: opts };
      let result = plugin.call_generate_bundle(ctx, &mut args).await;
      result.with_context(|| CausedPlugin::new(plugin.call_name()))?;
      ctx.file_emitter().add_additional_files(bundle, warnings);
    }
    Ok(())
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::write_bundle",
    skip_all
  )]
  pub async fn write_bundle(
    &self,
    bundle: &mut Vec<Output>,
    opts: &SharedNormalizedBundlerOptions,
    warnings: &mut Vec<BuildDiagnostic>,
  ) -> HookNoopReturn {
    for (_, plugin, ctx) in self.iter_plugin_with_context_by_order(&self.order_by_write_bundle_meta)
    {
      let mut args = crate::HookWriteBundleArgs { bundle, options: opts };
      let result = plugin.call_write_bundle(ctx, &mut args).await;
      result.with_context(|| CausedPlugin::new(plugin.call_name()))?;
      ctx.file_emitter().add_additional_files(bundle, warnings);
    }
    Ok(())
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::output_hooks::total::close_bundle",
    skip_all
  )]
  pub async fn close_bundle(&self, args: Option<&HookCloseBundleArgs<'_>>) -> HookNoopReturn {
    for (_, plugin, ctx) in self.iter_plugin_with_context_by_order(&self.order_by_close_bundle_meta)
    {
      let result = plugin.call_close_bundle(ctx, args).await;
      result.with_context(|| CausedPlugin::new(plugin.call_name()))?;
    }
    Ok(())
  }
}
