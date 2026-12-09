#![expect(clippy::print_stderr)]
// Allow type complexity rule, because NAPI-RS requires the direct types to generate the TypeScript definitions.
#![allow(clippy::type_complexity)]
// Due to the bound of NAPI-RS, we need to use `String` though we only need `&str`.
#![allow(clippy::needless_pass_by_value)]
// Most of transmute are just change the lifetime `'a` to `'static`., the annotation, e.g.
//
// BindingTransformPluginContext::new(unsafe {
//   std::mem::transmute::<
//     &rolldown_plugin::TransformPluginContext<'_>,
//     &rolldown_plugin::TransformPluginContext<'_>,
//   >(ctx)
// }),
// Looks redundant
#![allow(clippy::missing_transmute_annotations)]
// NAPI-RS requires `std::collections::HashMap`/`HashSet` to generate the TypeScript definitions,
// so the whole binding crate opts out of the `FxHashMap`/`FxHashSet` type ban (the hasher is
// already `FxBuildHasher` at every use site).
#![allow(clippy::disallowed_types)]

pub mod async_runtime;

// `use_mimalloc` is set by `build.rs`.
#[cfg(all(use_mimalloc, not(feature = "tracking_allocator")))]
#[global_allocator]
static ALLOC: mimalloc_safe::MiMalloc = mimalloc_safe::MiMalloc;

// Same mimalloc, wrapped with allocation counters. The counters are read
// through `getNativeMemoryStats()` in `native_memory.rs`; the cfg there must
// stay in sync with this one.
#[cfg(all(use_mimalloc, feature = "tracking_allocator"))]
#[global_allocator]
static ALLOC: rolldown_tracking_allocator::TrackingAllocator =
  rolldown_tracking_allocator::TrackingAllocator;

#[cfg(all(target_family = "wasm", not(rolldown_wasi_threads)))]
mod wasm_allocator;
#[cfg(all(target_family = "wasm", not(rolldown_wasi_threads)))]
#[global_allocator]
static ALLOC: wasm_allocator::WasmAllocator = wasm_allocator::WasmAllocator;

pub mod binding_bundler;
pub mod binding_dev_engine;
pub mod binding_dev_options;
pub mod binding_watcher_bundler;
pub mod classic_bundler;
mod generated;
pub mod memory_reclaim;
pub mod native_memory;
pub mod options;
pub mod transform;
pub mod transform_cache;
pub mod types;
pub mod utils;
pub mod watcher;

// --- External NAPI-RS dependencies ---
pub use notify_napi;
pub use oxc_parser_napi;
pub use oxc_resolver_napi;

#[napi_derive::module_init]
fn init() {
  // First, so a panic in the steps below also prints the banner.
  // The published binding is stripped; its debug info ships separately.
  // See internal-docs/panic-symbolication/implementation.md
  #[cfg(not(feature = "disable_panic_hook"))]
  {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
      eprintln!("Rolldown panicked. This is a bug in Rolldown, not your code.");
      default_hook(info);
      eprintln!(
        "\nPlease report this issue at: https://github.com/rolldown/rolldown/issues/new?template=panic_report.yml"
      );
    }));
  }

  // The binding loads on the JS thread.
  rolldown_utils::js_thread::mark();
  #[cfg(not(target_family = "wasm"))]
  crate::memory_reclaim::init();
  crate::async_runtime::install_async_runtime_backend();
}
