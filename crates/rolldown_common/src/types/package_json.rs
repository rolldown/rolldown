use std::{
  borrow::Cow,
  path::{Path, PathBuf},
};

use arcstr::ArcStr;
use oxc_resolver::PackageType;

use crate::side_effects::SideEffects;

#[derive(Debug, Clone)]
pub struct PackageJson {
  name: Option<ArcStr>,
  version: Option<ArcStr>,
  pub r#type: Option<&'static str>,
  pub side_effects: Option<SideEffects>,
  realpath: PathBuf,
}

impl PackageJson {
  pub fn from_oxc_pkg_json(oxc_pkg_json: &oxc_resolver::PackageJson) -> Self {
    Self {
      name: oxc_pkg_json.name().map(ArcStr::from),
      version: oxc_pkg_json.version().map(ArcStr::from),
      r#type: oxc_pkg_json.r#type().map(|t| match t {
        PackageType::CommonJs => "commonjs",
        PackageType::Module => "module",
      }),
      side_effects: oxc_pkg_json.side_effects().as_ref().map(SideEffects::from_resolver),
      realpath: oxc_pkg_json.realpath.clone(),
    }
  }

  /// Realpath to `package.json`. Contains the `package.json` filename.
  pub fn realpath(&self) -> &Path {
    &self.realpath
  }

  pub fn name(&self) -> Option<&str> {
    self.name.as_deref()
  }

  pub fn version(&self) -> Option<&str> {
    self.version.as_deref()
  }

  pub fn r#type(&self) -> Option<&str> {
    self.r#type
  }

  #[cfg(test)]
  pub fn with_side_effects_for_test(side_effects: SideEffects, realpath: PathBuf) -> Self {
    Self { name: None, version: None, r#type: None, side_effects: Some(side_effects), realpath }
  }

  /// Evaluate the package allowlist, computing the package-relative path only for glob matching.
  pub fn check_side_effects_for<'a>(
    &self,
    relative_path: impl FnOnce() -> Option<Cow<'a, str>>,
  ) -> Option<bool> {
    let patterns = match self.side_effects.as_ref()? {
      SideEffects::Bool(value) => return Some(*value),
      SideEffects::String(pattern) => std::slice::from_ref(pattern),
      SideEffects::Array(patterns) => patterns.as_slice(),
    };
    if patterns.is_empty() {
      return Some(false);
    }
    let path = relative_path()?;
    let path = path.trim_start_matches("./");
    Some(patterns.iter().any(|pattern| fast_glob::glob_match(pattern, path)))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn package_with_side_effects(side_effects: &oxc_resolver::SideEffects<'_>) -> PackageJson {
    PackageJson {
      name: None,
      version: None,
      r#type: None,
      side_effects: Some(SideEffects::from_resolver(side_effects)),
      realpath: PathBuf::from("/package/package.json"),
    }
  }

  #[test]
  fn path_is_only_computed_for_glob_matching() {
    let mut package = package_with_side_effects(&oxc_resolver::SideEffects::Bool(true));
    assert_eq!(package.check_side_effects_for(|| panic!("boolean needs no path")), Some(true));
    package.side_effects = Some(SideEffects::Bool(false));
    assert_eq!(package.check_side_effects_for(|| panic!("boolean needs no path")), Some(false));
    package.side_effects = Some(SideEffects::Array(vec![]));
    assert_eq!(package.check_side_effects_for(|| panic!("empty array needs no path")), Some(false));
    package.side_effects = None;
    assert_eq!(package.check_side_effects_for(|| panic!("absent field needs no path")), None);

    let package = package_with_side_effects(&oxc_resolver::SideEffects::Array(vec![
      "styles.css",
      "./tokens/colors.js",
    ]));
    let mut calls = 0;
    assert_eq!(
      package.check_side_effects_for(|| {
        calls += 1;
        Some(Cow::Borrowed("./src/tokens/colors.js"))
      }),
      Some(true)
    );
    assert_eq!(calls, 1);
    assert_eq!(
      package.check_side_effects_for(|| Some(Cow::Borrowed("src/styles.css"))),
      Some(true)
    );
    assert_eq!(package.check_side_effects_for(|| None), None);
  }

  #[test]
  fn negative_side_effect_patterns_do_not_include_unrelated_modules() {
    let package = package_with_side_effects(&oxc_resolver::SideEffects::Array(vec![
      "**/*.css",
      "**/tokens/*.{js,ts,ts.esnext}",
      "!**/@scope/excluded/**/tokens/*.{js,ts,ts.esnext}",
      "**/configure.{js,mjs}",
    ]));

    assert_eq!(
      package.check_side_effects_for(|| Some(Cow::Borrowed("src/index.mjs"))),
      Some(false)
    );
    assert_eq!(
      package.check_side_effects_for(|| Some(Cow::Borrowed("src/configure.mjs"))),
      Some(true)
    );
    assert_eq!(
      package.check_side_effects_for(|| Some(Cow::Borrowed("src/styles.css"))),
      Some(true)
    );
    assert_eq!(
      package.check_side_effects_for(|| Some(Cow::Borrowed("src/tokens/colors.js"))),
      Some(true)
    );

    let only_negative =
      package_with_side_effects(&oxc_resolver::SideEffects::Array(vec!["!**/excluded/**"]));
    assert_eq!(
      only_negative.check_side_effects_for(|| Some(Cow::Borrowed("src/index.mjs"))),
      Some(false)
    );

    let negative_string =
      package_with_side_effects(&oxc_resolver::SideEffects::String("!**/excluded/**"));
    assert_eq!(
      negative_string.check_side_effects_for(|| Some(Cow::Borrowed("src/index.mjs"))),
      Some(false)
    );
  }

  #[test]
  fn leading_bang_patterns_match_literally() {
    let package =
      package_with_side_effects(&oxc_resolver::SideEffects::Array(vec!["!weird/dir/effect.js"]));

    assert_eq!(
      package.check_side_effects_for(|| Some(Cow::Borrowed("!weird/dir/effect.js"))),
      Some(true)
    );
    assert_eq!(
      package.check_side_effects_for(|| Some(Cow::Borrowed("weird/dir/effect.js"))),
      Some(false)
    );
  }
}
