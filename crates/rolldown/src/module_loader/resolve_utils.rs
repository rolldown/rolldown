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

pub fn resolve_id_sync<Fs: FileSystem>(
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
pub fn resolve_single_dependency_sync<Fs: FileSystem>(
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

  let mut ret = IndexVec::with_capacity(len);
  let mut build_errors = Vec::new();

  // Fast inline linear-dedup path for typical modules (<= 8 imports): zero HashMap,
  // zero auxiliary IndexVec, and zero async state-machine allocations.
  if len <= 8 {
    let mut raw_results: Vec<Result<ResolvedId, ResolveError>> = Vec::with_capacity(len);
    for (i, dep) in dependencies.iter().enumerate() {
      let mut dup_idx = None;
      for (j, prev) in dependencies.raw[..i].iter().enumerate() {
        if prev.module_request == dep.module_request
          && prev.kind == dep.kind
          && prev.attributes == dep.attributes
        {
          dup_idx = Some(j);
          break;
        }
      }
      if let Some(j) = dup_idx {
        let resolved = handle_resolved_result(
          self_resolved_id,
          options,
          dep.module_request.as_str(),
          &dep.attributes,
          dep.meta,
          dep.state.span,
          source,
          &raw_results[j],
          warnings,
          &mut build_errors,
        );
        // Push placeholder Only on Err path where `build_errors` is non-empty anyway.
        let r = raw_results[j].clone();
        raw_results.push(r);
        if let Some(id) = resolved {
          ret.push(id);
        }
      } else {
        let res = resolve_id_sync(
          options,
          resolver,
          self_resolved_id,
          dep.module_request.as_str(),
          dep.kind,
          &dep.attributes,
        );
        if let Some(id) = handle_resolved_result(
          self_resolved_id,
          options,
          dep.module_request.as_str(),
          &dep.attributes,
          dep.meta,
          dep.state.span,
          source,
          &res,
          warnings,
          &mut build_errors,
        ) {
          ret.push(id);
        }
        raw_results.push(res);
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

  let unique_results: Vec<Result<ResolvedId, ResolveError>> = if unique_indices.len() >= 32 {
    unique_indices
      .par_iter()
      .map(|&idx| {
        let item = &dependencies[idx];
        resolve_id_sync(
          options,
          resolver,
          self_resolved_id,
          item.module_request.as_str(),
          item.kind,
          &item.attributes,
        )
      })
      .collect()
  } else {
    unique_indices
      .iter()
      .map(|&idx| {
        let item = &dependencies[idx];
        resolve_id_sync(
          options,
          resolver,
          self_resolved_id,
          item.module_request.as_str(),
          item.kind,
          &item.attributes,
        )
      })
      .collect()
  };

  for (dep, &u_idx) in dependencies.iter().zip(&dep_to_unique) {
    if let Some(id) = handle_resolved_result(
      self_resolved_id,
      options,
      dep.module_request.as_str(),
      &dep.attributes,
      dep.meta,
      dep.state.span,
      source,
      &unique_results[u_idx],
      warnings,
      &mut build_errors,
    ) {
      ret.push(id);
    }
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
    match resolved_id {
      Ok(info) => {
        ret.push(info.clone());
      }
      Err(e) => {
        let specifier = &dep.module_request;
        match e {
          ResolveError::NotFound(..) => {
            // NOTE: IN_TRY_CATCH_BLOCK meta if it is a `require` import
            // record
            if !dep.meta.contains(ImportRecordMeta::InTryCatchBlock) {
              // https://github.com/rollup/rollup/blob/49b57c2b30d55178a7316f23cc9ccc457e1a2ee7/src/ModuleLoader.ts#L643-L646
              if ecmascript::is_path_like_specifier(specifier) {
                // Unlike rollup, we also emit errors for absolute path
                build_errors.push(BuildDiagnostic::resolve_error(
                  source.clone(),
                  self_resolved_id.id.as_arc_str().clone(),
                  diagnosable_importee(dep),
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
                    diagnosable_importee(dep),
                    "Module not found, treating it as an external dependency".into(),
                    EventKind::UnresolvedImport,
                    help,
                  )
                  .with_severity_warning(),
                );
              }
            }
            ret.push(
              ResolvedId {
                id: ModuleId::new(specifier.as_str()),
                external: true.into(),
                attributes: dep.attributes.clone(),
                ..Default::default()
              }
              .finalize_attributes(options.experimental.is_import_attributes_enabled()),
            );
          }
          ResolveError::MatchedAliasNotFound(..) => {
            build_errors.push(BuildDiagnostic::resolve_error(
                source.clone(),
                self_resolved_id.id.as_arc_str().clone(),
                diagnosable_importee(dep),
                format!("Matched alias not found for '{specifier}'"),
                    EventKind::ResolveError,
                Some("Maybe you expected `resolve.alias` to call other plugins resolveId hook? see the docs https://rolldown.rs/reference/InputOptions.resolve#alias for more details".to_string()),
              ));
          }
          e => {
            let diagnostic_opts = DiagnosticOptions { cwd: options.cwd.clone() };
            build_errors.push(BuildDiagnostic::resolve_error(
              source.clone(),
              self_resolved_id.id.as_arc_str().clone(),
              diagnosable_importee(dep),
              rolldown_error::resolve_error_to_message(e, &diagnostic_opts),
              EventKind::ResolveError,
              None,
            ));
          }
        }
      }
    }
  }

  if build_errors.is_empty() { Ok(ret) } else { Err(build_errors.into()) }
}

/// The message names `module_request`. The span only underlines the import in source.
fn diagnosable_importee(dep: &RawImportRecord) -> DiagnosableArcstr {
  diagnosable_importee_parts(dep.module_request.as_str(), dep.meta, dep.state.span)
}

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
