use std::sync::Arc;

use arcstr::ArcStr;
use futures::future::join_all;
use oxc_index::{IndexVec, index_vec};
use rolldown_common::{
  ImportAttributes, ImportKind, ImportRecordIdx, ImportRecordMeta, ModuleDefFormat, ModuleId,
  NormalizedBundlerOptions, RUNTIME_MODULE_KEY, RawImportRecord, ResolvedId,
};
use rolldown_error::{
  BuildDiagnostic, BuildResult, DiagnosableArcstr, DiagnosticOptions, EventKind,
};
use rolldown_fs::FileSystem;
use rolldown_plugin::{
  __inner::{infer_module_def_format, resolve_id_check_external, resolve_id_check_external_sync},
  PluginDriver, SharedPluginDriver,
};
use rolldown_resolver::{ResolveError, Resolver};
use rolldown_utils::{
  ecmascript,
  rayon::{IntoParallelRefIterator, ParallelIterator},
  url::clean_url,
};
use rustc_hash::FxHashMap;

use crate::{SharedOptions, SharedResolver};

#[tracing::instrument(skip_all, fields(CONTEXT_hook_resolve_id_trigger = "automatic"))]
pub async fn resolve_id<Fs: FileSystem>(
  bundle_options: &NormalizedBundlerOptions,
  resolver: &Resolver<Fs>,
  plugin_driver: &PluginDriver,
  importer: &ResolvedId,
  specifier: &str,
  kind: ImportKind,
  attributes: &ImportAttributes,
) -> anyhow::Result<Result<ResolvedId, ResolveError>> {
  // Check runtime module
  if specifier == RUNTIME_MODULE_KEY {
    return Ok(Ok(ResolvedId {
      id: ModuleId::new(specifier),
      module_def_format: ModuleDefFormat::EsmMjs,
      ..Default::default()
    }));
  }

  resolve_id_check_external(
    resolver,
    plugin_driver,
    specifier,
    Some(&importer.id),
    false,
    kind,
    None,
    Arc::default(),
    false,
    bundle_options,
    attributes,
    Some(importer.id.raw_id()),
    &importer.attributes,
  )
  .await
}

/// Reads the `package.json` of a reused resolution again, and the module format that its `type`
/// field gives. The resolution keeps what its hooks decided, but the file can change after it. A
/// `package.json` that no longer exists gives `None`. A `package.json` that cannot be read or
/// parsed keeps the data of the last read. See internal-docs/cache/implementation.md.
pub fn refresh_package_json<Fs: FileSystem>(
  resolved_id: &mut ResolvedId,
  resolver: &Resolver<Fs>,
  fs: &Fs,
) {
  let Some(old) = resolved_id.package_json.clone() else {
    return;
  };
  // `metadata` also sees a file inside a Yarn PnP zip archive.
  let package_json = if matches!(fs.metadata(old.realpath()), Ok(metadata) if metadata.is_file()) {
    let Ok(package_json) = resolver.try_get_package_json_or_create(old.realpath()) else {
      return;
    };
    Some(package_json)
  } else {
    None
  };
  // A `resolveId` hook gives a format inferred from the whole id, and Rolldown's resolver gives
  // one inferred from the id without `?query` and `#fragment`. Infer it again the same way. A
  // format that neither gives, such as the one of the runtime module, stays. When both give it,
  // the whole id is used. So an id with a query from Rolldown's resolver that started as
  // `Unknown` stays `Unknown` after a `type` field is added.
  let raw_id = resolved_id.id.raw_id();
  let format = resolved_id.module_def_format;
  if infer_module_def_format(raw_id, Some(&old)) == format {
    resolved_id.module_def_format = infer_module_def_format(raw_id, package_json.as_ref());
  } else if infer_module_def_format(clean_url(raw_id), Some(&old)) == format {
    resolved_id.module_def_format =
      infer_module_def_format(clean_url(raw_id), package_json.as_ref());
  }
  resolved_id.package_json = package_json;
}

#[inline]
pub fn is_builtin_virtual_resolve(specifier: &str, importer: &str) -> bool {
  specifier.starts_with("data:")
    || specifier.starts_with("@oxc-project/runtime/helpers/")
    || importer.starts_with('\0')
}

fn resolve_id_sync<Fs: FileSystem>(
  bundle_options: &NormalizedBundlerOptions,
  resolver: &Resolver<Fs>,
  importer: &ResolvedId,
  specifier: &str,
  kind: ImportKind,
  attributes: &ImportAttributes,
) -> Result<ResolvedId, ResolveError> {
  if specifier == RUNTIME_MODULE_KEY {
    return Ok(ResolvedId {
      id: ModuleId::new(specifier),
      module_def_format: ModuleDefFormat::EsmMjs,
      ..Default::default()
    });
  }

  resolve_id_check_external_sync(
    resolver,
    specifier,
    false,
    kind,
    bundle_options,
    attributes,
    Some(importer.id.raw_id()),
  )
}

#[expect(clippy::too_many_arguments)]
pub(super) fn handle_resolved_result(
  self_resolved_id: &ResolvedId,
  options: &NormalizedBundlerOptions,
  specifier: &str,
  attributes: &ImportAttributes,
  meta: ImportRecordMeta,
  span: oxc::span::Span,
  source: &ArcStr,
  resolved_id: &Result<ResolvedId, ResolveError>,
  warnings: &mut Vec<BuildDiagnostic>,
  build_errors: &mut Vec<BuildDiagnostic>,
) -> Option<ResolvedId> {
  match resolved_id {
    Ok(info) => Some(info.clone()),
    Err(e) => match e {
      ResolveError::NotFound(..) => {
        if !meta.contains(ImportRecordMeta::InTryCatchBlock) {
          if ecmascript::is_path_like_specifier(specifier) {
            build_errors.push(BuildDiagnostic::resolve_error(
              source.clone(),
              self_resolved_id.id.as_arc_str().clone(),
              diagnosable_importee_parts(specifier, meta, span),
              "Module not found.".into(),
              EventKind::UnresolvedImport,
              None,
            ));
          } else {
            let help = if specifier.starts_with("virtual:") {
              Some(r#"The id starts with "virtual:", which by convention denotes a virtual module that is expected to be resolved by a plugin. Make sure the plugin that should provide it is registered and resolves the id in its `resolveId` hook."#.to_string())
            } else {
              matches!(options.platform, rolldown_common::Platform::Neutral).then(|| {
                r#"The "main" field here was ignored. Main fields must be configured explicitly when using the "neutral" platform."#.to_string()
              })
            };
            warnings.push(
              BuildDiagnostic::resolve_error(
                source.clone(),
                self_resolved_id.id.as_arc_str().clone(),
                diagnosable_importee_parts(specifier, meta, span),
                "Module not found, treating it as an external dependency".into(),
                EventKind::UnresolvedImport,
                help,
              )
              .with_severity_warning(),
            );
          }
        }
        Some(
          ResolvedId {
            id: ModuleId::new(specifier),
            external: true.into(),
            attributes: attributes.clone(),
            ..Default::default()
          }
          .finalize_attributes(options.experimental.is_import_attributes_enabled()),
        )
      }
      ResolveError::MatchedAliasNotFound(..) => {
        build_errors.push(BuildDiagnostic::resolve_error(
          source.clone(),
          self_resolved_id.id.as_arc_str().clone(),
          diagnosable_importee_parts(specifier, meta, span),
          format!("Matched alias not found for '{specifier}'"),
          EventKind::ResolveError,
          Some("Maybe you expected `resolve.alias` to call other plugins resolveId hook? see the docs https://rolldown.rs/reference/InputOptions.resolve#alias for more details".to_string()),
        ));
        None
      }
      e => {
        let diagnostic_opts = DiagnosticOptions { cwd: options.cwd.clone() };
        build_errors.push(BuildDiagnostic::resolve_error(
          source.clone(),
          self_resolved_id.id.as_arc_str().clone(),
          diagnosable_importee_parts(specifier, meta, span),
          rolldown_error::resolve_error_to_message(e, &diagnostic_opts),
          EventKind::ResolveError,
          None,
        ));
        None
      }
    },
  }
}

#[expect(clippy::too_many_arguments)]
fn resolve_single_dependency_sync<Fs: FileSystem>(
  self_resolved_id: &ResolvedId,
  options: &NormalizedBundlerOptions,
  resolver: &Resolver<Fs>,
  specifier: &str,
  kind: ImportKind,
  attributes: &ImportAttributes,
  meta: ImportRecordMeta,
  span: oxc::span::Span,
  source: &ArcStr,
  warnings: &mut Vec<BuildDiagnostic>,
  build_errors: &mut Vec<BuildDiagnostic>,
) -> Option<ResolvedId> {
  let res = resolve_id_sync(options, resolver, self_resolved_id, specifier, kind, attributes);
  handle_resolved_result(
    self_resolved_id,
    options,
    specifier,
    attributes,
    meta,
    span,
    source,
    &res,
    warnings,
    build_errors,
  )
}

/// Resolve large batches of deferred barrel imports in parallel, keeping diagnostics in record order.
pub(super) fn resolve_deferred_ids<'a, Fs: FileSystem>(
  indices: &'a [ImportRecordIdx],
  record: impl Fn(ImportRecordIdx) -> (&'a str, ImportKind, &'a ImportAttributes) + Sync + Send + 'a,
  importer: &'a ResolvedId,
  options: &'a NormalizedBundlerOptions,
  resolver: &'a Resolver<Fs>,
) -> impl Iterator<Item = (ImportRecordIdx, Result<ResolvedId, ResolveError>)> + 'a {
  let resolve = move |&idx: &ImportRecordIdx| {
    let (specifier, kind, attributes) = record(idx);
    (idx, resolve_id_sync(options, resolver, importer, specifier, kind, attributes))
  };
  if indices.len() >= 256 {
    itertools::Either::Left(indices.par_iter().map(resolve).collect::<Vec<_>>().into_iter())
  } else {
    itertools::Either::Right(indices.iter().map(resolve))
  }
}

/// Resolves only non-`ImportKind::Import` records for a deferred lazy-barrel module,
/// leaving `ImportKind::Import` slots as `None` to be resolved lazily on demand.
pub fn resolve_non_import_dependencies_sync<Fs: FileSystem>(
  self_resolved_id: &ResolvedId,
  options: &SharedOptions,
  resolver: &SharedResolver<Fs>,
  dependencies: &IndexVec<ImportRecordIdx, RawImportRecord>,
  source: &ArcStr,
  warnings: &mut Vec<BuildDiagnostic>,
) -> BuildResult<IndexVec<ImportRecordIdx, Option<ResolvedId>>> {
  if dependencies.iter().all(|dep| dep.kind == ImportKind::Import) {
    return Ok(index_vec![None; dependencies.len()]);
  }
  let mut ret = IndexVec::with_capacity(dependencies.len());
  let mut build_errors = Vec::new();
  for dep in dependencies {
    if dep.kind == ImportKind::Import {
      ret.push(None);
      continue;
    }
    let resolved = resolve_single_dependency_sync(
      self_resolved_id,
      options,
      resolver,
      dep.module_request.as_str(),
      dep.kind,
      &dep.attributes,
      dep.meta,
      dep.state.span,
      source,
      warnings,
      &mut build_errors,
    );
    ret.push(resolved);
  }
  if build_errors.is_empty() { Ok(ret) } else { Err(build_errors.into()) }
}

pub fn resolve_dependencies_sync<Fs: FileSystem>(
  self_resolved_id: &ResolvedId,
  options: &SharedOptions,
  resolver: &SharedResolver<Fs>,
  dependencies: &IndexVec<ImportRecordIdx, RawImportRecord>,
  source: &ArcStr,
  warnings: &mut Vec<BuildDiagnostic>,
) -> BuildResult<IndexVec<ImportRecordIdx, ResolvedId>> {
  let len = dependencies.len();
  if len == 0 {
    return Ok(IndexVec::default());
  }

  let resolve = |dep: &RawImportRecord| {
    resolve_id_sync(
      options,
      resolver,
      self_resolved_id,
      dep.module_request.as_str(),
      dep.kind,
      &dep.attributes,
    )
  };
  let mut ret = IndexVec::with_capacity(len);
  let mut build_errors = Vec::new();
  let mut record = |dep: &RawImportRecord, result: &Result<ResolvedId, ResolveError>| {
    if let Some(id) = handle_resolved_result(
      self_resolved_id,
      options,
      dep.module_request.as_str(),
      &dep.attributes,
      dep.meta,
      dep.state.span,
      source,
      result,
      warnings,
      &mut build_errors,
    ) {
      ret.push(id);
    }
  };

  if len <= 8 {
    let mut unique: Vec<(&RawImportRecord, Result<ResolvedId, ResolveError>)> =
      Vec::with_capacity(len);
    for dep in dependencies {
      if let Some((_, result)) = unique.iter().find(|(prior, _)| {
        prior.module_request == dep.module_request
          && prior.kind == dep.kind
          && prior.attributes == dep.attributes
      }) {
        record(dep, result);
      } else {
        let result = resolve(dep);
        record(dep, &result);
        unique.push((dep, result));
      }
    }
    return if build_errors.is_empty() { Ok(ret) } else { Err(build_errors.into()) };
  }

  let mut dedup_map: FxHashMap<(&str, ImportKind, &ImportAttributes), usize> =
    FxHashMap::with_capacity_and_hasher(len, rustc_hash::FxBuildHasher);
  let mut unique_indices: Vec<ImportRecordIdx> = Vec::with_capacity(len);
  let mut dep_to_unique: Vec<usize> = Vec::with_capacity(len);
  for (idx, item) in dependencies.iter_enumerated() {
    let key = (item.module_request.as_str(), item.kind, &item.attributes);
    let u_idx = *dedup_map.entry(key).or_insert_with(|| {
      let next = unique_indices.len();
      unique_indices.push(idx);
      next
    });
    dep_to_unique.push(u_idx);
  }

  let resolve_index = |&idx: &ImportRecordIdx| resolve(&dependencies[idx]);
  let unique_results: Vec<_> = if unique_indices.len() >= 32 {
    unique_indices.par_iter().map(resolve_index).collect()
  } else {
    unique_indices.iter().map(resolve_index).collect()
  };
  for (dep, &idx) in dependencies.iter().zip(&dep_to_unique) {
    record(dep, &unique_results[idx]);
  }

  if build_errors.is_empty() { Ok(ret) } else { Err(build_errors.into()) }
}

pub async fn resolve_dependencies<Fs: FileSystem>(
  self_resolved_id: &ResolvedId,
  options: &SharedOptions,
  resolver: &SharedResolver<Fs>,
  plugin_driver: &SharedPluginDriver,
  dependencies: &IndexVec<ImportRecordIdx, RawImportRecord>,
  source: ArcStr,
  warnings: &mut Vec<BuildDiagnostic>,
) -> BuildResult<IndexVec<ImportRecordIdx, ResolvedId>> {
  if dependencies.is_empty() {
    return Ok(IndexVec::default());
  }
  if (plugin_driver.has_no_resolve_hooks()
    || (plugin_driver.has_only_builtin_resolve_hooks()
      && !self_resolved_id.id.as_str().starts_with('\0')
      && !dependencies.iter().any(|d| is_builtin_virtual_resolve(d.module_request.as_str(), ""))))
    && !options.external.is_fn()
  {
    return resolve_dependencies_sync(
      self_resolved_id,
      options,
      resolver,
      dependencies,
      &source,
      warnings,
    );
  }
  // NOTE: this dedupes the identical (specifier, kind, attributes) resolve calls
  let dedup_map: FxHashMap<(&str, ImportKind, &ImportAttributes), ImportRecordIdx> = dependencies
    .iter_enumerated()
    .map(|(idx, item)| ((item.module_request.as_str(), item.kind, &item.attributes), idx))
    .collect();

  let jobs = dedup_map.values().map(|&idx| async move {
    let item = &dependencies[idx];
    let specifier = &item.module_request;
    resolve_id(
      options,
      resolver,
      plugin_driver,
      self_resolved_id,
      specifier,
      item.kind,
      &item.attributes,
    )
    .await
    .map(|id| (idx, id))
  });
  let mut sparse_results: IndexVec<ImportRecordIdx, Option<Result<ResolvedId, ResolveError>>> =
    index_vec![None; dependencies.len()];
  for result in join_all(jobs).await {
    let (idx, resolved) = result?;
    sparse_results[idx] = Some(resolved);
  }
  let resolved_results = dependencies.iter().map(|dep| {
    let repr_idx = dedup_map[&(dep.module_request.as_str(), dep.kind, &dep.attributes)];
    sparse_results[repr_idx].as_ref().expect("dedup representative should be resolved")
  });

  let mut ret = IndexVec::with_capacity(dependencies.len());
  let mut build_errors = vec![];
  for (dep, resolved_id) in dependencies.iter().zip(resolved_results) {
    if let Some(id) = handle_resolved_result(
      self_resolved_id,
      options,
      dep.module_request.as_str(),
      &dep.attributes,
      dep.meta,
      dep.state.span,
      &source,
      resolved_id,
      warnings,
      &mut build_errors,
    ) {
      ret.push(id);
    }
  }

  if build_errors.is_empty() { Ok(ret) } else { Err(build_errors.into()) }
}

/// The message names `module_request`. The span only underlines the import in source.
fn diagnosable_importee_parts(
  specifier: &str,
  meta: ImportRecordMeta,
  span: oxc::span::Span,
) -> DiagnosableArcstr {
  let text = ArcStr::from(specifier);
  if meta.contains(ImportRecordMeta::IsUnspannedImport) {
    DiagnosableArcstr::String(text)
  } else {
    DiagnosableArcstr::Span { span, text }
  }
}
