use crate::{BundleFactory, BundlerOptions, types::scan_stage_cache::ScanStageCache};
use rolldown_error::BuildResult;
use rolldown_plugin::__inner::SharedPluginable;
use std::ops::Deref;

// TODO: hyf0 This's for avoiding having too many changes for watcher API. Will remove this later.
impl Deref for Bundler {
  type Target = BundleFactory;

  fn deref(&self) -> &Self::Target {
    &self.bundle_factory
  }
}

pub struct Bundler {
  pub(super) session: rolldown_devtools::Session,
  pub(super) bundle_factory: BundleFactory,
  #[cfg_attr(not(feature = "experimental"), allow(dead_code))]
  pub(super) cache: ScanStageCache,
  /// An HMR update has two stages:
  ///
  /// 1. Refetch the changed modules.
  /// 2. Merge them into the module graph and stamp them.
  ///
  /// A failure in step 1 leaves the graph unchanged, so the next update retries the edit. A
  /// failure in step 2 loses the edit: no client ran it, and the graph already has it.
  /// This flag records that loss. A lazy compile and a partial rebuild set it too, when they fetch
  /// a module of `ScanStageCache::fetch_when_reached` again and the module's code changed. A
  /// client that holds the old copy keeps it. While the flag is set, the dev engine reloads every
  /// client and runs a full build. A successful full build clears it. It lives outside `cache`
  /// because a full scan drops `cache`, even when the scan fails.
  pub(super) lost_hmr_update: bool,
  /// The modules that the last successful `compute_hmr_update_for_file_changes` merged, and the
  /// ones that `record_pending_build_rescans` recorded, by module id. See
  /// `mark_hmr_merged_modules_read_again`.
  #[cfg_attr(not(feature = "experimental"), allow(dead_code))]
  pub(super) hmr_merged_modules: rustc_hash::FxHashMap<rolldown_common::ModuleId, HmrMergedModule>,
  /// The modules that a rebuild read again with other content than the one in
  /// `hmr_merged_modules`, by module id. No update made that content stale. The value is the
  /// recorded interop: the clients that ran the last update of the module hold importers rendered
  /// against it.
  /// The next HMR update that changes one of them stamps it, even when its output looks
  /// unchanged, and compares its interop with this value and with the graph's one. See
  /// `mark_hmr_merged_modules_read_again`.
  #[cfg_attr(not(feature = "experimental"), allow(dead_code))]
  pub(super) hmr_resend_modules:
    rustc_hash::FxHashMap<rolldown_common::ModuleId, (rolldown_common::ExportsKind, bool)>,
  #[cfg(feature = "experimental")]
  pub(super) hmr_render_cache: crate::hmr::render_cache::HmrRenderCache,
  pub(super) closed: bool,
}

/// What an HMR stage merged for one module, or what the graph held for a module that a failed
/// build queued.
#[cfg_attr(not(feature = "experimental"), allow(dead_code))]
pub struct HmrMergedModule {
  pub source: arcstr::ArcStr,
  /// `(exports_kind, has_lazy_export)`: the facts about a module that its importers' factories
  /// read.
  pub interop: (rolldown_common::ExportsKind, bool),
}

impl Bundler {
  pub fn new(options: BundlerOptions) -> BuildResult<Self> {
    Self::with_plugins(options, Vec::new())
  }

  pub fn with_plugins(
    options: BundlerOptions,
    plugins: Vec<SharedPluginable>,
  ) -> BuildResult<Self> {
    let bundle_factory = BundleFactory::new(crate::BundleFactoryOptions {
      bundler_options: options,
      plugins,
      session: None,
      disable_tracing_setup: true,
    })?;

    Ok(Self {
      bundle_factory,
      session: rolldown_devtools::Session::dummy(),
      cache: ScanStageCache::default(),
      lost_hmr_update: false,
      hmr_merged_modules: rustc_hash::FxHashMap::default(),
      hmr_resend_modules: rustc_hash::FxHashMap::default(),
      #[cfg(feature = "experimental")]
      hmr_render_cache: crate::hmr::render_cache::HmrRenderCache::default(),
      closed: false,
    })
  }

  pub(super) fn create_error_if_closed(&self) -> BuildResult<()> {
    if self.closed {
      Err(anyhow::anyhow!("Bundler is closed"))?;
    }
    Ok(())
  }

  // Implementation is split across multiple files:
  // - Normal build operations and lifecycle: `impl_bundler_build.rs`
  // - Getter/accessor methods: `impl_bundler_getter.rs`
  // - Incremental build methods: `impl_bundler_incremental_build.rs`
  // - HMR methods: `impl_bundler_hmr.rs`
}

fn _test_bundler() {
  fn assert_send(_foo: impl Send) {}
  let mut bundler = Bundler::new(BundlerOptions::default()).expect("Failed to create bundler");
  let write_fut = bundler.write();
  assert_send(write_fut);
  let mut bundler = Bundler::new(BundlerOptions::default()).expect("Failed to create bundler");
  let generate_fut = bundler.generate();
  assert_send(generate_fut);
}
