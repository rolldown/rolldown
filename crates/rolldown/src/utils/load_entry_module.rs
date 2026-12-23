use std::sync::Arc;

use crate::SharedResolver;
use crate::utils::resolve_id::resolve_id;
use rolldown_common::{
  ImportAttributes, ImportKind, ModuleIdParts, NormalizedBundlerOptions, ResolvedId,
  split_module_id,
};
use rolldown_error::ResultExt;
use rolldown_error::{BuildDiagnostic, SingleBuildResult};
use rolldown_fs::FileSystem;
use rolldown_plugin::SharedPluginDriver;
use rolldown_resolver::ResolveError;

pub async fn load_entry_module<Fs: FileSystem>(
  options: &NormalizedBundlerOptions,
  resolver: &SharedResolver<Fs>,
  plugin_driver: &SharedPluginDriver,
  id: &str,
  importer: Option<&str>,
) -> SingleBuildResult<ResolvedId> {
  // The importer's id carries its phase and its attributes.
  let importer_parts = importer.map(|importer| {
    if options.experimental.is_import_attributes_enabled() {
      split_module_id(importer)
    } else {
      ModuleIdParts::ignoring_attributes(importer)
    }
  });
  let result = resolve_id(
    resolver,
    plugin_driver,
    id,
    importer,
    true,
    ImportKind::Import,
    None,
    Arc::default(),
    true,
    &ImportAttributes::default(),
    importer_parts.as_ref().map(|parts| parts.raw_id),
    importer_parts.as_ref().map_or(&ImportAttributes::default(), |parts| &parts.attributes),
    importer_parts.as_ref().is_some_and(|parts| parts.source_phase),
    None,
  )
  .await?;

  match result {
    Ok(result) => {
      let result = result.finalize_attributes(options.experimental.is_import_attributes_enabled());
      if result.external.is_external() {
        Err(BuildDiagnostic::entry_cannot_be_external(result.id.as_str()))
      } else {
        Ok(result)
      }
    }
    Err(e) => match e {
      ResolveError::NotFound(_) => Err(BuildDiagnostic::unresolved_entry(id, None)),
      ResolveError::PackagePathNotExported {
        subpath: _,
        package_path: _,
        package_json_path: _,
        conditions: _,
      } => Err(BuildDiagnostic::unresolved_entry(id, Some(e))),
      ResolveError::TsconfigNotFound(_)
      | ResolveError::TsconfigSelfReference(_)
      | ResolveError::TsconfigCircularExtend(_)
      | ResolveError::TsconfigLoadFailed { .. } => Err(BuildDiagnostic::tsconfig_error(e)),
      _ => Err(e).map_err_to_unhandleable()?,
    },
  }
}
