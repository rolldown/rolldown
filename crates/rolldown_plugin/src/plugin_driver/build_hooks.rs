use std::sync::Arc;

use super::skipped_by_hook_filter;
use crate::{
  HookBuildEndArgs, HookFilterArgs, HookLoadArgs, HookLoadReturn, HookNoopReturn,
  HookResolveIdArgs, HookResolveIdReturn, HookTransformArgs, LoadPluginContext, PluginContext, PluginDriver,
  TransformPluginContext,
  pluginable::HookTransformAstReturn,
  pluginable::Pluginable,
  types::{
    hook_batcher::BatchMember,
    hook_resolve_id_skipped::HookResolveIdSkipped, hook_transform_ast_args::HookTransformAstArgs,
    module_cache_recorder::SharedModuleCacheRecorder,
  },
  utils::normalize_transform_sourcemap::normalize_transform_sourcemap,
};
use anyhow::{Context, Result};
use arcstr::ArcStr;
use rolldown_common::{
  ModuleInfo, ModuleType, NormalModule, PluginIdx, SharedNormalizedBundlerOptions,
  SourcemapChainElement, is_lazy_proxy, side_effects::HookSideEffects,
};
use rolldown_devtools::{action, trace_action};
use rolldown_error::CausedPlugin;
use rolldown_utils::{IndexBitSet, unique_arc::UniqueArc};
use tracing::{Instrument, debug_span};

#[inline]
fn should_skip_plugin_for_lazy_proxy(
  should_skip_user_plugins_for_lazy_proxy_modules: bool,
  module_id: &str,
  plugin_idx: PluginIdx,
  lazy_compilation_plugin_idx: Option<PluginIdx>,
) -> bool {
  if !should_skip_user_plugins_for_lazy_proxy_modules || !is_lazy_proxy(module_id) {
    return false;
  }
  lazy_compilation_plugin_idx.is_some_and(|idx| idx != plugin_idx)
}

impl PluginDriver {
  /// A module gets a saved result only when every hook it called has the cache on. A call that
  /// the hook filter blocks does not count, so `filter_matches` runs only for hooks without it.
  #[inline]
  fn check_cacheable_call(
    &self,
    recorder: &SharedModuleCacheRecorder,
    cacheable_plugins: &IndexBitSet<PluginIdx>,
    plugin_idx: PluginIdx,
    hook_name: &'static str,
    filter_matches: impl FnOnce() -> bool,
  ) {
    if recorder.is_cacheable() && !cacheable_plugins.has_bit(plugin_idx) && filter_matches() {
      recorder.mark_not_cacheable(|| {
        format!(
          "hook `{hook_name}` of plugin `{}` does not have `cache: true`",
          self.plugins[plugin_idx].call_name()
        )
      });
    }
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::build_hooks::total::build_start",
    skip_all
  )]
  pub async fn build_start(&self, opts: &SharedNormalizedBundlerOptions) -> HookNoopReturn {
    for (_, plugin, ctx) in self.iter_plugin_with_context_by_order(&self.order_by_build_start_meta)
    {
      let result = plugin.call_build_start(ctx, &crate::HookBuildStartArgs { options: opts }).await;
      result.with_context(|| CausedPlugin::new(plugin.call_name()))?;
    }

    Ok(())
  }

  #[inline]
  fn get_resolve_call_skipped_plugins(
    specifier: &str,
    importer: Option<&str>,
    skipped_resolve_calls: Option<&Vec<Arc<HookResolveIdSkipped>>>,
    plugin_count: usize,
  ) -> IndexBitSet<PluginIdx> {
    let mut skipped_plugins = IndexBitSet::new(plugin_count);
    if let Some(skipped_resolve_calls) = skipped_resolve_calls {
      for skip_resolve_call in skipped_resolve_calls {
        if skip_resolve_call.specifier == specifier
          && skip_resolve_call.importer.as_deref() == importer
        {
          skipped_plugins.set_bit(skip_resolve_call.plugin_idx);
        }
      }
    }
    skipped_plugins
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::build_hooks::total::resolve_id",
    skip_all
  )]
  pub async fn resolve_id(
    &self,
    args: &HookResolveIdArgs<'_>,
    skipped_resolve_calls: Option<&Vec<Arc<HookResolveIdSkipped>>>,
    cache_recorder: Option<&SharedModuleCacheRecorder>,
  ) -> HookResolveIdReturn {
    let skipped_plugins = Self::get_resolve_call_skipped_plugins(
      args.specifier,
      args.importer,
      skipped_resolve_calls,
      self.plugins.len(),
    );
    let mut run: Vec<(PluginIdx, &Pluginable, &PluginContext)> = Vec::new();
    for (plugin_idx, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_resolve_id_meta)
    {
      let plugin: &Pluginable = plugin;
      if skipped_plugins.has_bit(plugin_idx) {
        continue;
      }
      if should_skip_plugin_for_lazy_proxy(
        self.should_skip_user_plugins_for_lazy_proxy_modules,
        args.specifier,
        plugin_idx,
        self.lazy_compilation_plugin_idx,
      ) || skipped_by_hook_filter(plugin, ctx, HookFilterArgs::ResolveId(args))
      {
        continue;
      }
      if let Some(batcher) = plugin.hook_batcher() {
        // The filter runs here, in Rust, so a plugin it skips neither crosses nor breaks the run.
        if !plugin.call_hook_filter_matches(ctx, HookFilterArgs::ResolveId(args)) {
          continue;
        }
        if run.first().is_none_or(|(_, p, _)| p.hook_batcher().is_some_and(|b| Arc::ptr_eq(b, batcher))) {
          run.push((plugin_idx, plugin, ctx));
          continue;
        }
      }
      if let Some(r) =
        self.flush_resolve_id_run(&mut run, args, skipped_resolve_calls, cache_recorder).await?
      {
        return Ok(Some(r));
      }
      if plugin.hook_batcher().is_some() {
        run.push((plugin_idx, plugin, ctx));
        continue;
      }
      let ret =
        self.resolve_id_one(plugin_idx, plugin, ctx, args, skipped_resolve_calls, cache_recorder).await?;
      if ret.is_some() {
        return Ok(ret);
      }
    }
    self.flush_resolve_id_run(&mut run, args, skipped_resolve_calls, cache_recorder).await
  }

  async fn flush_resolve_id_run(
    &self,
    run: &mut Vec<(PluginIdx, &Pluginable, &PluginContext)>,
    args: &HookResolveIdArgs<'_>,
    skipped_resolve_calls: Option<&Vec<Arc<HookResolveIdSkipped>>>,
    cache_recorder: Option<&SharedModuleCacheRecorder>,
  ) -> HookResolveIdReturn {
    match run.len() {
      0 => Ok(None),
      1 => {
        let (plugin_idx, plugin, ctx) = run.pop().unwrap();
        self.resolve_id_one(plugin_idx, plugin, ctx, args, skipped_resolve_calls, cache_recorder).await
      }
      _ => {
        let members = std::mem::take(run);
        let batcher = Arc::clone(members[0].1.hook_batcher().unwrap());
        let batch_members = members
          .iter()
          .map(|&(plugin_idx, plugin, ctx)| BatchMember {
            plugin_idx,
            plugin,
            ctx: ctx.fork_for_call(skipped_resolve_calls, cache_recorder),
          })
          .collect();
        let result = batcher
          .resolve_id(batch_members, args)
          .instrument(tracing::trace_span!("HookResolveIdBatchCall", len = members.len()))
          .await;
        let called = match &result {
          Ok(Some((i, _))) | Err((i, _)) => i + 1,
          Ok(None) => members.len(),
        };
        if let Some(recorder) = cache_recorder {
          for &(plugin_idx, plugin, ctx) in &members[..called] {
            self.check_cacheable_call(
              recorder,
              &self.cacheable_hooks.resolve_id,
              plugin_idx,
              "resolveId",
              || plugin.call_hook_filter_matches(ctx, HookFilterArgs::ResolveId(args)),
            );
          }
        }
        match result {
          Ok(r) => Ok(r.map(|(_, r)| r)),
          Err((i, err)) => Err(err.context(CausedPlugin::new(members[i].1.call_name()))),
        }
      }
    }
  }

  #[inline]
  async fn resolve_id_one(
    &self,
    plugin_idx: PluginIdx,
    plugin: &Pluginable,
    ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
    skipped_resolve_calls: Option<&Vec<Arc<HookResolveIdSkipped>>>,
    cache_recorder: Option<&SharedModuleCacheRecorder>,
  ) -> HookResolveIdReturn {
    if let Some(recorder) = cache_recorder {
      self.check_cacheable_call(
        recorder,
        &self.cacheable_hooks.resolve_id,
        plugin_idx,
        "resolveId",
        || plugin.call_hook_filter_matches(ctx, HookFilterArgs::ResolveId(args)),
      );
    }
    let ret = async {
      trace_action!(action::HookResolveIdCallStart {
        action: "HookResolveIdCallStart",
        importer: args.importer.map(ToString::to_string),
        module_request: args.specifier.to_string(),
        import_kind: args.kind.to_string(),
        plugin_name: plugin.call_name().to_string(),
        plugin_id: plugin_idx.raw(),
        trigger: "${hook_resolve_id_trigger}",
        call_id: "${call_id}",
      });
      let result = plugin
        .call_resolve_id(&ctx.fork_for_call(skipped_resolve_calls, cache_recorder), args)
        .await;
      if let Some(r) = result? {
        trace_action!(action::HookResolveIdCallEnd {
          action: "HookResolveIdCallEnd",
          resolved_id: Some(r.id.to_string()),
          is_external: r.external.map(|v| v.is_external()),
          plugin_name: plugin.call_name().to_string(),
          plugin_id: plugin_idx.raw(),
          trigger: "${hook_resolve_id_trigger}",
          call_id: "${call_id}",
        });
        anyhow::Ok(Some(r))
      } else {
        trace_action!(action::HookResolveIdCallEnd {
          action: "HookResolveIdCallEnd",
          resolved_id: None,
          is_external: None,
          plugin_name: plugin.call_name().to_string(),
          plugin_id: plugin_idx.raw(),
          trigger: "${hook_resolve_id_trigger}",
          call_id: "${call_id}",
        });
        Ok(None)
      }
    }
    .instrument(tracing::trace_span!(
      "HookResolveIdCall",
      CONTEXT_call_id = rolldown_utils::uuid::uuid_v4()
    ))
    .await
    .with_context(|| CausedPlugin::new(plugin.call_name()))?;
    Ok(ret)
  }

  // Only for rollup compatibility
  #[expect(deprecated)]
  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::build_hooks::total::resolve_dynamic_import",
    skip_all
  )]
  pub async fn resolve_dynamic_import(
    &self,
    args: &HookResolveIdArgs<'_>,
    skipped_resolve_calls: Option<&Vec<Arc<HookResolveIdSkipped>>>,
    cache_recorder: Option<&SharedModuleCacheRecorder>,
  ) -> HookResolveIdReturn {
    let skipped_plugins = Self::get_resolve_call_skipped_plugins(
      args.specifier,
      args.importer,
      skipped_resolve_calls,
      self.plugins.len(),
    );
    for (plugin_idx, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_resolve_dynamic_import_meta)
    {
      if skipped_plugins.has_bit(plugin_idx) {
        continue;
      }
      // This hook has no filter, so every call counts.
      if let Some(recorder) = cache_recorder {
        self.check_cacheable_call(
          recorder,
          &self.cacheable_hooks.resolve_dynamic_import,
          plugin_idx,
          "resolveDynamicImport",
          || true,
        );
      }
      let result = plugin
        .call_resolve_dynamic_import(
          &ctx.fork_for_call(skipped_resolve_calls, cache_recorder),
          args,
        )
        .await;
      if let Some(r) = result.with_context(|| CausedPlugin::new(plugin.call_name()))? {
        return Ok(Some(r));
      }
    }
    Ok(None)
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::build_hooks::total::load",
    skip_all
  )]
  pub async fn load(
    &self,
    args: &HookLoadArgs<'_>,
    cache_recorder: Option<&SharedModuleCacheRecorder>,
  ) -> HookLoadReturn {
    let mut run: Vec<(PluginIdx, &Pluginable, &PluginContext)> = Vec::new();
    for (plugin_idx, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_load_meta)
    {
      let plugin: &Pluginable = plugin;
      if should_skip_plugin_for_lazy_proxy(
        self.should_skip_user_plugins_for_lazy_proxy_modules,
        args.id,
        plugin_idx,
        self.lazy_compilation_plugin_idx,
      ) || skipped_by_hook_filter(plugin, ctx, HookFilterArgs::Load(args))
      {
        continue;
      }
      if let Some(batcher) = plugin.hook_batcher() {
        if !plugin.call_hook_filter_matches(ctx, HookFilterArgs::Load(args)) {
          continue;
        }
        if run.first().is_none_or(|(_, p, _)| p.hook_batcher().is_some_and(|b| Arc::ptr_eq(b, batcher))) {
          run.push((plugin_idx, plugin, ctx));
          continue;
        }
      }
      if let Some(r) = self.flush_load_run(&mut run, args, cache_recorder).await? {
        return Ok(Some(r));
      }
      if plugin.hook_batcher().is_some() {
        run.push((plugin_idx, plugin, ctx));
        continue;
      }
      let ret = self.load_one(plugin_idx, plugin, ctx, args, cache_recorder).await?;
      if ret.is_some() {
        return Ok(ret);
      }
    }
    self.flush_load_run(&mut run, args, cache_recorder).await
  }

  async fn flush_load_run(
    &self,
    run: &mut Vec<(PluginIdx, &Pluginable, &PluginContext)>,
    args: &HookLoadArgs<'_>,
    cache_recorder: Option<&SharedModuleCacheRecorder>,
  ) -> HookLoadReturn {
    match run.len() {
      0 => Ok(None),
      1 => {
        let (plugin_idx, plugin, ctx) = run.pop().unwrap();
        self.load_one(plugin_idx, plugin, ctx, args, cache_recorder).await
      }
      _ => {
        let members = std::mem::take(run);
        let batcher = Arc::clone(members[0].1.hook_batcher().unwrap());
        let batch_members = members
          .iter()
          .map(|&(plugin_idx, plugin, ctx)| BatchMember {
            plugin_idx,
            plugin,
            ctx: Arc::new(LoadPluginContext::new(
              ctx.fork_for_call(None, cache_recorder),
              args.module_idx,
            )),
          })
          .collect();
        let result = batcher
          .load(batch_members, args)
          .instrument(tracing::trace_span!("HookLoadBatchCall", len = members.len()))
          .await;
        let called = match &result {
          Ok(Some((i, _))) | Err((i, _)) => i + 1,
          Ok(None) => members.len(),
        };
        if let Some(recorder) = cache_recorder {
          for &(plugin_idx, plugin, ctx) in &members[..called] {
            self.check_cacheable_call(recorder, &self.cacheable_hooks.load, plugin_idx, "load", || {
              plugin.call_hook_filter_matches(ctx, HookFilterArgs::Load(args))
            });
          }
        }
        match result {
          Ok(Some((_, output))) => {
            if let (Some(recorder), Some(value)) = (cache_recorder, output.side_effects) {
              recorder.record_hook_side_effects(value);
            }
            Ok(Some(output))
          }
          Ok(None) => Ok(None),
          Err((i, err)) => Err(err.context(CausedPlugin::new(members[i].1.call_name()))),
        }
      }
    }
  }

  #[inline]
  async fn load_one(
    &self,
    plugin_idx: PluginIdx,
    plugin: &Pluginable,
    ctx: &PluginContext,
    args: &HookLoadArgs<'_>,
    cache_recorder: Option<&SharedModuleCacheRecorder>,
  ) -> HookLoadReturn {
    if let Some(recorder) = cache_recorder {
      self.check_cacheable_call(recorder, &self.cacheable_hooks.load, plugin_idx, "load", || {
        plugin.call_hook_filter_matches(ctx, HookFilterArgs::Load(args))
      });
    }
    let ret = async {
      trace_action!(action::HookLoadCallStart {
        action: "HookLoadCallStart",
        module_id: args.id.to_string(),
        plugin_name: plugin.call_name().to_string(),
        plugin_id: plugin_idx.raw(),
        call_id: "${call_id}",
      });
      let load_ctx = Arc::new(LoadPluginContext::new(
        ctx.fork_for_call(None, cache_recorder),
        args.module_idx,
      ));
      let result = plugin.call_load(load_ctx, args).await;
      if let Some(r) = result? {
        trace_action!(action::HookLoadCallEnd {
          action: "HookLoadCallEnd",
          module_id: args.id.to_string(),
          content: Some(r.code.to_string()),
          plugin_name: plugin.call_name().to_string(),
          plugin_id: plugin_idx.raw(),
          call_id: "${call_id}",
        });
        anyhow::Ok(Some(r))
      } else {
        trace_action!(action::HookLoadCallEnd {
          action: "HookLoadCallEnd",
          module_id: args.id.to_string(),
          content: None,
          plugin_name: plugin.call_name().to_string(),
          plugin_id: plugin_idx.raw(),
          call_id: "${call_id}",
        });
        Ok(None)
      }
    }
    .instrument(tracing::trace_span!(
      "HookLoadCall",
      CONTEXT_call_id = rolldown_utils::uuid::uuid_v4()
    ))
    .await
    .with_context(|| CausedPlugin::new(plugin.call_name()))?;
    if let Some(output) = &ret
      && let (Some(recorder), Some(value)) = (cache_recorder, output.side_effects)
    {
      recorder.record_hook_side_effects(value);
    }
    Ok(ret)
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::build_hooks::total::transform",
    skip_all
  )]
  #[expect(clippy::too_many_arguments)]
  pub async fn transform(
    &self,
    module_id: &rolldown_common::ModuleId,
    attributes: &rolldown_common::ImportAttributes,
    module_idx: rolldown_common::ModuleIdx,
    original_code: String,
    sourcemap_chain: &mut Vec<SourcemapChainElement>,
    side_effects: &mut Option<HookSideEffects>,
    declared_module_size: &mut Option<usize>,
    module_type: &mut ModuleType,
    magic_string_tx: Option<std::sync::mpsc::Sender<rolldown_common::SourceMapGenMsg>>,
    code_changed_by_plugins: &mut Option<Vec<String>>,
    cache_recorder: Option<&SharedModuleCacheRecorder>,
  ) -> Result<String> {
    let id = module_id.as_str();
    let mut code = original_code;
    let mut code_arc: Option<ArcStr> = None;
    let mut original_sourcemap_chain = std::mem::take(sourcemap_chain);
    let mut plugin_sourcemap_chain = UniqueArc::new(original_sourcemap_chain);
    for (plugin_idx, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_transform_meta)
    {
      let code_arc_ref = code_arc.get_or_insert_with(|| ArcStr::from(code.as_str()));
      let args = HookTransformArgs {
        id,
        raw_id: module_id.raw_id(),
        attributes,
        code: code_arc_ref,
        module_type: &*module_type,
      };
      if should_skip_plugin_for_lazy_proxy(
        self.should_skip_user_plugins_for_lazy_proxy_modules,
        id,
        plugin_idx,
        self.lazy_compilation_plugin_idx,
      ) || skipped_by_hook_filter(plugin, ctx, HookFilterArgs::Transform(&args))
      {
        continue;
      }
      if let Some(recorder) = cache_recorder {
        self.check_cacheable_call(
          recorder,
          &self.cacheable_hooks.transform,
          plugin_idx,
          "transform",
          || plugin.call_hook_filter_matches(ctx, HookFilterArgs::Transform(&args)),
        );
      }

      let call_id = tracing::enabled!(tracing::Level::TRACE).then(rolldown_utils::uuid::uuid_v4);
      trace_action!(action::HookTransformCallStart {
        action: "HookTransformCallStart",
        module_id: id.to_string(),
        content: code.clone(),
        plugin_name: plugin.call_name().to_string(),
        plugin_id: plugin_idx.raw(),
        call_id: call_id.clone().unwrap_or_default(),
      });
      let transform_ctx = Arc::new(TransformPluginContext::new(
        ctx.fork_for_call(None, cache_recorder),
        plugin_sourcemap_chain.weak_ref(),
        code_arc_ref.clone(),
        id.into(),
        module_idx,
        magic_string_tx.is_some(),
      ));
      let result = plugin.call_transform(Arc::clone(&transform_ctx), &args).await;
      // Close the slot right after the hook and before `?`, so that a result, `null` and
      // an error all release the map. From here, the context keeps no reference to it, and
      // a later `sendMagicString` through a context that a plugin keeps fails.
      let pending_sourcemap = transform_ctx.take_pending_sourcemap();
      if let Some(r) = result.with_context(|| CausedPlugin::new(plugin.call_name()))? {
        original_sourcemap_chain = plugin_sourcemap_chain.into_inner();
        let map_was_omitted = matches!(r.map, crate::HookTransformOutputMap::Omitted);
        let map_was_null = matches!(r.map, crate::HookTransformOutputMap::Null);
        // The hook returned a native MagicString and no `map` (`bindingifyTransformResult`
        // sends the MagicString only then). Push its map here, in plugin order, so a later
        // hook's `getCombinedSourcemap` sees it. If a plugin calls `sendMagicString` itself,
        // the sent map takes precedence over `r.map`.
        if let Some(pending) = pending_sourcemap.filter(|_| r.code.is_some()) {
          original_sourcemap_chain.push(SourcemapChainElement::MagicString((plugin_idx, pending)));
        } else if let Some(map) =
          r.map.into_sourcemap().map(|map| normalize_transform_sourcemap(map, id, &code))
        {
          original_sourcemap_chain.push(SourcemapChainElement::Transform((plugin_idx, map)));
        } else if map_was_omitted && r.code.is_some() {
          original_sourcemap_chain.push(SourcemapChainElement::Omitted {
            plugin_idx,
            plugin_name: plugin.call_name().as_ref().into(),
          });
        } else if map_was_null && r.code.as_ref().is_some_and(|new_code| new_code != &code) {
          // The plugin returned `map: null` together with changed code.
          original_sourcemap_chain.push(SourcemapChainElement::Null {
            plugin_idx,
            // it will be restored as `sourcesContent` when the map is materialized.
            original_content: ArcStr::from(code.as_str()),
          });
        }
        plugin_sourcemap_chain = UniqueArc::new(original_sourcemap_chain);
        if let Some(v) = r.side_effects {
          self.set_hook_side_effects(module_id, *side_effects, v);
          *side_effects = Some(v);
          if let Some(recorder) = cache_recorder {
            recorder.record_hook_side_effects(v);
          }
        }
        if let Some(v) = r.declared_module_size {
          *declared_module_size = Some(v);
        }
        if let Some(v) = r.code {
          if let Some(changed_by) = code_changed_by_plugins {
            if v != code {
              changed_by.push(plugin.call_name().to_string());
            }
          }
          code = v;
          code_arc = None;
        }
        if let Some(ty) = r.module_type {
          *module_type = ty;
        }
      }
      // Every call ends here: a result without `code` keeps the code unchanged.
      trace_action!(action::HookTransformCallEnd {
        action: "HookTransformCallEnd",
        module_id: id.to_string(),
        content: Some(code.clone()),
        plugin_name: plugin.call_name().to_string(),
        plugin_id: plugin_idx.raw(),
        call_id: call_id.unwrap_or_default()
      });
    }
    *sourcemap_chain = plugin_sourcemap_chain.into_inner();
    if let Some(tx) = &magic_string_tx {
      // Only now can no hook generate these maps on the JS thread anymore, so
      // the worker can take them without either thread waiting for the other.
      // See `PendingSourcemap`.
      for element in sourcemap_chain.iter() {
        if let SourcemapChainElement::MagicString((_, pending)) = element {
          if !pending.is_generated() {
            // Sending only fails if the worker panicked, which joining it reports.
            let _ = tx.send(rolldown_common::SourceMapGenMsg::MagicString(Arc::clone(pending)));
          }
        }
      }
    }
    Ok(code)
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::build_hooks::total::transform_ast",
    skip_all
  )]
  pub async fn transform_ast(&self, mut args: HookTransformAstArgs<'_>) -> HookTransformAstReturn {
    for (plugin_idx, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_transform_ast_meta)
    {
      if should_skip_plugin_for_lazy_proxy(
        self.should_skip_user_plugins_for_lazy_proxy_modules,
        args.id,
        plugin_idx,
        self.lazy_compilation_plugin_idx,
      ) {
        continue;
      }
      // Reconstructing the struct is necessary because `args.ast` is moved and reassigned each iteration
      #[expect(clippy::unnecessary_struct_initialization)]
      let transform_args = HookTransformAstArgs {
        ast: args.ast,
        id: args.id,
        stable_id: args.stable_id,
        module_type: args.module_type,
      };
      let result = plugin
        .call_transform_ast(ctx, transform_args)
        .instrument(debug_span!("transform_ast_hook", plugin_name = plugin.call_name().as_ref()))
        .await;
      args.ast = result.with_context(|| CausedPlugin::new(plugin.call_name()))?;
    }
    Ok(args.ast)
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::build_hooks::total::module_parsed",
    skip_all
  )]
  pub async fn module_parsed(
    &self,
    module_info: Arc<ModuleInfo>,
    normal_module: &NormalModule,
  ) -> HookNoopReturn {
    let module_id = normal_module.id.as_str();
    for (plugin_idx, plugin, ctx) in
      self.iter_plugin_with_context_by_order(&self.order_by_module_parsed_meta)
    {
      if should_skip_plugin_for_lazy_proxy(
        self.should_skip_user_plugins_for_lazy_proxy_modules,
        module_id,
        plugin_idx,
        self.lazy_compilation_plugin_idx,
      ) {
        continue;
      }
      // An earlier `moduleParsed` hook may have written `moduleSideEffects`.
      let module_info = self.module_side_effects_overrides.apply_to_info(Arc::clone(&module_info));
      let result = plugin.call_module_parsed(ctx, module_info, normal_module).await;
      result.with_context(|| CausedPlugin::new(plugin.call_name()))?;
    }
    Ok(())
  }

  #[tracing::instrument(
    level = "trace",
    target = "rolldown_plugin::plugin_driver::build_hooks::total::build_end",
    skip_all
  )]
  pub async fn build_end(&self, args: Option<&HookBuildEndArgs<'_>>) -> HookNoopReturn {
    for (_, plugin, ctx) in self.iter_plugin_with_context_by_order(&self.order_by_build_end_meta) {
      let result = plugin.call_build_end(ctx, args).await;
      result.with_context(|| CausedPlugin::new(plugin.call_name()))?;
    }
    Ok(())
  }
}
