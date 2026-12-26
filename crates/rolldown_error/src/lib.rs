mod build_diagnostic;
mod generated;
mod types;
mod utils;

pub type BuildResult<T> = Result<T, BatchedBuildDiagnostic>;
pub type SingleBuildResult<T> = std::result::Result<T, BuildDiagnostic>;

pub use crate::{
  build_diagnostic::consolidate_diagnostics,
  build_diagnostic::diagnostic::{
    Diagnostic, DiagnosticPrimaryLocation, RenderedDiagnostic, stderr_supports_color,
  },
  build_diagnostic::events::DiagnosableArcstr,
  build_diagnostic::events::ambiguous_external_namespace::AmbiguousExternalNamespaceModule,
  build_diagnostic::events::bundler_initialize_error::BundlerInitializeError,
  build_diagnostic::events::commonjs_variable_in_esm::{CjsExportSpan, EsmSyntaxSpan},
  build_diagnostic::events::empty_import_meta::EmptyImportMetaKind,
  build_diagnostic::events::external_module_conflict::ExternalModuleConflictImporter,
  build_diagnostic::events::ineffective_chunk_optimization::{ChunkCycleEdge, ChunkCycleEdgeKind},
  build_diagnostic::events::invalid_import_attribute::InvalidImportAttributeKind,
  build_diagnostic::events::invalid_option::InvalidOptionType,
  build_diagnostic::events::namespace_conflict::NamespaceConflictExporter,
  build_diagnostic::events::plugin_error::CausedPlugin,
  build_diagnostic::events::plugin_timings::{
    PluginTiming, PluginTimingKind, PluginTimings, PluginTimingsMeasurement,
  },
  build_diagnostic::events::require_tla::{ImportChainNote, RequireTla},
  build_diagnostic::events::resolve_error::DiagnosableResolveError,
  build_diagnostic::events::unloadable_dependency::UnloadableDependencyContext,
  build_diagnostic::{BatchedBuildDiagnostic, BuildDiagnostic, Diagnostics, Severity},
  generated::event_kind_switcher::EventKindSwitcher,
  types::diagnostic_options::DiagnosticOptions,
  types::event_kind::EventKind,
  utils::ResultExt,
  utils::downcast_napi_error_diagnostics,
  utils::filter_out_disabled_diagnostics,
  utils::promote_warnings_to_errors,
  utils::resolve_error_to_message,
};

fn _usage_should_able_to_auto_convert_outside_errors() -> BuildResult<()> {
  let _: usize = 0u32.try_into().map_err_to_unhandleable()?;
  Ok(())
}

fn _assert_build_error_send_sync() {
  fn assert_send_sync<T: Send + Sync>() {}
  assert_send_sync::<BuildDiagnostic>();
}
