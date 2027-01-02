use std::{path::Path, sync::Arc};

use arcstr::ArcStr;
use futures::future::join_all;
use oxc_index::{IndexVec, index_vec};
use rolldown_common::{
  ImportAttributes, ImportKind, ImportRecordIdx, ImportRecordMeta, ModuleDefFormat, ModuleId,
  NormalizedBundlerOptions, RUNTIME_MODULE_KEY, RawImportRecord, ResolvedId,
};
use rolldown_error::{
  BuildDiagnostic, BuildResult, DiagnosableArcstr, DiagnosticOptions, EventKind, EventKindSwitcher,
};
use rolldown_fs::FileSystem;
use rolldown_plugin::{
  __inner::{infer_module_def_format, resolve_id_check_external},
  PluginDriver, SharedModuleCacheRecorder, SharedPluginDriver,
};
use rolldown_resolver::{ResolveError, Resolver};
use rolldown_utils::{ecmascript, url::clean_url};
use rustc_hash::FxHashMap;

use crate::{
  SharedOptions, SharedResolver,
  persistent_cache::{
    ScanCacheSession,
    saved_result::{SavedResolve, SavedResolvedId},
  },
};

#[tracing::instrument(skip_all, fields(CONTEXT_hook_resolve_id_trigger = "automatic"))]
#[expect(clippy::too_many_arguments)]
pub async fn resolve_id<Fs: FileSystem>(
  bundle_options: &NormalizedBundlerOptions,
  resolver: &Resolver<Fs>,
  plugin_driver: &PluginDriver,
  importer: &ResolvedId,
  specifier: &str,
  kind: ImportKind,
  attributes: &ImportAttributes,
  cache_recorder: Option<&SharedModuleCacheRecorder>,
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
    importer.id.is_source_phase(),
    cache_recorder,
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

/// Saved resolve results, filled in again, indexed by specifier for allocation-free lookup.
pub struct RestoredResolveMap {
  by_specifier: FxHashMap<String, Vec<(ImportKind, ImportAttributes, Option<ResolvedId>)>>,
}

enum RestoredResolve<'a> {
  Found(&'a ResolvedId),
  NotFound,
}

impl RestoredResolveMap {
  fn get(
    &self,
    specifier: &str,
    kind: ImportKind,
    attributes: &ImportAttributes,
  ) -> Option<RestoredResolve<'_>> {
    self
      .by_specifier
      .get(specifier)?
      .iter()
      .find(|(k, attrs, _)| *k == kind && attrs == attributes)
      .map(|(_, _, resolved)| match resolved {
        Some(resolved_id) => RestoredResolve::Found(resolved_id),
        None => RestoredResolve::NotFound,
      })
  }
}

/// How `resolve_dependencies` works with the persistent cache.
pub enum DependencyCache<'a> {
  Off,
  /// Runs the hooks and returns their results, so they can be saved.
  Record(&'a SharedModuleCacheRecorder, &'a ScanCacheSession),
  /// Takes the results from a saved result instead of running the hooks.
  Reuse(&'a RestoredResolveMap),
}

impl<'a> DependencyCache<'a> {
  /// Saved resolve results win over a recorder: a module that reuses its saved result records
  /// nothing. A recorder always comes with a session.
  pub fn new(
    saved: Option<&'a RestoredResolveMap>,
    recorder: Option<&'a SharedModuleCacheRecorder>,
    session: Option<&'a ScanCacheSession>,
  ) -> Self {
    match (saved, recorder.zip(session)) {
      (Some(saved), _) => Self::Reuse(saved),
      (None, Some((recorder, session))) => Self::Record(recorder, session),
      (None, None) => Self::Off,
    }
  }
}

/// Fills in the fields that saved resolve results do not hold. `None` when a `package.json` that
/// one of them names cannot be read any more, or when the file that one of them resolved to is
/// gone: then the whole saved result is not used.
pub fn restore_resolved_ids<Fs: FileSystem>(
  saved: Vec<SavedResolve>,
  resolver: &Resolver<Fs>,
  fs: &Fs,
  session: &ScanCacheSession,
) -> Option<RestoredResolveMap> {
  let mut by_specifier: FxHashMap<String, Vec<(ImportKind, ImportAttributes, Option<ResolvedId>)>> =
    FxHashMap::with_capacity_and_hasher(saved.len(), rustc_hash::FxBuildHasher);
  for saved in saved {
    let resolved_id = match saved.resolved {
      Some(resolved) => Some(restore_resolved_id(resolved, resolver, fs, session)?),
      None => None,
    };
    by_specifier.entry(saved.specifier).or_default().push((
      saved.kind,
      saved.attributes,
      resolved_id,
    ));
  }
  Some(RestoredResolveMap { by_specifier })
}

fn restore_resolved_id<Fs: FileSystem>(
  saved: SavedResolvedId,
  resolver: &Resolver<Fs>,
  fs: &Fs,
  session: &ScanCacheSession,
) -> Option<ResolvedId> {
  if saved.is_file && !saved.target_is_file(|path| session.is_file(fs, path)) {
    return None;
  }
  let package_json = match &saved.package_json_path {
    Some(path) => Some(resolver.try_get_package_json_or_create(Path::new(path)).ok()?),
    None => None,
  };
  Some(ResolvedId {
    module_def_format: saved.module_def_format.infer(saved.id.raw_id(), package_json.as_ref()),
    id: saved.id,
    attributes: saved.attributes,
    external: saved.external,
    normalize_external_id: saved.normalize_external_id,
    package_json,
    side_effects: saved.side_effects,
    is_external_without_side_effects: saved.is_external_without_side_effects,
    // JS holds no receipt for a reused resolution. A module that it creates gets `js_meta`.
    module_options_receipt: None,
    js_meta: saved.js_meta,
  })
}

#[expect(clippy::too_many_arguments)]
pub async fn resolve_dependencies<Fs: FileSystem>(
  self_resolved_id: &ResolvedId,
  options: &SharedOptions,
  resolver: &SharedResolver<Fs>,
  plugin_driver: &SharedPluginDriver,
  dependencies: &IndexVec<ImportRecordIdx, RawImportRecord>,
  source: ArcStr,
  warnings: &mut Vec<BuildDiagnostic>,
  cache: DependencyCache<'_>,
) -> BuildResult<(IndexVec<ImportRecordIdx, ResolvedId>, Vec<SavedResolve>)> {
  // NOTE: this dedupes the identical (specifier, kind, attributes) resolve calls
  let dedup_map: FxHashMap<(&str, ImportKind, &ImportAttributes), ImportRecordIdx> = dependencies
    .iter_enumerated()
    .map(|(idx, item)| ((item.module_request.as_str(), item.kind, &item.attributes), idx))
    .collect();

  let cache = &cache;
  let jobs = dedup_map.values().map(|&idx| async move {
    let item = &dependencies[idx];
    let specifier = &item.module_request;
    if let DependencyCache::Reuse(saved) = cache {
      match saved.get(specifier.as_str(), item.kind, &item.attributes) {
        Some(RestoredResolve::NotFound) => {
          return Ok((idx, Err(ResolveError::NotFound(specifier.to_string())), None));
        }
        Some(RestoredResolve::Found(resolved_id)) => {
          return Ok((idx, Ok(resolved_id.clone()), None));
        }
        // The runtime module, which is resolved without hooks and never saved.
        None => {}
      }
    }
    let cache_recorder = match cache {
      DependencyCache::Record(recorder, _) => Some(*recorder),
      _ => None,
    };
    let resolved = resolve_id(
      options,
      resolver,
      plugin_driver,
      self_resolved_id,
      specifier,
      item.kind,
      &item.attributes,
      cache_recorder,
    )
    .await?;
    // A module that cannot be cached any more saves nothing, so it needs no `is_file` check.
    let saved = match (&resolved, cache) {
      (Ok(resolved_id), DependencyCache::Record(recorder, session))
        if recorder.is_cacheable() && specifier.as_str() != RUNTIME_MODULE_KEY =>
      {
        let fs = resolver.fs();
        Some(SavedResolvedId::from_resolved_id(resolved_id, |path| session.is_file(fs, path)))
      }
      _ => None,
    };
    BuildResult::Ok((idx, resolved, saved))
  });
  let mut sparse_results: IndexVec<ImportRecordIdx, Option<Result<ResolvedId, ResolveError>>> =
    index_vec![None; dependencies.len()];
  let mut saved_ids: IndexVec<ImportRecordIdx, Option<SavedResolvedId>> =
    dependencies.iter().map(|_| None).collect();
  for result in join_all(jobs).await {
    let (idx, resolved, saved) = result?;
    sparse_results[idx] = Some(resolved);
    saved_ids[idx] = saved;
  }

  let mut saved_resolves = vec![];
  if let DependencyCache::Record(..) = cache {
    for &idx in dedup_map.values() {
      let item = &dependencies[idx];
      // The runtime module is resolved without hooks, and with a format that the saved fields
      // cannot give back.
      if item.module_request.as_str() == RUNTIME_MODULE_KEY {
        continue;
      }
      let resolved = match sparse_results[idx].as_ref() {
        Some(Ok(_)) => match saved_ids[idx].take() {
          Some(saved) => Some(saved),
          None => continue,
        },
        Some(Err(ResolveError::NotFound(..))) => None,
        // Any other error fails the module task, so nothing is saved.
        _ => continue,
      };
      saved_resolves.push(SavedResolve {
        specifier: item.module_request.to_string(),
        kind: item.kind,
        attributes: item.attributes.clone(),
        resolved,
      });
    }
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
                let escalate_to_error =
                  options.error_checks.contains(EventKindSwitcher::UnresolvedImport);
                let help = if specifier.starts_with("virtual:") {
                  Some(r#"The id starts with "virtual:", which by convention denotes a virtual module that is expected to be resolved by a plugin. Make sure the plugin that should provide it is registered and resolves the id in its `resolveId` hook."#.to_string())
                } else {
                  matches!(options.platform, rolldown_common::Platform::Neutral).then(|| {
                    r#"The "main" field here was ignored. Main fields must be configured explicitly when using the "neutral" platform."#.to_string()
                  })
                };
                let message = if escalate_to_error {
                  "Module not found.".into()
                } else {
                  "Module not found, treating it as an external dependency".into()
                };
                let diag = BuildDiagnostic::resolve_error(
                  source.clone(),
                  self_resolved_id.id.as_arc_str().clone(),
                  diagnosable_importee(dep),
                  message,
                  EventKind::UnresolvedImport,
                  help,
                );
                if escalate_to_error {
                  build_errors.push(diag);
                } else {
                  warnings.push(diag.with_severity_warning());
                }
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

  if build_errors.is_empty() { Ok((ret, saved_resolves)) } else { Err(build_errors.into()) }
}

/// The message names `module_request`. The span only underlines the import in source.
fn diagnosable_importee(dep: &RawImportRecord) -> DiagnosableArcstr {
  let text = ArcStr::from(dep.module_request.as_str());
  if dep.is_unspanned() {
    DiagnosableArcstr::String(text)
  } else {
    DiagnosableArcstr::Span { span: dep.state.span, text }
  }
}
