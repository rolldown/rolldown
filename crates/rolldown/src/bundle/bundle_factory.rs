use std::{any::Any, sync::Arc};

use dashmap::DashMap;
use rolldown_common::{
  BundleMode, BundlerOptions, FileEmitter, ModuleIdx, ModuleSideEffectsOverrides,
  NormalizedBundlerOptions, SharedFileEmitter, SharedHmrSession, SharedModuleInfoDashMap,
  SharedModuleSideEffectsOverrides, WatchPath,
};
use rolldown_error::{BuildDiagnostic, BuildResult, EventKindSwitcher};
use rolldown_fs::{FileSystem, OsFileSystem};
use rolldown_plugin::{__inner::SharedPluginable, PluginDriverFactory, SharedModuleMetaStore};
use rolldown_plugin_lazy_compilation::LazyCompilationContext;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  Bundle, BundleHandle,
  persistent_cache::{PersistentScanCache, SharedPersistentScanCache},
  types::scan_stage_cache::ScanStageCache,
  utils::{
    apply_inner_plugins::apply_inner_plugins,
    prepare_build_context::{PrepareBuildContext, prepare_build_context},
  },
};

use super::super::{SharedOptions, SharedResolver};

#[derive(Debug, Default)]
pub struct BundleFactoryOptions {
  pub bundler_options: BundlerOptions,
  pub plugins: Vec<SharedPluginable>,
  pub session: Option<rolldown_devtools::Session>,
  pub disable_tracing_setup: bool,
}

pub struct BundleFactory {
  pub plugin_driver_factory: PluginDriverFactory,
  pub fs: OsFileSystem,
  pub options: SharedOptions,
  pub resolver: SharedResolver<OsFileSystem>,
  pub file_emitter: SharedFileEmitter,
  /// Warnings collected during bundle factory creation.
  /// These warnings are transferred to the first created `Bundle` via `create_bundle()` or `create_incremental_bundle()`.
  pub warnings: Vec<BuildDiagnostic>,
  pub session: rolldown_devtools::Session,
  pub(crate) _log_guard: Option<Box<dyn Any + Send>>,
  pub last_bundle_handle: Option<BundleHandle>,

  // Used to share module info across multiple plugin drivers for incremental builds
  module_infos_for_incremental_build: SharedModuleInfoDashMap,
  module_side_effects_overrides_for_incremental_build: SharedModuleSideEffectsOverrides,

  // Used to preserve transform dependencies (from addWatchFile) across incremental builds for HMR
  transform_dependencies_for_incremental_build: Arc<DashMap<ModuleIdx, FxHashSet<WatchPath>>>,

  // Used to generate unique id for each bundle process
  bundle_id_seed: u32,

  /// Context for lazy compilation, if enabled
  pub lazy_compilation_context: Option<LazyCompilationContext>,

  pub persistent_cache: Option<SharedPersistentScanCache>,

  /// The meta of Rust plugins. It lives as long as the factory, also across full builds, and
  /// also without the persistent cache.
  module_meta: SharedModuleMetaStore,
  /// Shared with every bundle, so it outlives full builds.
  pub hmr_session: SharedHmrSession,
}

impl BundleFactory {
  pub fn new(mut opts: BundleFactoryOptions) -> BuildResult<Self> {
    let session = opts.session.unwrap_or_else(rolldown_devtools::Session::dummy);

    let maybe_guard =
      if opts.disable_tracing_setup { None } else { rolldown_tracing::try_init_tracing() };

    let PrepareBuildContext {
      fs,
      resolver,
      options,
      mut warnings,
      options_cache_hash,
      resolve_symlinks,
    } = prepare_build_context(opts.bundler_options)?;

    Self::check_prefer_builtin_feature(opts.plugins.as_slice(), &options, &mut warnings);

    let inner_plugins_result = apply_inner_plugins(&options, &mut opts.plugins);

    let file_emitter = Arc::new(FileEmitter::new(Arc::clone(&options)));

    let persistent_cache = PersistentScanCache::new(
      &options,
      options_cache_hash,
      resolve_symlinks,
      opts.plugins.iter().map(|plugin| plugin.call_name()),
    );

    let plugin_driver_factory = PluginDriverFactory::new(opts.plugins, &resolver);
    let module_side_effects_overrides = Arc::new(ModuleSideEffectsOverrides::new(
      options.experimental.is_import_attributes_enabled(),
    ));

    Ok(Self {
      plugin_driver_factory,
      file_emitter,
      resolver,
      options,
      fs,
      warnings,
      _log_guard: maybe_guard,
      session,
      bundle_id_seed: 0,
      last_bundle_handle: None,
      module_infos_for_incremental_build: Arc::default(),
      module_side_effects_overrides_for_incremental_build: module_side_effects_overrides,
      transform_dependencies_for_incremental_build: Arc::default(),
      lazy_compilation_context: inner_plugins_result.lazy_compilation_context,
      persistent_cache,
      module_meta: Arc::default(),
      hmr_session: SharedHmrSession::default(),
    })
  }

  fn generate_unique_bundle_span(&mut self) -> tracing::Span {
    let bundle_id = rolldown_devtools::generate_build_id(self.bundle_id_seed);
    self.bundle_id_seed += 1;
    tracing::info_span!(
      parent: &self.session.span,
      "build",
      CONTEXT_build_id = bundle_id.as_ref(),
      // - This behaves like default value for `${hook_resolve_id_trigger}`.
      // - For case like injecting `manual`, we will override this field by adding a child span to shadow this one.
      CONTEXT_hook_resolve_id_trigger = "automatic"
    )
  }

  pub fn create_bundle(
    &mut self,
    bundle_mode: BundleMode,
    cache: Option<ScanStageCache>,
  ) -> BuildResult<Bundle<OsFileSystem>> {
    let cache = if bundle_mode.is_incremental() {
      if let Some(cache) = cache {
        cache
      } else {
        Err(anyhow::anyhow!(
          "Incremental bundle requires a valid ScanStageCache, but none was provided."
        ))?
      }
    } else {
      // Use a default cache as placeholder for full build
      ScanStageCache::default()
    };

    if bundle_mode.is_full_build() {
      // A full build starts from an empty module-info set. Clear the shared map in place
      // instead of replacing it, so long-lived handles (the dev engine's module queries)
      // keep observing the current build.
      self.module_infos_for_incremental_build.clear();
      self.module_side_effects_overrides_for_incremental_build.clear();
      // Also reset transform dependencies for full builds
      self.transform_dependencies_for_incremental_build = Arc::default();
    }

    Ok(self.build_bundle(self.fs.clone(), Arc::clone(&self.resolver), cache))
  }

  /// Create a bundle with a custom filesystem and resolver.
  /// This always performs a full build (no incremental cache).
  pub fn create_bundle_with_fs<Fs: FileSystem + Clone + 'static>(
    &mut self,
    fs: Fs,
    resolver: SharedResolver<Fs>,
  ) -> Bundle<Fs> {
    self.module_infos_for_incremental_build.clear();
    self.module_side_effects_overrides_for_incremental_build.clear();
    self.transform_dependencies_for_incremental_build = Arc::default();
    self.build_bundle(fs, resolver, ScanStageCache::default())
  }

  /// Live handle to the plugin-facing module infos. The `Arc` identity is stable for the
  /// factory's lifetime — full builds clear the map in place — so a held clone always
  /// observes the latest build.
  pub fn module_infos(&self) -> SharedModuleInfoDashMap {
    Arc::clone(&self.module_infos_for_incremental_build)
  }

  /// Live handle to the `moduleSideEffects` that plugins wrote. Like
  /// [`Self::module_infos`], its `Arc` identity is stable for the factory's lifetime.
  pub fn module_side_effects_overrides(&self) -> SharedModuleSideEffectsOverrides {
    Arc::clone(&self.module_side_effects_overrides_for_incremental_build)
  }

  /// Transform dependencies registered across incremental builds, shared with each incremental
  /// `PluginDriver`.
  pub(crate) fn transform_dependencies(&self) -> &DashMap<ModuleIdx, FxHashSet<WatchPath>> {
    &self.transform_dependencies_for_incremental_build
  }

  fn build_bundle<Fs: FileSystem + Clone + 'static>(
    &mut self,
    fs: Fs,
    resolver: SharedResolver<Fs>,
    cache: ScanStageCache,
  ) -> Bundle<Fs> {
    // Sole entry point for every build: retire the previous build's deferred
    // drops before any scan/link work touches the rayon pool.
    crate::utils::defer_drop::drain();

    let bundle_span = self.generate_unique_bundle_span();
    let module_infos = Arc::clone(&self.module_infos_for_incremental_build);
    let module_side_effects_overrides =
      Arc::clone(&self.module_side_effects_overrides_for_incremental_build);
    let transform_dependencies = Arc::clone(&self.transform_dependencies_for_incremental_build);

    let plugin_driver = self.plugin_driver_factory.create_plugin_driver(
      &self.file_emitter,
      &self.options,
      &self.session,
      &bundle_span,
      module_infos,
      module_side_effects_overrides,
      transform_dependencies,
      Arc::clone(&self.module_meta),
    );
    // Every plugin context of the build shares this meta, also one that JS keeps after `close()`.
    // Without a plugin, no context outlives the driver.
    if let Some(idx) = plugin_driver.plugins().indices().next()
      && let Some((_, _, ctx)) = plugin_driver.iter_plugin_with_context_by_order(&[idx]).next()
    {
      ctx.meta().insert(Arc::new(crate::utils::build_activity::BuildData));
    }
    let bundle = Bundle {
      fs,
      options: Arc::clone(&self.options),
      resolver,
      file_emitter: Arc::clone(&self.file_emitter),
      plugin_driver,
      warnings: vec![],
      setup_warnings: std::mem::take(&mut self.warnings),
      bundle_span,
      cache,
      _activity: crate::utils::build_activity::BuildActivity::enter(),
      close_hooks_completed: Arc::default(),
      persistent_cache: self.persistent_cache.clone(),
      hmr_session: self.hmr_session.clone(),
    };
    self.last_bundle_handle = Some(bundle.context());
    bundle
  }

  fn check_prefer_builtin_feature(
    plugins: &[SharedPluginable],
    options: &NormalizedBundlerOptions,
    warning: &mut Vec<BuildDiagnostic>,
  ) {
    if !options.checks.contains(EventKindSwitcher::PreferBuiltinFeature) {
      return;
    }
    let map = FxHashMap::from_iter([
      // key is the name property of the plugin
      // the first element of value is the npm package name of the plugin
      // the second element of value is the preferred builtin feature, `None` if the feature is not configured
      // the third element of value is an additional message to show
      ("inject", ("@rollup/plugin-inject", Some("inject"), None)),
      ("node-resolve", ("@rollup/plugin-node-resolve", None, None)),
      (
        "commonjs",
        (
          "@rollup/plugin-commonjs",
          None,
          Some(" Check https://rolldown.rs/in-depth/bundling-cjs for more details."),
        ),
      ),
      ("json", ("@rollup/plugin-json", None, None)),
    ]);
    for plugin in plugins {
      let name = plugin.call_name();
      let Some((package_name, feature, additional_message)) = map.get(name.as_ref()) else {
        continue;
      };
      warning.push(
        BuildDiagnostic::prefer_builtin_feature(
          feature.map(String::from),
          (*package_name).to_string(),
          *additional_message,
        )
        .with_severity_warning(),
      );
    }
  }
}
