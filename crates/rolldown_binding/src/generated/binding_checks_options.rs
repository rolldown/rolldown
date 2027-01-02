// Auto-generated code, DO NOT EDIT DIRECTLY!
// To edit this generated file you have to edit `tasks/generator/src/generators/checks.rs`

#[napi_derive::napi(object, object_to_js = false)]
#[derive(Debug, Default)]
pub struct BindingChecksOptions {
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub circular_dependency: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub eval: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub missing_global_name: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub missing_name_option_for_iife_export: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub invalid_annotation: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub mixed_exports: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub unresolved_entry: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub unresolved_import: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub filename_conflict: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub module_level_directive: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub common_js_variable_in_esm: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub import_is_undefined: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub empty_import_meta: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub tolerated_transform: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub cannot_call_namespace: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub configuration_field_conflict: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub prefer_builtin_feature: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub could_not_clean_directory: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub bundler_timings: Option<napi::Either<bool, String>>,
  /// Deprecated alias for `bundlerTimings`. Rolldown uses `bundlerTimings` if both options have values.
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub plugin_timings: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub duplicate_shebang: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub unsupported_tsconfig_option: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub ineffective_dynamic_import: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub large_barrel_modules: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub sourcemap_broken: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub namespace_conflict: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub shimmed_export: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub deprecated_import_assertion: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub invalid_import_attribute: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub dropped_import_attribute: Option<napi::Either<bool, String>>,
  #[napi(ts_type = "boolean | 'warn' | 'error'")]
  pub ineffective_chunk_optimization: Option<napi::Either<bool, String>>,
}
impl TryFrom<BindingChecksOptions> for rolldown_common::ChecksOptions {
  type Error = napi::Error;
  fn try_from(value: BindingChecksOptions) -> napi::Result<Self> {
    use crate::utils::checks_severity::check_setting;
    Ok(Self {
      circular_dependency: check_setting("circularDependency", value.circular_dependency)?,
      eval: check_setting("eval", value.eval)?,
      missing_global_name: check_setting("missingGlobalName", value.missing_global_name)?,
      missing_name_option_for_iife_export: check_setting(
        "missingNameOptionForIifeExport",
        value.missing_name_option_for_iife_export,
      )?,
      invalid_annotation: check_setting("invalidAnnotation", value.invalid_annotation)?,
      mixed_exports: check_setting("mixedExports", value.mixed_exports)?,
      unresolved_entry: check_setting("unresolvedEntry", value.unresolved_entry)?,
      unresolved_import: check_setting("unresolvedImport", value.unresolved_import)?,
      filename_conflict: check_setting("filenameConflict", value.filename_conflict)?,
      module_level_directive: check_setting("moduleLevelDirective", value.module_level_directive)?,
      common_js_variable_in_esm: check_setting(
        "commonJsVariableInEsm",
        value.common_js_variable_in_esm,
      )?,
      import_is_undefined: check_setting("importIsUndefined", value.import_is_undefined)?,
      empty_import_meta: check_setting("emptyImportMeta", value.empty_import_meta)?,
      tolerated_transform: check_setting("toleratedTransform", value.tolerated_transform)?,
      cannot_call_namespace: check_setting("cannotCallNamespace", value.cannot_call_namespace)?,
      configuration_field_conflict: check_setting(
        "configurationFieldConflict",
        value.configuration_field_conflict,
      )?,
      prefer_builtin_feature: check_setting("preferBuiltinFeature", value.prefer_builtin_feature)?,
      could_not_clean_directory: check_setting(
        "couldNotCleanDirectory",
        value.could_not_clean_directory,
      )?,
      bundler_timings: check_setting("bundlerTimings", value.bundler_timings)?,
      plugin_timings: check_setting("pluginTimings", value.plugin_timings)?,
      duplicate_shebang: check_setting("duplicateShebang", value.duplicate_shebang)?,
      unsupported_tsconfig_option: check_setting(
        "unsupportedTsconfigOption",
        value.unsupported_tsconfig_option,
      )?,
      ineffective_dynamic_import: check_setting(
        "ineffectiveDynamicImport",
        value.ineffective_dynamic_import,
      )?,
      large_barrel_modules: check_setting("largeBarrelModules", value.large_barrel_modules)?,
      sourcemap_broken: check_setting("sourcemapBroken", value.sourcemap_broken)?,
      namespace_conflict: check_setting("namespaceConflict", value.namespace_conflict)?,
      shimmed_export: check_setting("shimmedExport", value.shimmed_export)?,
      deprecated_import_assertion: check_setting(
        "deprecatedImportAssertion",
        value.deprecated_import_assertion,
      )?,
      invalid_import_attribute: check_setting(
        "invalidImportAttribute",
        value.invalid_import_attribute,
      )?,
      dropped_import_attribute: check_setting(
        "droppedImportAttribute",
        value.dropped_import_attribute,
      )?,
      ineffective_chunk_optimization: check_setting(
        "ineffectiveChunkOptimization",
        value.ineffective_chunk_optimization,
      )?,
    })
  }
}
