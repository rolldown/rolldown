// Auto-generated code, DO NOT EDIT DIRECTLY!
// To edit this generated file you have to edit `tasks/generator/src/generators/checks.rs`

#[cfg(feature = "deserialize_bundler_options")]
use schemars::JsonSchema;
#[cfg(feature = "deserialize_bundler_options")]
use serde::Deserialize;
#[derive(Default, Debug, Clone)]
#[cfg_attr(
  feature = "deserialize_bundler_options",
  derive(Deserialize, JsonSchema),
  serde(rename_all = "camelCase", deny_unknown_fields)
)]
pub struct ChecksOptions {
  pub circular_dependency: Option<crate::CheckSetting>,
  pub eval: Option<crate::CheckSetting>,
  pub missing_global_name: Option<crate::CheckSetting>,
  pub missing_name_option_for_iife_export: Option<crate::CheckSetting>,
  pub invalid_annotation: Option<crate::CheckSetting>,
  pub mixed_exports: Option<crate::CheckSetting>,
  pub unresolved_entry: Option<crate::CheckSetting>,
  pub unresolved_import: Option<crate::CheckSetting>,
  pub filename_conflict: Option<crate::CheckSetting>,
  pub module_level_directive: Option<crate::CheckSetting>,
  pub common_js_variable_in_esm: Option<crate::CheckSetting>,
  pub import_is_undefined: Option<crate::CheckSetting>,
  pub empty_import_meta: Option<crate::CheckSetting>,
  pub tolerated_transform: Option<crate::CheckSetting>,
  pub cannot_call_namespace: Option<crate::CheckSetting>,
  pub configuration_field_conflict: Option<crate::CheckSetting>,
  pub prefer_builtin_feature: Option<crate::CheckSetting>,
  pub could_not_clean_directory: Option<crate::CheckSetting>,
  pub bundler_timings: Option<crate::CheckSetting>,
  /// Deprecated alias for `bundlerTimings`. Rolldown uses `bundlerTimings` if both options have values.
  pub plugin_timings: Option<crate::CheckSetting>,
  pub duplicate_shebang: Option<crate::CheckSetting>,
  pub unsupported_tsconfig_option: Option<crate::CheckSetting>,
  pub ineffective_dynamic_import: Option<crate::CheckSetting>,
  pub large_barrel_modules: Option<crate::CheckSetting>,
  pub sourcemap_broken: Option<crate::CheckSetting>,
  pub namespace_conflict: Option<crate::CheckSetting>,
  pub shimmed_export: Option<crate::CheckSetting>,
  pub deprecated_import_assertion: Option<crate::CheckSetting>,
  pub invalid_import_attribute: Option<crate::CheckSetting>,
  pub dropped_import_attribute: Option<crate::CheckSetting>,
  pub ineffective_chunk_optimization: Option<crate::CheckSetting>,
}
/// The enabled checks and the subset that should fail the build.
impl From<ChecksOptions>
  for (rolldown_error::EventKindSwitcher, rolldown_error::EventKindSwitcher)
{
  fn from(value: ChecksOptions) -> Self {
    use crate::CheckSetting;
    use rolldown_error::EventKindSwitcher;
    let mut checks = EventKindSwitcher::all();
    let mut error_checks = EventKindSwitcher::empty();
    let mut set = |kind, setting| {
      checks.set(kind, setting != CheckSetting::Off);
      error_checks.set(kind, setting == CheckSetting::Error);
    };
    set(
      EventKindSwitcher::CircularDependency,
      value.circular_dependency.unwrap_or(CheckSetting::Off),
    );
    set(EventKindSwitcher::Eval, value.eval.unwrap_or(CheckSetting::Warn));
    set(
      EventKindSwitcher::MissingGlobalName,
      value.missing_global_name.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::MissingNameOptionForIifeExport,
      value.missing_name_option_for_iife_export.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::InvalidAnnotation,
      value.invalid_annotation.unwrap_or(CheckSetting::Warn),
    );
    set(EventKindSwitcher::MixedExports, value.mixed_exports.unwrap_or(CheckSetting::Warn));
    set(EventKindSwitcher::UnresolvedEntry, value.unresolved_entry.unwrap_or(CheckSetting::Warn));
    set(EventKindSwitcher::UnresolvedImport, value.unresolved_import.unwrap_or(CheckSetting::Warn));
    set(EventKindSwitcher::FilenameConflict, value.filename_conflict.unwrap_or(CheckSetting::Warn));
    set(
      EventKindSwitcher::ModuleLevelDirective,
      value.module_level_directive.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::CommonJsVariableInEsm,
      value.common_js_variable_in_esm.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::ImportIsUndefined,
      value.import_is_undefined.unwrap_or(CheckSetting::Warn),
    );
    set(EventKindSwitcher::EmptyImportMeta, value.empty_import_meta.unwrap_or(CheckSetting::Warn));
    set(
      EventKindSwitcher::ToleratedTransform,
      value.tolerated_transform.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::CannotCallNamespace,
      value.cannot_call_namespace.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::ConfigurationFieldConflict,
      value.configuration_field_conflict.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::PreferBuiltinFeature,
      value.prefer_builtin_feature.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::CouldNotCleanDirectory,
      value.could_not_clean_directory.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::PluginTimings,
      value.bundler_timings.or(value.plugin_timings).unwrap_or(CheckSetting::Warn),
    );
    set(EventKindSwitcher::DuplicateShebang, value.duplicate_shebang.unwrap_or(CheckSetting::Warn));
    set(
      EventKindSwitcher::UnsupportedTsconfigOption,
      value.unsupported_tsconfig_option.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::IneffectiveDynamicImport,
      value.ineffective_dynamic_import.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::LargeBarrelModules,
      value.large_barrel_modules.unwrap_or(CheckSetting::Warn),
    );
    set(EventKindSwitcher::SourcemapBroken, value.sourcemap_broken.unwrap_or(CheckSetting::Warn));
    set(
      EventKindSwitcher::NamespaceConflict,
      value.namespace_conflict.unwrap_or(CheckSetting::Warn),
    );
    set(EventKindSwitcher::ShimmedExport, value.shimmed_export.unwrap_or(CheckSetting::Warn));
    set(
      EventKindSwitcher::DeprecatedImportAssertion,
      value.deprecated_import_assertion.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::InvalidImportAttribute,
      value.invalid_import_attribute.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::DroppedImportAttribute,
      value.dropped_import_attribute.unwrap_or(CheckSetting::Warn),
    );
    set(
      EventKindSwitcher::IneffectiveChunkOptimization,
      value.ineffective_chunk_optimization.unwrap_or(CheckSetting::Warn),
    );
    (checks, error_checks)
  }
}
