use std::{
  ffi::OsStr,
  path::{Path, PathBuf},
  sync::Arc,
};

use anyhow::Context;
use arcstr::ArcStr;
use dashmap::DashMap;
use oxc_resolver::{
  ImportsExportsEntry, ImportsExportsKind, ModuleType, PackageJson as OxcPackageJson, PackageType,
  Resolution, ResolveError, ResolverGeneric, TsConfig as OxcTsConfig,
};
use rolldown_common::{
  ImportKind, ModuleDefFormat, ModuleId, PackageJson, Platform, ResolveOptions, ResolvedId,
  TsConfig,
};
use rolldown_fs::{FileSystem, OsFileSystem};
use rolldown_utils::{
  dashmap::{FxDashMap, FxDashSet},
  indexmap::FxIndexMap,
};
use sugar_path::SugarPath as _;

use crate::resolver_config::ResolverConfig;

const FAST_EXPORTS_MIN_KEYS: usize = 32;

// Skip unrelated manifest fields, including large exports maps.
#[derive(serde::Deserialize)]
struct PackageScope {
  name: Option<String>,
  browser: Option<serde::de::IgnoredAny>,
}

#[derive(Debug, Clone)]
enum FastExportsState {
  Bypass,
  Table(Arc<FastExportsTable>),
}

#[derive(Debug)]
struct FastExportsTable {
  node_modules_parent: PathBuf,
  pkg_dir_realpath: PathBuf,
  rolldown_pkg_json: Arc<PackageJson>,
  pkg_type: Option<PackageType>,
  targets: FxIndexMap<Box<str>, Box<str>>,
  verified_dirs: FxDashSet<PathBuf>,
  resolved_subpaths: FxDashMap<ArcStr, Option<ResolveReturn>>,
}

#[derive(Debug)]
#[expect(clippy::struct_field_names)]
pub struct Resolver<Fs: FileSystem = OsFileSystem> {
  fs: Fs,
  cwd: PathBuf,
  default_resolver: ResolverGeneric<Fs>,
  // Resolver for `import '...'` and `import(...)`
  import_resolver: ResolverGeneric<Fs>,
  // Resolver for `require('...')`
  require_resolver: ResolverGeneric<Fs>,
  // Resolver for `@import '...'` and `url('...')`
  css_resolver: ResolverGeneric<Fs>,
  // Resolver for `new URL(..., import.meta.url)`
  new_url_resolver: ResolverGeneric<Fs>,
  package_json_cache: FxDashMap<PathBuf, Arc<PackageJson>>,
  fast_exports_enabled: bool,
  tsconfig_enabled: bool,
  check_browser_field: bool,
  import_conditions: Box<[String]>,
  require_conditions: Box<[String]>,
  pkg_exports_tables: FxDashMap<(PathBuf, bool), Option<Arc<FastExportsTable>>>,
  import_exports_by_name: FxDashMap<ArcStr, Option<Arc<FastExportsTable>>>,
  require_exports_by_name: FxDashMap<ArcStr, Option<Arc<FastExportsTable>>>,
  dir_pkg_exports: FxDashMap<PathBuf, Vec<(ArcStr, bool, FastExportsState)>>,
  dir_tsconfig_cache: FxDashMap<PathBuf, Result<Option<Arc<OxcTsConfig>>, ()>>,
  dir_nearest_manifest: FxDashMap<PathBuf, Option<PathBuf>>,
  manifest_scope_cache: FxDashMap<PathBuf, Option<(Option<String>, bool)>>,
  dir_clean_nm_chain: FxDashMap<(PathBuf, ArcStr), bool>,
}

impl<Fs: FileSystem + Clone + 'static> Resolver<Fs> {
  /// Creates a new resolver with the specified options.
  pub fn new(
    fs: Fs,
    cwd: PathBuf,
    platform: Platform,
    tsconfig: &TsConfig,
    resolve_options: ResolveOptions,
  ) -> Self {
    let user_extension_alias_empty =
      resolve_options.extension_alias.as_ref().is_none_or(Vec::is_empty);
    let config = ResolverConfig::build(&cwd, platform, tsconfig, resolve_options);
    let alias_fields = &config.default_options.alias_fields;
    let check_browser_field =
      matches!(alias_fields.as_slice(), [field] if field.as_slice() == ["browser"]);
    let fast_exports_enabled = (alias_fields.is_empty() || check_browser_field)
      && user_extension_alias_empty
      && config.default_options.alias.is_empty()
      && config.default_options.exports_fields.len() == 1
      && config.default_options.exports_fields[0].as_slice() == ["exports"]
      && config.default_options.modules.len() == 1
      && config.default_options.modules[0] == "node_modules"
      && !config.default_options.yarn_pnp
      && config.default_options.symlinks
      && config.default_options.restrictions.is_empty();
    let tsconfig_enabled = config.default_options.tsconfig.is_some();
    let import_conditions = config.import_options.condition_names.clone().into_boxed_slice();
    let require_conditions = config.require_options.condition_names.clone().into_boxed_slice();

    let default_resolver =
      ResolverGeneric::new_with_file_system(fs.clone(), config.default_options);
    let import_resolver = default_resolver.clone_with_options(config.import_options);
    let require_resolver = default_resolver.clone_with_options(config.require_options);
    let css_resolver = default_resolver.clone_with_options(config.css_options);
    let new_url_resolver = default_resolver.clone_with_options(config.new_url_options);

    Self {
      fs,
      cwd,
      default_resolver,
      import_resolver,
      require_resolver,
      css_resolver,
      new_url_resolver,
      package_json_cache: DashMap::default(),
      fast_exports_enabled,
      tsconfig_enabled,
      check_browser_field,
      import_conditions,
      require_conditions,
      pkg_exports_tables: DashMap::default(),
      import_exports_by_name: DashMap::default(),
      require_exports_by_name: DashMap::default(),
      dir_pkg_exports: DashMap::default(),
      dir_tsconfig_cache: DashMap::default(),
      dir_nearest_manifest: DashMap::default(),
      manifest_scope_cache: DashMap::default(),
      dir_clean_nm_chain: DashMap::default(),
    }
  }

  /// The clone shares this resolver's cache, so tsconfig lookups and cache
  /// clearing stay consistent with module resolution.
  pub fn clone_default_resolver(&self) -> ResolverGeneric<Fs> {
    self.default_resolver.clone_with_options(self.default_resolver.options().clone())
  }
}

#[derive(Debug, Clone)]
pub struct ResolveReturn {
  pub path: ArcStr,
  pub module_def_format: ModuleDefFormat,
  pub package_json: Option<Arc<PackageJson>>,
}

impl From<ResolveReturn> for ResolvedId {
  fn from(resolved_return: ResolveReturn) -> Self {
    ResolvedId {
      id: ModuleId::new(resolved_return.path),
      module_def_format: resolved_return.module_def_format,
      package_json: resolved_return.package_json,
      ..Default::default()
    }
  }
}

impl<Fs: FileSystem> Resolver<Fs> {
  pub fn cwd(&self) -> &PathBuf {
    &self.cwd
  }

  pub fn fs(&self) -> &Fs {
    &self.fs
  }

  pub fn clear_cache(&self) {
    // All resolvers share the same cache, so just clear one of them is ok.
    self.default_resolver.clear_cache();
    self.package_json_cache.clear();
    self.clear_package_exports_cache();
  }

  /// Package manifests and nested installations can change between scans.
  pub fn clear_package_exports_cache(&self) {
    self.dir_pkg_exports.clear();
    self.import_exports_by_name.clear();
    self.require_exports_by_name.clear();
    self.pkg_exports_tables.clear();
    self.dir_tsconfig_cache.clear();
    self.dir_nearest_manifest.clear();
    self.manifest_scope_cache.clear();
    self.dir_clean_nm_chain.clear();
  }

  pub fn resolve_tsconfig<T: AsRef<Path>>(
    &self,
    path: &T,
  ) -> Result<Arc<OxcTsConfig>, ResolveError> {
    self.default_resolver.resolve_tsconfig(path)
  }

  pub fn try_get_package_json_or_create(&self, path: &Path) -> anyhow::Result<Arc<PackageJson>> {
    self
      .inner_try_get_package_json_or_create(path)
      .with_context(|| format!("Failed to read or parse package.json: {}", path.display()))
  }

  fn inner_try_get_package_json_or_create(&self, path: &Path) -> anyhow::Result<Arc<PackageJson>> {
    if let Some(v) = self.package_json_cache.get(path) {
      Ok(Arc::clone(v.value()))
    } else {
      // User has the responsibility to ensure `path` is real path if needed. We just pass it through.
      let realpath = path.to_path_buf();
      let json_bytes = self.fs.read(path)?;
      let oxc_pkg_json = OxcPackageJson::parse(&self.fs, realpath.clone(), realpath, json_bytes)?;
      let pkg_json = Arc::new(PackageJson::from_oxc_pkg_json(&oxc_pkg_json));
      self.package_json_cache.insert(path.to_path_buf(), Arc::clone(&pkg_json));
      Ok(pkg_json)
    }
  }

  /// Resolves a module specifier to an absolute path.
  ///
  /// # Arguments
  /// * `importer` - The file that is importing the module (if any)
  /// * `specifier` - The module specifier to resolve (e.g., "./foo", "lodash")
  /// * `import_kind` - The type of import (ESM, CommonJS, CSS, etc.)
  /// * `is_user_defined_entry` - Whether this is a user-defined entry point
  ///
  /// # Errors
  /// Returns a `ResolveError` if the module cannot be resolved.
  pub fn resolve(
    &self,
    importer: Option<&Path>,
    specifier: &str,
    import_kind: ImportKind,
    is_user_defined_entry: bool,
  ) -> Result<ResolveReturn, ResolveError> {
    let selected_resolver = match import_kind {
      ImportKind::Import | ImportKind::DynamicImport | ImportKind::HotAccept => {
        &self.import_resolver
      }
      ImportKind::NewUrl => &self.new_url_resolver,
      ImportKind::Require => &self.require_resolver,
      ImportKind::AtImport | ImportKind::UrlImport => &self.css_resolver,
    };

    let is_fast_kind = matches!(
      import_kind,
      ImportKind::Import | ImportKind::DynamicImport | ImportKind::HotAccept | ImportKind::Require
    );
    let is_require = matches!(import_kind, ImportKind::Require);
    let fast_package = if self.fast_exports_enabled
      && is_fast_kind
      && !is_user_defined_entry
      && let Some((pkg_name, subpath)) = split_bare_package_subpath(specifier)
      && let Some(importer) = importer.filter(|path| path.is_absolute())
      && let Some(dir) = importer.parent()
    {
      match self.exports_by_name_map(is_require).get(pkg_name).map(|e| e.value().clone()) {
        // Known non-indexed package (e.g. `< 32` exports, `browser` field, or wildcards):
        // skip tsconfig/scope probes and go straight to `oxc_resolver`.
        Some(None) => None,
        Some(Some(known_table)) => {
          if self.tsconfig_intercepts(selected_resolver, dir, importer, specifier) {
            None
          } else {
            if let Some(hit) = self.try_fast_resolve_package_subpath(
              dir,
              pkg_name,
              subpath,
              is_require,
              &known_table,
            ) {
              return Ok(hit);
            }
            Some((dir, pkg_name))
          }
        }
        None => Some((dir, pkg_name)),
      }
    } else {
      None
    };

    let mut resolution = if let Some(importer) = importer {
      // check if `is_absolute` to avoid extra `join` overhead
      if importer.is_absolute() {
        selected_resolver.resolve_file(importer, specifier)
      } else if importer.to_str().is_some_and(|id| id.starts_with('\0')) {
        // A `\0` importer is a virtual module with no location: resolve from cwd without any tsconfig.
        selected_resolver.resolve_with_context(
          self.cwd.as_path(),
          specifier,
          None,
          &mut oxc_resolver::ResolveContext::default(),
        )
      } else {
        selected_resolver.resolve_file(self.cwd.join(importer), specifier)
      }
    } else {
      selected_resolver.resolve(self.cwd.as_path(), specifier)
    };

    // Apply Rollup compatibility resolve when resolution fails and either:
    // 1. It's a user-defined entry (e.g. `{ input: 'main' }` in rolldown config), or
    // 2. There is no importer (e.g. `this.resolve('src/index.ts')` called from a plugin
    //    without an importer), matching Rollup's behavior of resolving bare relative paths
    //    against CWD when no importer is present.
    if resolution.is_err() && (is_user_defined_entry || importer.is_none()) {
      resolution =
        self.try_rollup_compatibility_resolve(selected_resolver, importer, specifier, resolution);
    }

    if let (Some((dir, pkg_name)), Ok(info)) = (fast_package, &resolution) {
      self.maybe_populate_fast_exports_for_scope(dir, pkg_name, is_require, info);
    }

    resolution.map(|info| {
      let package_json = info.package_json().map(|p| self.cached_package_json(p));
      let module_def_format = infer_module_def_format(&info);
      ResolveReturn {
        path: info.full_path().to_str().expect("Should be valid utf8").into(),
        module_def_format,
        package_json,
      }
    })
  }

  fn cached_package_json(&self, oxc_pkg_json: &OxcPackageJson) -> Arc<PackageJson> {
    Arc::clone(
      self
        .package_json_cache
        .entry(oxc_pkg_json.realpath.clone())
        .or_insert_with(|| Arc::new(PackageJson::from_oxc_pkg_json(oxc_pkg_json)))
        .value(),
    )
  }

  #[inline]
  fn exports_by_name_map(
    &self,
    is_require: bool,
  ) -> &FxDashMap<ArcStr, Option<Arc<FastExportsTable>>> {
    if is_require { &self.require_exports_by_name } else { &self.import_exports_by_name }
  }

  fn try_fast_resolve_package_subpath(
    &self,
    scope_dir: &Path,
    pkg_name: &str,
    subpath_tail: &str,
    is_require: bool,
    known: &Arc<FastExportsTable>,
  ) -> Option<ResolveReturn> {
    let cached_state = self.dir_pkg_exports.get(scope_dir).and_then(|list| {
      list
        .iter()
        .find(|(name, req, _)| name.as_str() == pkg_name && *req == is_require)
        .map(|(_, _, st)| st.clone())
    });

    let table = match cached_state {
      Some(FastExportsState::Bypass) => return None,
      Some(FastExportsState::Table(t)) => t,
      None => {
        let state = if self.importer_reaches_node_modules_parent(
          scope_dir,
          &known.node_modules_parent,
          pkg_name,
        ) {
          FastExportsState::Table(Arc::clone(known))
        } else {
          FastExportsState::Bypass
        };
        self.insert_dir_pkg_state(scope_dir, pkg_name, is_require, state.clone());
        match state {
          FastExportsState::Table(t) => t,
          FastExportsState::Bypass => return None,
        }
      }
    };

    if let Some(cached) = table.resolved_subpaths.get(subpath_tail) {
      return cached.value().clone();
    }

    let resolved = self.resolve_subpath_in_table(&table, subpath_tail);
    table.resolved_subpaths.insert(ArcStr::from(subpath_tail), resolved.clone());
    resolved
  }

  fn resolve_subpath_in_table(
    &self,
    table: &FastExportsTable,
    subpath_tail: &str,
  ) -> Option<ResolveReturn> {
    let rel_target = table.targets.get(subpath_tail)?.as_ref();
    let mut full = table.pkg_dir_realpath.clone();
    let mut parts = rel_target.split('/').peekable();
    while let Some(seg) = parts.next() {
      full.push(seg);
      if parts.peek().is_some() {
        if !table.verified_dirs.contains(&full) {
          let meta = self.fs.symlink_metadata(&full).ok()?;
          if meta.is_symlink() || !meta.is_dir() || self.fs.exists(&full.join("package.json")) {
            return None;
          }
          table.verified_dirs.insert(full.clone());
        }
      } else {
        let meta = self.fs.symlink_metadata(&full).ok()?;
        if meta.is_symlink() || !meta.is_file() {
          return None;
        }
      }
    }

    let path_str = full.to_str()?;
    let module_def_format = infer_fast_module_def_format(&full, table.pkg_type);
    Some(ResolveReturn {
      path: ArcStr::from(path_str),
      module_def_format,
      package_json: Some(Arc::clone(&table.rolldown_pkg_json)),
    })
  }

  fn maybe_populate_fast_exports_for_scope(
    &self,
    scope_dir: &Path,
    pkg_name: &str,
    is_require: bool,
    info: &Resolution,
  ) {
    let by_name = self.exports_by_name_map(is_require);
    let Some(oxc_pkg) = info.package_json() else {
      by_name.entry(ArcStr::from(pkg_name)).or_insert(None);
      self.insert_dir_pkg_state(scope_dir, pkg_name, is_require, FastExportsState::Bypass);
      return;
    };
    if oxc_pkg.name() != Some(pkg_name) {
      self.insert_dir_pkg_state(scope_dir, pkg_name, is_require, FastExportsState::Bypass);
      return;
    }

    let table_opt = if let Some(existing) =
      self.pkg_exports_tables.get(&(oxc_pkg.realpath.clone(), is_require))
    {
      existing.value().clone()
    } else {
      let built = self.build_fast_exports_table(oxc_pkg, pkg_name, is_require);
      self.pkg_exports_tables.insert((oxc_pkg.realpath.clone(), is_require), built.clone());
      if let Some(ref tbl) = built {
        by_name.insert(ArcStr::from(pkg_name), Some(Arc::clone(tbl)));
      } else {
        by_name.entry(ArcStr::from(pkg_name)).or_insert(None);
      }
      built
    };

    let Some(tbl) = table_opt else {
      return;
    };

    if self.dir_pkg_exports.get(scope_dir).is_some_and(|list| {
      list.iter().any(|(name, req, _)| name.as_str() == pkg_name && *req == is_require)
    }) {
      return;
    }

    let state =
      if self.importer_reaches_node_modules_parent(scope_dir, &tbl.node_modules_parent, pkg_name) {
        FastExportsState::Table(tbl)
      } else {
        FastExportsState::Bypass
      };
    self.insert_dir_pkg_state(scope_dir, pkg_name, is_require, state);
  }

  fn build_fast_exports_table(
    &self,
    oxc_pkg: &OxcPackageJson,
    pkg_name: &str,
    is_require: bool,
  ) -> Option<Arc<FastExportsTable>> {
    let node_modules_parent = extract_node_modules_parent(oxc_pkg.path(), pkg_name)?.to_path_buf();
    let pkg_dir_realpath = oxc_pkg.realpath.parent()?.to_path_buf();
    let exports = oxc_pkg.exports()?;
    let map = exports.as_map()?;
    if map.keys().take(FAST_EXPORTS_MIN_KEYS).count() < FAST_EXPORTS_MIN_KEYS {
      return None;
    }
    if self.check_browser_field && self.read_package_scope(&oxc_pkg.realpath)?.browser.is_some() {
      return None;
    }
    for key in map.keys() {
      if !key.starts_with('.') || key.contains('*') || key.ends_with('/') {
        return None;
      }
    }

    let conditions: &[String] =
      if is_require { &self.require_conditions } else { &self.import_conditions };
    let mut targets = FxIndexMap::default();
    for (key, entry) in map.iter() {
      if let Some(sub_key) = key.strip_prefix("./")
        && !sub_key.is_empty()
        && let Ok(Some(rel_target)) = eval_simple_export_target(&entry, conditions)
      {
        targets.insert(Box::from(sub_key), Box::from(rel_target));
      }
    }
    if targets.is_empty() {
      return None;
    }

    Some(Arc::new(FastExportsTable {
      node_modules_parent,
      pkg_dir_realpath,
      rolldown_pkg_json: self.cached_package_json(oxc_pkg),
      pkg_type: oxc_pkg.r#type(),
      targets,
      verified_dirs: FxDashSet::default(),
      resolved_subpaths: DashMap::default(),
    }))
  }

  fn insert_dir_pkg_state(
    &self,
    importer_dir: &Path,
    pkg_name: &str,
    is_require: bool,
    state: FastExportsState,
  ) {
    let mut list = self.dir_pkg_exports.entry(importer_dir.to_path_buf()).or_default();
    if !list.iter().any(|(name, req, _)| name.as_str() == pkg_name && *req == is_require) {
      list.push((ArcStr::from(pkg_name), is_require, state));
    }
  }

  fn nearest_manifest_for_dir(&self, dir: &Path) -> Option<PathBuf> {
    if let Some(cached) = self.dir_nearest_manifest.get(dir) {
      return cached.value().clone();
    }
    let candidate = dir.join("package.json");
    let found = if self.fs.exists(&candidate) {
      Some(candidate)
    } else if let Some(parent) = dir.parent() {
      self.nearest_manifest_for_dir(parent)
    } else {
      None
    };
    self.dir_nearest_manifest.insert(dir.to_path_buf(), found.clone());
    found
  }

  fn cached_package_scope(&self, manifest: &Path) -> Option<(Option<String>, bool)> {
    if let Some(cached) = self.manifest_scope_cache.get(manifest) {
      return cached.value().clone();
    }
    let parsed =
      self.read_package_scope(manifest).map(|scope| (scope.name, scope.browser.is_some()));
    self.manifest_scope_cache.insert(manifest.to_path_buf(), parsed.clone());
    parsed
  }

  fn importer_reaches_node_modules_parent(
    &self,
    importer_dir: &Path,
    node_modules_parent: &Path,
    pkg_name: &str,
  ) -> bool {
    if !importer_dir.starts_with(node_modules_parent) {
      return false;
    }
    // The nearest manifest can be above the directory containing node_modules.
    // Its browser mappings and package self-references take precedence over the table.
    if let Some(manifest) = self.nearest_manifest_for_dir(importer_dir) {
      let Some((scope_name, has_browser)) = self.cached_package_scope(&manifest) else {
        return false;
      };
      if scope_name.as_deref() == Some(pkg_name) || (self.check_browser_field && has_browser) {
        return false;
      }
    }
    self.has_clean_node_modules_chain(importer_dir, node_modules_parent, pkg_name)
  }

  fn has_clean_node_modules_chain(
    &self,
    dir: &Path,
    node_modules_parent: &Path,
    pkg_name: &str,
  ) -> bool {
    if dir == node_modules_parent {
      return true;
    }
    let key = (dir.to_path_buf(), ArcStr::from(pkg_name));
    if let Some(cached) = self.dir_clean_nm_chain.get(&key) {
      return *cached.value();
    }
    let clean = !self.fs.exists(&dir.join("node_modules").join(pkg_name))
      && dir.parent().is_some_and(|parent| {
        self.has_clean_node_modules_chain(parent, node_modules_parent, pkg_name)
      });
    self.dir_clean_nm_chain.insert(key, clean);
    clean
  }

  fn read_package_scope(&self, path: &Path) -> Option<PackageScope> {
    let bytes = self.fs.read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
  }

  fn tsconfig_intercepts(
    &self,
    resolver: &ResolverGeneric<Fs>,
    scope_dir: &Path,
    importer: &Path,
    specifier: &str,
  ) -> bool {
    if !self.tsconfig_enabled {
      return false;
    }
    let ts_res = if let Some(cached) = self.dir_tsconfig_cache.get(scope_dir) {
      cached.value().clone()
    } else {
      let looked_up = resolver.find_tsconfig(importer).map_err(|_| ());
      self.dir_tsconfig_cache.insert(scope_dir.to_path_buf(), looked_up.clone());
      looked_up
    };
    match ts_res {
      Ok(Some(ts)) => tsconfig_matches_bare(&ts, specifier),
      Ok(None) => false,
      Err(()) => true,
    }
  }

  /// Attempts to resolve using Rollup compatibility mode.
  ///
  /// Rolldown doesn't pursue the exact same resolve behavior as Rollup, but in most cases
  /// the results are the same. This function handles a special case for better compatibility.
  ///
  /// When a user writes config like `{ input: 'main' }`, `main` would be treated as a npm
  /// package name in Rolldown and try to resolve it from `node_modules`. But Rollup will
  /// resolve it to `<CWD>/main.{js,mjs,cjs}`.
  ///
  /// Related Rollup code: https://github.com/rollup/rollup/blob/680912e2ceb42c8d5e571e01c6ece0e4889aecbb/src/utils/resolveId.ts#L56
  fn try_rollup_compatibility_resolve(
    &self,
    resolver: &ResolverGeneric<Fs>,
    importer: Option<&Path>,
    specifier: &str,
    original_resolution: Result<Resolution, ResolveError>,
  ) -> Result<Resolution, ResolveError> {
    if specifier.starts_with('.') || specifier.starts_with('/') {
      return original_resolution;
    }

    let importer_dir = importer
      .and_then(|importer_path| importer_path.parent())
      .and_then(|parent_dir| parent_dir.components().next().is_some().then_some(parent_dir))
      .unwrap_or(self.cwd.as_path());

    // Try resolving relative to cwd as a fallback
    let joined = self.cwd.join(specifier);
    let specifier_path = joined.normalize();
    let fallback = resolver.resolve(importer_dir, &specifier_path.to_string_lossy());
    if fallback.is_ok() { fallback } else { original_resolution }
  }
}

/// Infer module format from file extension and package.json type field
/// Reference: https://github.com/evanw/esbuild/blob/d34e79e2a998c21bb71d57b92b0017ca11756912/internal/bundler/bundler.go#L1446-L1460
fn infer_module_def_format(info: &Resolution) -> ModuleDefFormat {
  let fmt = ModuleDefFormat::from_path(info.path());
  if !matches!(fmt, ModuleDefFormat::Unknown) {
    return fmt;
  }
  let is_js_like_extension = info
    .path()
    .extension()
    .is_some_and(|ext| matches!(ext.to_str(), Some("js" | "jsx" | "ts" | "tsx")));
  if is_js_like_extension {
    if let Some(module_type) = info.module_type() {
      return match module_type {
        ModuleType::CommonJs => ModuleDefFormat::CjsPackageJson,
        ModuleType::Module => ModuleDefFormat::EsmPackageJson,
        ModuleType::Json | ModuleType::Wasm | ModuleType::Addon => ModuleDefFormat::Unknown,
      };
    }
    // `oxc_resolver` only resolves `module_type` from `package.json#type` for `.js`/`.ts`
    // extensions, following the Node.js ESM spec which has no native `.jsx`/`.tsx`. As a bundler,
    // rolldown also treats `.jsx`/`.tsx` according to the nearest `package.json#type`, so fall back
    // to reading it directly here to keep all js-like extensions consistent.
    // See https://github.com/rolldown/rolldown/issues/9690
    if let Some(ty) = info.package_json().and_then(|pkg_json| pkg_json.r#type()) {
      return match ty {
        PackageType::CommonJs => ModuleDefFormat::CjsPackageJson,
        PackageType::Module => ModuleDefFormat::EsmPackageJson,
      };
    }
  }
  ModuleDefFormat::Unknown
}

fn infer_fast_module_def_format(path: &Path, pkg_type: Option<PackageType>) -> ModuleDefFormat {
  let fmt = ModuleDefFormat::from_path(path);
  if !matches!(fmt, ModuleDefFormat::Unknown) {
    return fmt;
  }
  if path.extension().is_some_and(|ext| matches!(ext.to_str(), Some("js" | "jsx" | "ts" | "tsx")))
    && let Some(ty) = pkg_type
  {
    return match ty {
      PackageType::CommonJs => ModuleDefFormat::CjsPackageJson,
      PackageType::Module => ModuleDefFormat::EsmPackageJson,
    };
  }
  ModuleDefFormat::Unknown
}

fn split_bare_package_subpath(specifier: &str) -> Option<(&str, &str)> {
  if specifier.is_empty()
    || specifier.starts_with(['.', '/', '#', '\0'])
    || specifier.starts_with('~')
    || specifier.ends_with('/')
    || specifier.contains([':', '?', '#', '*', '\\', '%'])
  {
    return None;
  }
  if let Some(after_at) = specifier.strip_prefix('@') {
    let scope_slash = after_at.find('/')? + 1;
    if scope_slash <= 1 {
      return None;
    }
    let rest = &specifier[scope_slash + 1..];
    let sub_slash = rest.find('/')?;
    if sub_slash == 0 {
      return None;
    }
    let pkg_end = scope_slash + 1 + sub_slash;
    let subpath = &specifier[pkg_end + 1..];
    (!subpath.is_empty()).then_some((&specifier[..pkg_end], subpath))
  } else {
    let sub_slash = specifier.find('/')?;
    if sub_slash == 0 {
      return None;
    }
    let subpath = &specifier[sub_slash + 1..];
    (!subpath.is_empty()).then_some((&specifier[..sub_slash], subpath))
  }
}

fn extract_node_modules_parent<'a>(pkg_json_path: &'a Path, pkg_name: &str) -> Option<&'a Path> {
  if pkg_json_path.file_name() != Some(OsStr::new("package.json")) {
    return None;
  }
  let pkg_dir = pkg_json_path.parent()?;
  let nm_dir = if let Some((scope, name)) = pkg_name.split_once('/') {
    if pkg_dir.file_name() != Some(OsStr::new(name)) {
      return None;
    }
    let scope_dir = pkg_dir.parent()?;
    if scope_dir.file_name() != Some(OsStr::new(scope)) {
      return None;
    }
    scope_dir.parent()?
  } else {
    if pkg_dir.file_name() != Some(OsStr::new(pkg_name)) {
      return None;
    }
    pkg_dir.parent()?
  };
  if nm_dir.file_name() != Some(OsStr::new("node_modules")) {
    return None;
  }
  nm_dir.parent()
}

fn eval_simple_export_target<'a>(
  entry: &ImportsExportsEntry<'a>,
  conditions: &[String],
) -> Result<Option<&'a str>, ()> {
  match entry.kind() {
    ImportsExportsKind::String => {
      let s = entry.as_string().ok_or(())?;
      let rel = s.strip_prefix("./").ok_or(())?;
      if rel.is_empty() || rel.contains(['*', '%', '\\']) {
        return Err(());
      }
      if rel.split('/').any(|seg| {
        seg.is_empty() || seg == "." || seg == ".." || seg.eq_ignore_ascii_case("node_modules")
      }) {
        return Err(());
      }
      Ok(Some(rel))
    }
    ImportsExportsKind::Array => {
      let arr = entry.as_array().ok_or(())?;
      for item in arr.iter() {
        if let Some(res) = eval_simple_export_target(&item, conditions)? {
          return Ok(Some(res));
        }
      }
      Ok(None)
    }
    ImportsExportsKind::Map => {
      let map = entry.as_map().ok_or(())?;
      for (cond, child) in map.iter() {
        if cond == "default" || conditions.iter().any(|c| c == cond) {
          if let Some(res) = eval_simple_export_target(&child, conditions)? {
            return Ok(Some(res));
          }
        }
      }
      Ok(None)
    }
    ImportsExportsKind::Invalid => Err(()),
  }
}

fn tsconfig_matches_bare(ts: &OxcTsConfig, specifier: &str) -> bool {
  if ts.compiler_options.base_url.is_some() || !ts.references_resolved.is_empty() {
    return true;
  }
  if let Some(paths) = &ts.compiler_options.paths {
    for pattern in paths.keys() {
      if let Some((prefix, suffix)) = pattern.split_once('*') {
        if specifier.starts_with(prefix)
          && specifier.ends_with(suffix)
          && specifier.len() >= prefix.len() + suffix.len()
        {
          return true;
        }
      } else if pattern == specifier {
        return true;
      }
    }
  }
  false
}
