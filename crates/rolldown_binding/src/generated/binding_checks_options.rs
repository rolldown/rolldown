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
    Ok(Self {
      circular_dependency: value
        .circular_dependency
        .map(|v| crate::utils::checks_severity::either_to_check_setting("circularDependency", v))
        .transpose()?,
      eval: value
        .eval
        .map(|v| crate::utils::checks_severity::either_to_check_setting("eval", v))
        .transpose()?,
      missing_global_name: value
        .missing_global_name
        .map(|v| crate::utils::checks_severity::either_to_check_setting("missingGlobalName", v))
        .transpose()?,
      missing_name_option_for_iife_export: value
        .missing_name_option_for_iife_export
        .map(|v| {
          crate::utils::checks_severity::either_to_check_setting(
            "missingNameOptionForIifeExport",
            v,
          )
        })
        .transpose()?,
      invalid_annotation: value
        .invalid_annotation
        .map(|v| crate::utils::checks_severity::either_to_check_setting("invalidAnnotation", v))
        .transpose()?,
      mixed_exports: value
        .mixed_exports
        .map(|v| crate::utils::checks_severity::either_to_check_setting("mixedExports", v))
        .transpose()?,
      unresolved_entry: value
        .unresolved_entry
        .map(|v| crate::utils::checks_severity::either_to_check_setting("unresolvedEntry", v))
        .transpose()?,
      unresolved_import: value
        .unresolved_import
        .map(|v| crate::utils::checks_severity::either_to_check_setting("unresolvedImport", v))
        .transpose()?,
      filename_conflict: value
        .filename_conflict
        .map(|v| crate::utils::checks_severity::either_to_check_setting("filenameConflict", v))
        .transpose()?,
      module_level_directive: value
        .module_level_directive
        .map(|v| crate::utils::checks_severity::either_to_check_setting("moduleLevelDirective", v))
        .transpose()?,
      common_js_variable_in_esm: value
        .common_js_variable_in_esm
        .map(|v| crate::utils::checks_severity::either_to_check_setting("commonJsVariableInEsm", v))
        .transpose()?,
      import_is_undefined: value
        .import_is_undefined
        .map(|v| crate::utils::checks_severity::either_to_check_setting("importIsUndefined", v))
        .transpose()?,
      empty_import_meta: value
        .empty_import_meta
        .map(|v| crate::utils::checks_severity::either_to_check_setting("emptyImportMeta", v))
        .transpose()?,
      tolerated_transform: value
        .tolerated_transform
        .map(|v| crate::utils::checks_severity::either_to_check_setting("toleratedTransform", v))
        .transpose()?,
      cannot_call_namespace: value
        .cannot_call_namespace
        .map(|v| crate::utils::checks_severity::either_to_check_setting("cannotCallNamespace", v))
        .transpose()?,
      configuration_field_conflict: value
        .configuration_field_conflict
        .map(|v| {
          crate::utils::checks_severity::either_to_check_setting("configurationFieldConflict", v)
        })
        .transpose()?,
      prefer_builtin_feature: value
        .prefer_builtin_feature
        .map(|v| crate::utils::checks_severity::either_to_check_setting("preferBuiltinFeature", v))
        .transpose()?,
      could_not_clean_directory: value
        .could_not_clean_directory
        .map(|v| {
          crate::utils::checks_severity::either_to_check_setting("couldNotCleanDirectory", v)
        })
        .transpose()?,
      bundler_timings: value
        .bundler_timings
        .map(|v| crate::utils::checks_severity::either_to_check_setting("bundlerTimings", v))
        .transpose()?,
      plugin_timings: value
        .plugin_timings
        .map(|v| crate::utils::checks_severity::either_to_check_setting("pluginTimings", v))
        .transpose()?,
      duplicate_shebang: value
        .duplicate_shebang
        .map(|v| crate::utils::checks_severity::either_to_check_setting("duplicateShebang", v))
        .transpose()?,
      unsupported_tsconfig_option: value
        .unsupported_tsconfig_option
        .map(|v| {
          crate::utils::checks_severity::either_to_check_setting("unsupportedTsconfigOption", v)
        })
        .transpose()?,
      ineffective_dynamic_import: value
        .ineffective_dynamic_import
        .map(|v| {
          crate::utils::checks_severity::either_to_check_setting("ineffectiveDynamicImport", v)
        })
        .transpose()?,
      large_barrel_modules: value
        .large_barrel_modules
        .map(|v| crate::utils::checks_severity::either_to_check_setting("largeBarrelModules", v))
        .transpose()?,
      sourcemap_broken: value
        .sourcemap_broken
        .map(|v| crate::utils::checks_severity::either_to_check_setting("sourcemapBroken", v))
        .transpose()?,
      namespace_conflict: value
        .namespace_conflict
        .map(|v| crate::utils::checks_severity::either_to_check_setting("namespaceConflict", v))
        .transpose()?,
      shimmed_export: value
        .shimmed_export
        .map(|v| crate::utils::checks_severity::either_to_check_setting("shimmedExport", v))
        .transpose()?,
      deprecated_import_assertion: value
        .deprecated_import_assertion
        .map(|v| {
          crate::utils::checks_severity::either_to_check_setting("deprecatedImportAssertion", v)
        })
        .transpose()?,
      invalid_import_attribute: value
        .invalid_import_attribute
        .map(|v| {
          crate::utils::checks_severity::either_to_check_setting("invalidImportAttribute", v)
        })
        .transpose()?,
      dropped_import_attribute: value
        .dropped_import_attribute
        .map(|v| {
          crate::utils::checks_severity::either_to_check_setting("droppedImportAttribute", v)
        })
        .transpose()?,
      ineffective_chunk_optimization: value
        .ineffective_chunk_optimization
        .map(|v| {
          crate::utils::checks_severity::either_to_check_setting("ineffectiveChunkOptimization", v)
        })
        .transpose()?,
    })
  }
}
