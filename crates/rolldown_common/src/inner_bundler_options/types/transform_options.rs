use std::{
  path::{Path, PathBuf},
  sync::Arc,
};

use arcstr::ArcStr;
use dashmap::Entry;
use oxc::transformer::{EngineTargets, EnvOptions, TransformOptions as OxcTransformOptions};
use oxc_resolver::{ResolveError, ResolverGeneric, TsConfig as OxcTsConfig, TsconfigDiscovery};
use rolldown_error::{BuildDiagnostic, BuildResult};
use rolldown_fs::OsFileSystem;
use rolldown_std_utils::PathExt as _;
use rolldown_utils::{
  dashmap::{FxDashMap, FxDashSet},
  indexmap::FxIndexSet,
};

use super::tsconfig_merge::merge_transform_options_with_tsconfig as merge_tsconfig;
use crate::BundlerTransformOptions;

#[derive(Debug, Default, Clone)]
pub enum JsxPreset {
  /// Enable JSX transformer
  #[default]
  Enable,
  /// Disable JSX parser - syntax error if JSX is encountered
  Disable,
  /// Parse JSX but preserve it in output
  Preserve,
}

/// Transform options with auto tsconfig discovery and caching
#[derive(Debug, Clone)]
pub struct RawTransformOptions {
  pub base_options: Arc<BundlerTransformOptions>,
  /// Cache key: tsconfig path, or empty PathBuf for files without tsconfig
  pub cache: FxDashMap<PathBuf, Arc<OxcTransformOptions>>,
  /// Derived from the main resolver and shares its cache, so tsconfig
  /// lookups here and in module resolution stay consistent.
  resolver: Arc<ResolverGeneric<OsFileSystem>>,
  /// Every tsconfig file discovered so far. Survives `clear_cache` so
  /// watchers can still recognize tsconfig files when routing file changes.
  known_tsconfig_paths: FxDashSet<PathBuf>,
}

impl RawTransformOptions {
  pub fn new(
    base_options: BundlerTransformOptions,
    resolver: Arc<ResolverGeneric<OsFileSystem>>,
  ) -> Self {
    Self {
      base_options: Arc::new(base_options),
      cache: FxDashMap::default(),
      resolver,
      known_tsconfig_paths: FxDashSet::default(),
    }
  }

  /// Drop the merged transform options so the next build re-merges them.
  /// The tsconfig contents live in the cache shared with the main resolver.
  pub fn clear_cache(&self) {
    self.cache.clear();
  }

  fn discover_tsconfig_files(&self, file_path: &Path) -> FxIndexSet<PathBuf> {
    let mut paths = FxIndexSet::default();
    let owner = self.find_tsconfig(file_path).ok().flatten();
    if let Some(owner) = &owner {
      collect_tsconfig_graph(owner, &mut paths);
    }
    match &self.resolver.options().tsconfig {
      Some(TsconfigDiscovery::Manual(options)) => {
        if let Ok(tsconfig) = self.resolver.resolve_tsconfig(&options.config_file) {
          collect_tsconfig_graph(&tsconfig, &mut paths);
        }
      }
      Some(TsconfigDiscovery::Auto | TsconfigDiscovery::AutoStrict) => {
        if file_path.is_in_node_modules() {
          return paths;
        }
        self.collect_ancestor_tsconfig_files(file_path, owner.as_deref(), &mut paths);
      }
      _ => {}
    }
    paths
  }

  fn collect_ancestor_tsconfig_files(
    &self,
    file_path: &Path,
    owner: Option<&OxcTsConfig>,
    paths: &mut FxIndexSet<PathBuf>,
  ) {
    let owner_path = owner.map(|tsconfig| tsconfig.path.as_path());
    let mut seen_tsconfig = false;
    let mut missing_candidates = FxIndexSet::default();
    let mut dir = file_path.parent();
    while let Some(current_dir) = dir {
      let mut found_owner = false;
      let mut has_existing_tsconfig = false;
      for name in ["tsconfig.json", "jsconfig.json"] {
        let candidate = current_dir.join(name);
        match self.resolver.resolve_tsconfig(&candidate) {
          Ok(tsconfig) => {
            has_existing_tsconfig = true;
            collect_tsconfig_graph(&tsconfig, paths);
            if owner_path.is_some_and(|path| tsconfig_graph_contains(&tsconfig, path)) {
              found_owner = true;
              break;
            }
          }
          Err(ResolveError::TsconfigNotFound(_)) => {
            // A tsconfig created between `file_path` and its current tsconfig changes the
            // owner. Stop adding ancestor candidates when there is no owner and an existing
            // tsconfig was already found, so builds without tsconfig do not walk to root.
            if owner.is_some() || !seen_tsconfig {
              missing_candidates.insert(candidate);
            }
          }
          Err(ResolveError::TsconfigLoadFailed { path, .. }) => {
            has_existing_tsconfig = true;
            paths.insert(path);
          }
          Err(_) => {}
        }
      }
      if found_owner {
        break;
      }
      if has_existing_tsconfig {
        seen_tsconfig = true;
      }
      dir = current_dir.parent();
    }
    paths.extend(missing_candidates);
  }

  fn find_tsconfig(
    &self,
    file_path: &Path,
  ) -> Result<Option<Arc<oxc_resolver::TsConfig>>, oxc_resolver::ResolveError> {
    let found = self.resolver.find_tsconfig(file_path)?;
    if let Some(tsconfig) = &found {
      for path in std::iter::once(&tsconfig.path).chain(tsconfig.extended_paths()) {
        if !self.known_tsconfig_paths.contains(path) {
          self.known_tsconfig_paths.insert(path.clone());
        }
      }
    }
    Ok(found)
  }

  pub fn get_or_create_for_tsconfig(
    &self,
    tsconfig: Option<&oxc_resolver::TsConfig>,
    warnings: &mut Vec<BuildDiagnostic>,
  ) -> BuildResult<Arc<OxcTransformOptions>> {
    let key_path: &Path = tsconfig.map_or(Path::new(""), |t| t.path.as_path());
    if let Some(existing) = self.cache.get(key_path) {
      return Ok(Arc::clone(existing.value()));
    }
    let cache_key = key_path.to_path_buf();
    match self.cache.entry(cache_key) {
      Entry::Occupied(entry) => Ok(Arc::clone(entry.get())),
      Entry::Vacant(vacant_entry) => {
        if let Some(tsconfig) = tsconfig {
          warnings.extend(BuildDiagnostic::tsconfig_warnings(tsconfig));
        }
        let merged_options = Arc::new(merge_transform_options_with_tsconfig(
          self.base_options.as_ref().clone(),
          tsconfig,
          warnings,
        )?);
        vacant_entry.insert(Arc::clone(&merged_options));
        Ok(merged_options)
      }
    }
  }
}

#[derive(Debug, Clone)]
pub enum TransformOptionsInner {
  /// Auto tsconfig discovery - each file uses its nearest tsconfig
  Raw(RawTransformOptions),
  /// Pre-resolved options - all files use the same options
  Normal(Arc<OxcTransformOptions>),
}

fn target_needs_js_transform(target: &EngineTargets) -> bool {
  EnvOptions::from(target.clone()).lowers_syntax()
}

#[derive(Debug, Clone)]
pub struct TransformOptions {
  inner: TransformOptionsInner,
  pub target: EngineTargets,
  pub jsx_preset: JsxPreset,
  /// Whether the target requires transforming plain JS independently of decorators.
  pub should_transform_js: bool,
}

impl TransformOptions {
  #[inline]
  pub fn new(options: OxcTransformOptions, target: EngineTargets, jsx_preset: JsxPreset) -> Self {
    let should_transform_js = target_needs_js_transform(&target);
    Self {
      inner: TransformOptionsInner::Normal(Arc::new(options)),
      target,
      jsx_preset,
      should_transform_js,
    }
  }

  #[inline]
  pub fn new_raw(raw: RawTransformOptions, target: EngineTargets, jsx_preset: JsxPreset) -> Self {
    let should_transform_js = target_needs_js_transform(&target);
    Self { inner: TransformOptionsInner::Raw(raw), target, jsx_preset, should_transform_js }
  }

  pub(crate) fn inner(&self) -> &TransformOptionsInner {
    &self.inner
  }

  #[inline]
  pub fn is_jsx_disabled(&self) -> bool {
    matches!(self.jsx_preset, JsxPreset::Disable)
  }

  #[inline]
  pub fn is_jsx_preserve(&self) -> bool {
    matches!(self.jsx_preset, JsxPreset::Preserve)
  }

  pub fn options_for_file(
    &self,
    file_path: Option<&Path>,
    warnings: &mut Vec<BuildDiagnostic>,
  ) -> BuildResult<Arc<OxcTransformOptions>> {
    match &self.inner {
      TransformOptionsInner::Normal(opts) => Ok(Arc::clone(opts)),
      TransformOptionsInner::Raw(raw) => {
        let tsconfig = match file_path {
          Some(path) => raw.find_tsconfig(path).map_err(BuildDiagnostic::tsconfig_error)?,
          None => None,
        };
        raw.get_or_create_for_tsconfig(tsconfig.as_deref(), warnings)
      }
    }
  }

  /// Find every tsconfig file that can change how `file_path` is resolved or transformed, so
  /// callers can watch and cache-depend on it. This includes the governing tsconfig, the files
  /// it extends and references, missing targets that creating can change the result, and the
  /// ancestor tsconfig candidates read while finding the owner of `file_path` (including
  /// skipped ones). Discovery errors are ignored because they surface later in `options_for_file`.
  pub fn discover_tsconfig_files(&self, file_path: &Path) -> Vec<ArcStr> {
    let TransformOptionsInner::Raw(raw) = &self.inner else {
      return vec![];
    };
    let paths = raw.discover_tsconfig_files(file_path);
    for path in &paths {
      if !raw.known_tsconfig_paths.contains(path) {
        raw.known_tsconfig_paths.insert(path.clone());
      }
    }
    paths.into_iter().map(|path| path.to_string_lossy().as_ref().into()).collect()
  }

  /// Whether `path` was discovered as a tsconfig file by an earlier build.
  pub fn is_known_tsconfig(&self, path: &Path) -> bool {
    match &self.inner {
      TransformOptionsInner::Normal(_) => false,
      TransformOptionsInner::Raw(raw) => raw.known_tsconfig_paths.contains(path),
    }
  }

  /// See [RawTransformOptions::clear_cache].
  pub fn clear_transform_tsconfig_cache(&self) {
    if let TransformOptionsInner::Raw(raw) = &self.inner {
      raw.clear_cache();
    }
  }
}

fn add_missing_tsconfig_candidates(path: &Path, paths: &mut FxIndexSet<PathBuf>) {
  paths.insert(path.to_path_buf());
  if path.extension().is_none_or(|ext| ext != "json") {
    let mut with_json = path.as_os_str().to_os_string();
    with_json.push(".json");
    paths.insert(PathBuf::from(with_json));
    if path.extension().is_none() {
      paths.insert(path.join("tsconfig.json"));
    }
  }
}

fn collect_tsconfig_graph(tsconfig: &OxcTsConfig, paths: &mut FxIndexSet<PathBuf>) {
  let mut stack = vec![tsconfig];
  while let Some(current) = stack.pop() {
    if !paths.insert(current.path.clone()) {
      continue;
    }
    for path in current.extended_paths() {
      paths.insert(path.clone());
    }
    for diagnostic in current.diagnostics() {
      if let ResolveError::TsconfigNotFound(path) = &diagnostic.error
        && path.is_absolute()
      {
        add_missing_tsconfig_candidates(path, paths);
      }
    }
    for reference in &current.references_resolved {
      stack.push(reference);
    }
  }
}

fn tsconfig_graph_contains(tsconfig: &OxcTsConfig, path: &Path) -> bool {
  let mut stack = vec![tsconfig];
  let mut seen = FxIndexSet::default();
  while let Some(current) = stack.pop() {
    if current.path == path {
      return true;
    }
    if !seen.insert(current.path.clone()) {
      continue;
    }
    for reference in &current.references_resolved {
      stack.push(reference);
    }
  }
  false
}

impl Default for TransformOptions {
  fn default() -> Self {
    let target = EngineTargets::default();
    Self {
      inner: TransformOptionsInner::Normal(Arc::new(OxcTransformOptions::default())),
      should_transform_js: target_needs_js_transform(&target),
      target,
      jsx_preset: JsxPreset::default(),
    }
  }
}

pub fn merge_transform_options_with_tsconfig(
  transform_options: BundlerTransformOptions,
  tsconfig: Option<&oxc_resolver::TsConfig>,
  warnings: &mut Vec<BuildDiagnostic>,
) -> BuildResult<OxcTransformOptions> {
  let merged_options = if let Some(tsconfig) = tsconfig {
    let (merged, merge_warnings) = merge_tsconfig(transform_options, tsconfig, true);
    warnings.extend(merge_warnings);
    merged
  } else {
    transform_options
  };

  Ok(merged_options.try_into().map_err(|message: String| {
    let hint = message
      .contains("Invalid target")
      .then(|| "Rolldown only supports ES2015 (ES6) and later.".to_owned());
    BuildDiagnostic::bundler_initialize_error(message, hint)
  })?)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn modern_targets_skip_plain_js_without_decorators() {
    for target in ["es2026", "esnext", "chrome134"] {
      let engine_targets = EngineTargets::from_target(target).expect("target should parse");
      let options =
        TransformOptions::new(OxcTransformOptions::default(), engine_targets, JsxPreset::default());
      assert!(!options.should_transform_js, "unexpected transform for target `{target}`");
    }
  }

  #[test]
  fn target_below_es2026_still_lowers_using() {
    for target in ["es2024", "es2025", "chrome133"] {
      let engine_targets = EngineTargets::from_target(target).expect("target should parse");
      let options =
        TransformOptions::new(OxcTransformOptions::default(), engine_targets, JsxPreset::default());
      assert!(options.should_transform_js, "target `{target}` must lower `using`");
    }
  }

  #[test]
  fn no_target_skips_the_transformer() {
    assert!(!TransformOptions::default().should_transform_js);
  }
}
