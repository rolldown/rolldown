use std::{path::Path, sync::Arc};

use rolldown_utils::{
  concat_string, dataurl::is_data_url, ecmascript::escape_line_terminators,
  stabilize_id::stabilize_id,
};

use super::module_id::ModuleId;
use crate::{
  ImportAttributes, JsModuleMeta, ModuleDefFormat, PackageJson, side_effects::HookSideEffects,
};

#[derive(Debug, Clone, Copy)]
pub enum ResolvedExternal {
  Bool(bool),
  Absolute,
  Relative,
}

impl Default for ResolvedExternal {
  fn default() -> Self {
    ResolvedExternal::Bool(false)
  }
}

impl ResolvedExternal {
  pub fn is_external(&self) -> bool {
    match self {
      ResolvedExternal::Bool(b) => *b,
      _ => true,
    }
  }
}

impl From<bool> for ResolvedExternal {
  fn from(b: bool) -> Self {
    ResolvedExternal::Bool(b)
  }
}

#[derive(Debug, Default, Clone)]
pub struct ResolvedId {
  pub id: ModuleId,
  pub attributes: ImportAttributes,
  pub module_def_format: ModuleDefFormat,
  pub external: ResolvedExternal,
  // If the js side is return object, the relative id is finally id, else it will be converted to an absolute id
  pub normalize_external_id: Option<bool>,
  pub package_json: Option<Arc<PackageJson>>,
  pub side_effects: Option<HookSideEffects>,
  pub is_external_without_side_effects: bool,
  /// Set when a JS hook returned this resolution as an object. JS keeps the `meta` of that
  /// result under this receipt, and a module created from this resolution starts with it.
  pub module_options_receipt: Option<u32>,
  /// The `meta` of this resolution, when the persistent cache saves it or gave it back. A module
  /// created from a reused resolution starts with it, since JS holds no receipt for it.
  pub js_meta: Option<Arc<JsModuleMeta>>,
}

impl ResolvedId {
  /// Finishes a resolution: the attributes the import resolved with become part of the module
  /// id when `experimental.importAttributes` is enabled, and are dropped otherwise. An external
  /// keeps them either way, since the output renders them.
  #[must_use]
  pub fn finalize_attributes(mut self, import_attributes_enabled: bool) -> Self {
    let attributes = std::mem::take(&mut self.attributes);
    if (import_attributes_enabled || self.external.is_external()) && !attributes.is_empty() {
      self.id = ModuleId::with_attributes(self.id.raw_id(), &attributes);
      self.attributes = attributes;
    }
    self
  }

  /// Create a dummy ResolvedId, which is not exists in the file system
  /// note: A dummy `ResolvedId` usually used with `DUMMY_MODULE_IDX`
  pub fn make_dummy() -> Self {
    Self {
      id: ModuleId::default(),
      attributes: ImportAttributes::default(),
      module_def_format: ModuleDefFormat::Unknown,
      external: false.into(),
      normalize_external_id: None,
      package_json: None,
      side_effects: None,
      is_external_without_side_effects: false,
      module_options_receipt: None,
      js_meta: None,
    }
  }

  /// Created a pretty string representation of the path for diagnostics. The path
  /// 1. doesn't guarantee to be unique
  /// 2. relative to the cwd
  /// 3. has its line terminators escaped, so it can go in a `//` comment
  pub fn debug_id(&self, cwd: impl AsRef<Path>) -> String {
    self.format_debug_id(|path| stabilize_id(path, cwd.as_ref()))
  }

  /// The [`Self::debug_id`] that the output shows. A file in a `node_modules` outside the cwd
  /// shows its path from the last `node_modules`, since a package manager can install packages
  /// in a store outside the project, like the global virtual store of pnpm, and the path to that
  /// store differs between machines. A `node_modules` in a parent directory of the cwd, like the
  /// root of a monorepo, keeps the full path, since that path is the same on every machine.
  pub fn output_debug_id(&self, cwd: impl AsRef<Path>) -> String {
    self.format_debug_id(|path| {
      let mut id = stabilize_id(path, cwd.as_ref());
      // An absolute result is a path on another drive or share.
      let outside_cwd = id.starts_with("../") || Path::new(&id).is_absolute();
      let in_parent_node_modules = id.trim_start_matches("../").starts_with("node_modules/");
      if outside_cwd
        && !in_parent_node_modules
        && let Some(idx) = id.rfind("/node_modules/")
      {
        id.drain(..=idx);
      }
      id
    })
  }

  fn format_debug_id(&self, stabilize: impl Fn(&str) -> String) -> String {
    // Keep the source phase marker, so the two modules of one file stay apart.
    let raw_id = self.id.without_attributes();
    let debug_id = if is_data_url(raw_id) {
      concat_string!("<", raw_id, ">")
    } else if let Some(original) = self.id.strip_empty_prefix() {
      concat_string!("(ignored) ", stabilize(original))
    } else {
      stabilize(raw_id)
    };
    let debug_id = match self.attributes.to_with_clause(false) {
      Some(with_clause) => concat_string!(debug_id, " ", with_clause),
      None => debug_id,
    };
    escape_line_terminators(debug_id)
  }

  /// `package.json#sideEffects` for this id, relative to the package root.
  ///
  /// A plugin `resolveId` hook can return a non-absolute id (e.g. virtual `\0dep`)
  /// together with a `packageJsonPath`, so `package_json` is populated even when the
  /// id is not a `Path` kind. The raw id is still treated as a path so `sideEffects`
  /// stays in effect for those modules.
  pub fn package_json_side_effects(&self) -> Option<bool> {
    let package_json = self.package_json.as_ref()?;
    package_json.check_side_effects_for(|| {
      let package_root = package_json.realpath().parent()?;
      let relative_path = self.id.relative_path(package_root);
      let path = relative_path
        .into_os_string()
        .into_string()
        .unwrap_or_else(|path| path.to_string_lossy().into_owned());
      Some(path.into())
    })
  }
}

#[test]
fn debug_id_escapes_comments_without_changing_module_identity() {
  use rolldown_std_utils::PathExt as _;

  let cwd = std::env::current_dir().unwrap();
  for suffix in ["plain", "—…😀", "\n\r\u{2028}\u{2029}", r"\n\r\u2028\u2029"] {
    let escaped = suffix
      .replace('\n', "\\n")
      .replace('\r', "\\r")
      .replace('\u{2028}', "\\u2028")
      .replace('\u{2029}', "\\u2029");
    for (id, expected) in [
      (ModuleId::new(format!("bare:{suffix}")), format!("bare:{escaped}")),
      (ModuleId::new(format!("\0virtual:{suffix}")), format!("\\0virtual:{escaped}")),
      (ModuleId::new_empty(&format!("bare:{suffix}")), format!("(ignored) bare:{escaped}")),
      (
        ModuleId::new(format!("data:text/javascript,{suffix}")),
        format!("<data:text/javascript,{escaped}>"),
      ),
    ] {
      let resolved = ResolvedId { id: id.clone(), ..Default::default() };
      let stable_id = id.stabilize(&cwd);
      assert_eq!(resolved.debug_id(&cwd), expected);
      assert_eq!(resolved.id, id);
      assert_eq!(resolved.id.stabilize(&cwd), stable_id);
    }
  }
  let path = cwd.join("module\n\r\u{2028}\u{2029}.js");
  let resolved = ResolvedId { id: ModuleId::new(path.expect_to_str()), ..Default::default() };
  assert_eq!(resolved.debug_id(&cwd), r"module\n\r\u2028\u2029.js");
  assert_eq!(resolved.id.as_str(), path.expect_to_str());
}

#[test]
fn output_debug_id_leaves_out_install_paths_outside_cwd() {
  use rolldown_std_utils::PathExt as _;

  // Joins segment by segment, so the id has native separators like a resolved id.
  let join = |base: &Path, path: &str| path.split('/').fold(base.to_path_buf(), |p, s| p.join(s));
  let root = std::env::current_dir().unwrap();
  let cwd = join(&root, "apps/web");
  let store = join(&root, "store/v11/links/@scope/pkg/1.0.0/hash/node_modules/@scope/pkg/index.js");
  for (id, debug_id, output_debug_id) in [
    (
      ModuleId::new(
        join(&cwd, "node_modules/.pnpm/a@1.0.0/node_modules/a/index.js").expect_to_str(),
      ),
      "node_modules/.pnpm/a@1.0.0/node_modules/a/index.js",
      "node_modules/.pnpm/a@1.0.0/node_modules/a/index.js",
    ),
    (
      ModuleId::new(store.expect_to_str()),
      "../../store/v11/links/@scope/pkg/1.0.0/hash/node_modules/@scope/pkg/index.js",
      "node_modules/@scope/pkg/index.js",
    ),
    (
      ModuleId::new_empty(store.expect_to_str()),
      "(ignored) ../../store/v11/links/@scope/pkg/1.0.0/hash/node_modules/@scope/pkg/index.js",
      "(ignored) node_modules/@scope/pkg/index.js",
    ),
    (
      ModuleId::new(
        join(&root, "node_modules/.pnpm/b@1.0.0/node_modules/b/index.js").expect_to_str(),
      ),
      "../../node_modules/.pnpm/b@1.0.0/node_modules/b/index.js",
      "../../node_modules/.pnpm/b@1.0.0/node_modules/b/index.js",
    ),
    (
      ModuleId::new(join(&root, "shared/index.js").expect_to_str()),
      "../../shared/index.js",
      "../../shared/index.js",
    ),
  ] {
    let resolved = ResolvedId { id, ..Default::default() };
    assert_eq!(resolved.debug_id(&cwd), debug_id);
    assert_eq!(resolved.output_debug_id(&cwd), output_debug_id);
  }
}
