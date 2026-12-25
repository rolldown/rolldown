use std::sync::{Arc, Weak};

use dashmap::DashMap;
use oxc_index::IndexVec;
use rolldown_common::{
  ModuleIdx, PluginIdx, SharedFileEmitter, SharedModuleInfoDashMap,
  SharedModuleSideEffectsOverrides, SharedNormalizedBundlerOptions, WatchPath,
};
use rolldown_resolver::Resolver;
use rustc_hash::FxHashSet;

use crate::{
  __inner::SharedPluginable,
  PluginContext,
  plugin_context::{NativePluginContextImpl, PluginContextMeta},
  plugin_driver::{ContextLoadCompletionManager, hook_orders::PluginHookOrders},
  type_aliases::{IndexPluginContext, IndexPluginable},
  types::{
    build_timings::BuildTimings, module_meta_store::SharedModuleMetaStore, watch_files::WatchFiles,
  },
};

pub struct PluginDriverFactory {
  plugins: Vec<SharedPluginable>,
  resolver: Arc<Resolver>,
  /// Whether the watch files of each build keep stamps. See `WatchFiles::with_stamps`.
  pub stamp_watch_files: bool,
}

impl PluginDriverFactory {
  pub fn new(plugins: Vec<SharedPluginable>, resolver: &Arc<Resolver>) -> Self {
    Self { plugins, resolver: Arc::clone(resolver), stamp_watch_files: false }
  }

  pub fn clear_plugins(&mut self) {
    self.plugins = Vec::new();
  }

  #[expect(clippy::too_many_arguments)]
  pub fn create_plugin_driver(
    &self,
    file_emitter: &SharedFileEmitter,
    options: &SharedNormalizedBundlerOptions,
    session: &rolldown_devtools::Session,
    initial_bundle_span: &tracing::Span,
    module_infos: SharedModuleInfoDashMap,
    module_side_effects_overrides: SharedModuleSideEffectsOverrides,
    transform_dependencies: Arc<DashMap<ModuleIdx, FxHashSet<WatchPath>>>,
    module_meta: SharedModuleMetaStore,
  ) -> Arc<crate::plugin_driver::PluginDriver> {
    let module_meta_build = module_meta.start_build();
    let fs = self.resolver.fs().clone();
    let watch_files = Arc::new(if self.stamp_watch_files {
      WatchFiles::with_stamps(fs)
    } else {
      WatchFiles::new(fs)
    });
    let meta = Arc::new(PluginContextMeta::default());
    let tx = Arc::new(std::sync::Mutex::new(None));
    let log_hook_tasks = crate::plugin_driver::SharedLogHookTasks::default();
    let mut plugin_usage_vec = IndexVec::new();

    let bundle_span = initial_bundle_span.clone();

    // Create derived span for manual resolve calls
    let manual_resolve_span = tracing::debug_span!(
      parent: &bundle_span,
      "plugin_context_resolve",
      CONTEXT_hook_resolve_id_trigger = "manual"
    );

    let should_skip_user_plugins_for_lazy_proxy_modules =
      options.experimental.dev_mode.as_ref().and_then(|dev_mode| dev_mode.lazy) == Some(true);

    Arc::new_cyclic(|plugin_driver| {
      let mut index_plugins = IndexPluginable::with_capacity(self.plugins.len());
      let mut index_contexts = IndexPluginContext::with_capacity(self.plugins.len());
      let mut lazy_compilation_plugin_idx: Option<PluginIdx> = None;

      self.plugins.iter().for_each(|plugin| {
        let plugin_idx = index_plugins.push(Arc::clone(plugin));
        plugin_usage_vec.push(plugin.call_hook_usage());

        let plugin_name = plugin.call_name();
        if lazy_compilation_plugin_idx.is_none() && plugin_name == "lazy-compilation" {
          lazy_compilation_plugin_idx = Some(plugin_idx);
        }

        index_contexts.push(PluginContext::Native(Arc::new(NativePluginContextImpl {
          plugin_name,
          skipped_resolve_calls: vec![],
          plugin_idx,
          plugin_driver: Weak::clone(plugin_driver),
          meta: Arc::clone(&meta),
          resolver: Arc::clone(&self.resolver),
          file_emitter: Arc::clone(file_emitter),
          module_infos: Arc::clone(&module_infos),
          module_side_effects_overrides: Arc::clone(&module_side_effects_overrides),
          options: Arc::clone(options),
          watch_files: Arc::clone(&watch_files),
          tx: Arc::clone(&tx),
          session: session.clone(),
          bundle_span: bundle_span.clone(),
          manual_resolve_span: manual_resolve_span.clone(),
          log_hook_tasks: Arc::clone(&log_hook_tasks),
          cache_recorder: None,
          module_meta: Arc::clone(&module_meta),
          module_meta_build,
        })));
      });

      crate::plugin_driver::PluginDriver {
        cacheable_hooks: crate::plugin_driver::CacheableHooks::new(&index_plugins, options),
        hook_orders: PluginHookOrders::new(&index_plugins, &plugin_usage_vec),
        plugins: index_plugins,
        contexts: index_contexts,
        should_skip_user_plugins_for_lazy_proxy_modules,
        lazy_compilation_plugin_idx,
        file_emitter: Arc::clone(file_emitter),
        resolver: Arc::clone(&self.resolver),
        watch_files,
        module_infos,
        module_side_effects_overrides,
        transform_dependencies,
        context_load_completion_manager: ContextLoadCompletionManager::default(),
        tx,
        // The JavaScript side registers this callback only when it is measuring, so its
        // presence is what says a report is coming and the clocks are worth keeping.
        build_timings: Arc::new(BuildTimings::new(options.plugin_timings.is_some())),
        log_hook_tasks,
        module_meta,
        module_meta_build,
      }
    })
  }
}
