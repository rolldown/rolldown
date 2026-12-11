use rolldown_common::NormalizedBundlerOptions;
use rolldown_plugin::{
  __inner::{Pluginable, SharedPluginable},
  OwnedPluginMeta,
};
use rolldown_plugin_lazy_compilation::LazyCompilationContext;

/// Result of applying inner plugins, containing optional contexts for features
pub struct ApplyInnerPluginsReturn {
  /// Context for lazy compilation, if enabled
  pub lazy_compilation_context: Option<LazyCompilationContext>,
}

/// Some builtin features of rolldown is implemented via builtin plugins. However, though these
/// features are implemented via plugins, users could not feel the existence of these plugins. And
/// to do so, we need to be careful about the order of plugins.
/// - These plugins should be always prepended to user's plugins, so they be decided whether to be
///   push forward or back via `PluginHookMeta`.
/// - Order of plugins theselves don't decide the final execution order of hooks.
/// - Control the order of plugins via `PluginHookMeta` mechanism.
pub fn apply_inner_plugins(
  options: &NormalizedBundlerOptions,
  user_plugins: &mut Vec<SharedPluginable>,
  builtin_plugin_package: Option<(String, String)>,
) -> ApplyInnerPluginsReturn {
  let mut before_user_plugins = vec![
    Pluginable::new(rolldown_plugin_copy_module::CopyModulePlugin::new(&options.module_types)),
    // Before the asset module plugin: with `moduleTypes: { '.wasm': 'asset' }`, both load hooks
    // match the source module of a `.wasm` file, and hooks of the same order run in this order.
    Pluginable::new(rolldown_plugin_source_phase_wasm::SourcePhaseWasmPlugin::new(
      options.experimental.wasm_source_phase(options.platform),
      options.format,
    )),
    Pluginable::new(rolldown_plugin_asset_module::AssetModulePlugin::new(&options.module_types)),
    Pluginable::new(rolldown_plugin_data_url::DataUrlPlugin::default()),
    Pluginable::new(rolldown_plugin_oxc_runtime::OxcRuntimePlugin),
  ];

  if let Some(config) = &options.experimental.chunk_import_map {
    before_user_plugins.push(Pluginable::new(
      rolldown_plugin_chunk_import_map::ChunkImportMapPlugin {
        base_url: config.base_url.clone(),
        file_name: config.file_name.clone(),
        include: config.include.clone(),
        ..Default::default()
      },
    ));
  }

  let mut lazy_compilation_context = None;

  if let Some(dev_mode) = &options.experimental.dev_mode {
    before_user_plugins.push(Pluginable::new(rolldown_plugin_hmr::HmrPlugin));
    if dev_mode.lazy == Some(true) {
      let plugin = rolldown_plugin_lazy_compilation::LazyCompilationPlugin::new();
      lazy_compilation_context = Some(plugin.context());
      before_user_plugins.push(Pluginable::new(plugin));
    }
  }

  if let Some((name, version)) = builtin_plugin_package {
    for plugin in &mut before_user_plugins {
      plugin.set_meta(OwnedPluginMeta {
        description: plugin.call_meta().description.map(str::to_owned),
        package_name: Some(name.clone()),
        version: Some(version.clone()),
      });
    }
  }
  user_plugins.splice(0..0, before_user_plugins.into_iter().map(SharedPluginable::new));

  ApplyInnerPluginsReturn { lazy_compilation_context }
}
