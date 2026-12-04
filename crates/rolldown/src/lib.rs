mod ast_scanner;
mod bundle;
mod bundler;
mod bundler_builder;
mod chunk_graph;
mod ecmascript;
mod esm_init_obligations;
mod hmr;
mod module_finalizers;
mod module_loader;
mod persistent_cache;
mod stages;
mod type_alias;
mod types;
mod utils;
use std::sync::Arc;

use rolldown_resolver::Resolver;

pub(crate) type SharedResolver<Fs> = Arc<Resolver<Fs>>;
pub(crate) type SharedOptions = SharedNormalizedBundlerOptions;

pub use crate::{
  bundle::{
    bundle::Bundle,
    bundle_factory::{BundleFactory, BundleFactoryOptions},
    bundle_handle::BundleHandle,
  },
  bundler::Bundler,
  bundler_builder::BundlerBuilder,
  types::{bundle_output::BundleOutput, bundler_config::BundlerConfig},
};

pub use crate::utils::build_activity::{
  has_active_build, notify_memory_released, set_asts_dropped_hook, set_memory_released_hook,
};
pub use crate::utils::defer_drop::{
  spawn_drop as spawn_deferred_drop, spawn_job as spawn_deferred_job,
};
pub use crate::utils::emit_warnings::{
  EmittedScanWarnings, HmrScanWarningsOutcome, ScanWarningsMode, emit_warnings,
};
pub use rolldown_common::bundler_options::*;

pub use rolldown_resolver::ResolveOptions;

pub use rolldown_plugin as plugin;

#[cfg(feature = "testing")]
pub use crate::utils::determine_minify_internal_exports_default;

#[cfg(all(feature = "testing", feature = "experimental"))]
pub use crate::hmr::render_cache::RenderCacheHits;
