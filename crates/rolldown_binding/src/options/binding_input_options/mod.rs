mod binding_devtools_options;
mod binding_experimental_options;
mod binding_input_item;
mod binding_make_absolute_externals_relative;
mod binding_optimization;
mod binding_resolve_options;
mod binding_treeshake;
mod binding_watch_option;

pub mod binding_inject_import;

use binding_devtools_options::BindingDevtoolsOptions;
use binding_make_absolute_externals_relative::BindingMakeAbsoluteExternalsRelative;
use binding_optimization::BindingOptimization;
use derive_more::Debug;
use napi::Either;
use napi::bindgen_prelude::FnArgs;
use rustc_hash::FxBuildHasher;
use std::collections::HashMap;

use binding_inject_import::BindingInjectImport;
use binding_input_item::BindingInputItem;
use binding_resolve_options::BindingResolveOptions;
use binding_watch_option::BindingWatchOption;
pub use binding_watch_option::BindingWatcherFileWatcherOptions;

use super::plugin::BindingPluginOrBuiltinPlugin;
use crate::generated::binding_checks_options;
use crate::types::binding_plugin_timings::BindingPluginTimingsMeasurement;
use crate::types::binding_string_or_regex::BindingStringOrRegex;
use crate::types::preserve_entry_signatures::BindingPreserveEntrySignatures;
use crate::types::{
  binding_log::BindingLog, binding_log_level::BindingLogLevel,
  js_callback_release::UntrackedJsCallback,
};

pub type BindingOnLog = Option<UntrackedJsCallback<FnArgs<(String, BindingLog)>, ()>>;

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Default, Debug)]
pub struct BindingInputOptions<'env> {
  // Not going to be supported
  // @deprecated Use the "inlineDynamicImports" output option instead.
  // inlineDynamicImports?: boolean;

  // acorn?: Record<string, unknown>;
  // acornInjectPlugins?: (() => unknown)[] | (() => unknown);
  // cache?: false | RollupCache;
  // context?: string;
  // experimentalCacheExpiry?: number;
  #[debug(skip)]
  #[napi(
    ts_type = "Array<string | RegExp> | ((source: string, importer: string | undefined, isResolved: boolean) => boolean)"
  )]
  pub external: Option<
    Either<
      Vec<BindingStringOrRegex>,
      UntrackedJsCallback<FnArgs<(String, Option<String>, bool)>, bool>,
    >,
  >,
  pub input: Vec<BindingInputItem>,
  // makeAbsoluteExternalsRelative?: boolean | 'ifRelativeSource';
  // /** @deprecated Use the "manualChunks" output option instead. */
  // manualChunks?: ManualChunksOption;
  // maxParallelFileOps?: number;
  // /** @deprecated Use the "maxParallelFileOps" option instead. */
  // maxParallelFileReads?: number;
  // moduleContext?: ((id: string) => string | null | void) | { [id: string]: string };
  // onwarn?: WarningHandlerWithDefault;
  // perf?: boolean;
  #[napi(ts_type = "(BindingBuiltinPlugin | BindingPluginOptions)[]")]
  pub plugins: Vec<BindingPluginOrBuiltinPlugin<'env>>,
  pub resolve: Option<BindingResolveOptions>,
  // preserveEntrySignatures?: PreserveEntrySignaturesOption;
  // /** @deprecated Use the "preserveModules" output option instead. */
  // preserveModules?: boolean;
  // pub preserve_symlinks: bool,
  pub shim_missing_exports: Option<bool>,
  // strictDeprecations?: boolean;
  #[napi(ts_type = "'node' | 'browser' | 'neutral'")]
  pub platform: Option<String>,
  pub log_level: BindingLogLevel,
  #[debug(skip)]
  #[napi(ts_type = "(logLevel: 'debug' | 'warn' | 'info', log: BindingLog) => void")]
  pub on_log: BindingOnLog,
  // extra
  pub cwd: String,
  // pub builtins: BuiltinsOptions,
  pub treeshake: Option<binding_treeshake::BindingTreeshake>,

  pub module_types: Option<HashMap<String, String, FxBuildHasher>>,
  pub define: Option<Vec<(/* Target to be replaced */ String, /* Replacement */ String)>>,
  pub drop_labels: Option<Vec<String>>,
  pub inject: Option<Vec<BindingInjectImport>>,
  pub experimental: Option<binding_experimental_options::BindingExperimentalOptions>,
  pub profiler_names: Option<bool>,
  #[debug(skip)]
  pub transform: Option<oxc_transform_napi::TransformOptions>,
  pub watch: Option<BindingWatchOption>,
  pub keep_names: Option<bool>,
  pub checks: Option<binding_checks_options::BindingChecksOptions>,
  /// Asked for while the build is closing, so what it returns includes `closeBundle`.
  #[debug(skip)]
  #[napi(ts_type = "undefined | (() => BindingPluginTimingsMeasurement)")]
  pub plugin_timings: Option<UntrackedJsCallback<(), BindingPluginTimingsMeasurement>>,
  pub make_absolute_externals_relative: Option<BindingMakeAbsoluteExternalsRelative>,
  pub devtools: Option<BindingDevtoolsOptions>,
  #[debug(skip)]
  #[napi(ts_type = "() => void")]
  pub invalidate_js_side_cache: Option<UntrackedJsCallback>,
  /// Runs consecutive JS `resolveId` hooks in one crossing. See `js_hook_batcher.rs`.
  #[debug(skip)]
  #[napi(
    ts_type = "(ids: number[], ctxs: BindingPluginContext[], specifier: string, importer: Nullable<string>, options: BindingHookResolveIdExtraArgs) => MaybePromise<VoidNullable<{ index: number, output?: BindingHookResolveIdOutput, error?: unknown }>>"
  )]
  pub batch_resolve_id: Option<crate::options::plugin::BatchResolveIdFn>,
  /// Runs consecutive JS `load` hooks in one crossing. See `js_hook_batcher.rs`.
  #[debug(skip)]
  #[napi(
    ts_type = "(ids: number[], ctxs: BindingLoadPluginContext[], id: string, options: BindingHookLoadExtraArgs | undefined) => MaybePromise<VoidNullable<{ index: number, output?: BindingHookLoadOutput, error?: unknown }>>"
  )]
  pub batch_load: Option<crate::options::plugin::BatchLoadFn>,
  #[debug(skip)]
  #[napi(ts_type = "(moduleIds: string[] | null) => void")]
  pub reset_js_module_options: Option<UntrackedJsCallback<FnArgs<(Option<Vec<String>>,)>, ()>>,
  #[debug(skip)]
  #[napi(
    ts_type = "(moduleId: string, moduleOptionsReceipt: number | null, savedMeta: string | null, savedOwnMeta: string | null) => void"
  )]
  pub create_js_module_options:
    Option<UntrackedJsCallback<FnArgs<(String, Option<u32>, Option<String>, Option<String>)>, ()>>,
  pub preserve_entry_signatures: Option<BindingPreserveEntrySignatures>,
  pub optimization: Option<BindingOptimization>,
  pub context: Option<String>,
  pub tsconfig: Option<Either<bool, String>>,
}
