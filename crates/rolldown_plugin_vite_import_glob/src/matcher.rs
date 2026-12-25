use std::path::{Path, PathBuf};

use arcstr::ArcStr;
use globstar::{CompileOptions, Glob, GlobError};
use globstar_walk::WalkOptions;
use sugar_path::SugarPath;

use crate::ViteImportGlobPlugin;

impl ViteImportGlobPlugin {
  pub(crate) fn set_globs(&self, id: &str, matchers: Vec<GlobMatcher>) {
    if matchers.is_empty() {
      self.glob_matchers.remove(id);
    } else {
      self.glob_matchers.insert(ArcStr::from(id), matchers);
    }
  }
}

#[derive(Debug)]
pub struct GlobMatcher {
  cwd: PathBuf,
  patterns: Glob,
  ignore: Option<Glob>,
}

impl GlobMatcher {
  pub fn new(patterns: &[String], options: &WalkOptions) -> Result<Self, GlobError> {
    let compile = CompileOptions::default().case_insensitive(options.case_insensitive);
    // The walk reads an `ignore` pattern that ends in `/` as every file below the folder.
    let ignore: Vec<_> = options
      .ignore
      .iter()
      .map(|pattern| if pattern.ends_with('/') { format!("{pattern}**") } else { pattern.clone() })
      .collect();
    Ok(Self {
      cwd: options.cwd.clone(),
      patterns: Glob::union_with(patterns, compile.dot(options.dot))?,
      ignore: if ignore.is_empty() {
        None
      } else {
        Some(Glob::union_with(&ignore, compile.dot(true))?)
      },
    })
  }

  pub fn is_match(&self, file: &str) -> bool {
    if let Ok(file) = Path::new(file).strip_prefix(&self.cwd) {
      let file = file.to_slash_lossy();
      let file = file.as_bytes();
      return self.patterns.is_match(file)
        && !self.ignore.as_ref().is_some_and(|glob| glob.is_match(file));
    }
    false
  }
}

#[cfg(test)]
mod tests {
  use std::path::Path;

  use arcstr::ArcStr;
  use globstar_walk::WalkOptions;
  use rolldown_common::WatcherChangeKind::{self, Create, Delete, Update};
  use rolldown_plugin::{HookHotUpdateArgs, Plugin as _, PluginContext};

  use super::GlobMatcher;
  use crate::{ViteImportGlobPlugin, utils::PathWithGlob};

  /// A walk from `/p`.
  fn walk() -> WalkOptions {
    WalkOptions::new("/p")
  }

  fn matcher(patterns: &[&str], options: &WalkOptions) -> GlobMatcher {
    let patterns: Vec<_> = patterns.iter().map(ToString::to_string).collect();
    GlobMatcher::new(&patterns, options).unwrap()
  }

  /// The pattern a walk from `/p` gets for `glob`, which resolves to `path`.
  fn below_p(path: &str, glob: &str) -> String {
    PathWithGlob::new(path, glob).to_glob_below(Path::new("/p")).unwrap()
  }

  #[test]
  fn matches_files_below_cwd_only() {
    let m = matcher(&["**/*.js"], &walk());
    assert!(m.is_match("/p/src/a.js"));
    assert!(!m.is_match("/p-other/a.js"));
  }

  #[test]
  fn follows_the_dot_option() {
    let m = matcher(&["src/**/*.js", ".storybook/*.js"], &walk());
    assert!(!m.is_match("/p/src/.cache/a.js"));
    // A dot folder the glob names is matched as written.
    assert!(m.is_match("/p/.storybook/a.js"));

    let m = matcher(&["src/**/*.js"], &WalkOptions { dot: true, ..walk() });
    assert!(m.is_match("/p/src/.cache/a.js"));
  }

  #[test]
  fn reads_ignore_as_the_walk_does() {
    let ignore = vec!["**/b.js".to_owned(), "src/gen/".to_owned()];
    let m = matcher(&[".dot/*.js", "src/**/*.js"], &WalkOptions { ignore, ..walk() });
    assert!(m.is_match("/p/.dot/a.js"));
    assert!(m.is_match("/p/src/a.js"));
    // The wildcards of an ignore pattern match names that start with `.`.
    assert!(!m.is_match("/p/.dot/b.js"));
    // An ignore pattern that ends in `/` leaves out every file below the folder.
    assert!(!m.is_match("/p/src/gen/deep/a.js"));
  }

  #[test]
  fn folds_case_when_asked() {
    assert!(!matcher(&["locales/{en,zh}.js"], &walk()).is_match("/p/locales/EN.js"));

    let ignore = vec!["locales/ZH.js".to_owned()];
    let m =
      matcher(&["locales/{en,zh}.js"], &WalkOptions { case_insensitive: true, ignore, ..walk() });
    assert!(m.is_match("/p/locales/EN.js"));
    // `ignore` folds too.
    assert!(!m.is_match("/p/locales/zh.js"));
  }

  #[test]
  fn escapes_the_literal_path() {
    // `./*.js` written next to `/p/[lang]/{x}/main.js`
    let glob = below_p("/p/[lang]/{x}/*.js", "./*.js");
    assert_eq!(glob, r"\[lang\]/\{x\}/*.js");
    assert!(matcher(&[&glob], &walk()).is_match("/p/[lang]/{x}/a.js"));
    // What the user wrote stays a glob.
    assert_eq!(below_p("/p/src/[ab]/*.js", "./[ab]/*.js"), "src/[ab]/*.js");
  }

  #[test]
  fn keeps_only_the_glob_syntax_as_written() {
    // An alias or an `imports` entry added text around it.
    assert_eq!(below_p("/p/[a]/b.js", "#a/b"), r"\[a\]/b.js");
    assert_eq!(below_p("/p/[a]/[b]-*/index.js", "#a/*"), r"\[a\]/\[b\]-*/index.js");
    assert_eq!(below_p("/p/a/{b,c}/d?.js", "#a/{b,c}/d?"), "a/{b,c}/d?.js");
    assert_eq!(below_p(r"/p/a/*/\!b.js", r"#a/*/\!b"), r"a/*/\!b.js");
    assert_eq!(below_p("/p/a/*.ts", "#a/*.js"), "a/*.ts");
    // The name of the alias looks like a glob.
    assert_eq!(below_p("/p/[a]/b/*.js", "@[a]_b/*.js"), r"\[a\]/b/*.js");
    // Making the glob absolute normalized it.
    assert_eq!(below_p("/p/**/*.js", "./**//*.js"), "**/*.js");
    assert_eq!(below_p("/p/b/*.js", "./*/../b/*.js"), "b/*.js");
  }

  #[test]
  fn keeps_the_slash_of_a_root() {
    assert_eq!(PathWithGlob::new("/*.js", "./*.js").path, Path::new("/"));
    #[cfg(windows)]
    assert_eq!(PathWithGlob::new("C:/*.js", "./*.js").path, Path::new("C:/"));
  }

  #[test]
  fn reads_a_leading_bang_as_a_name() {
    // `./!a.js` written next to `/p/main.js`
    let glob = below_p("/p/!a.js", "./!a.js");
    assert_eq!(glob, r"\!a.js");
    assert!(matcher(&[&glob], &walk()).is_match("/p/!a.js"));
    // The same glob negated, as in `!./!a.js`.
    let m = matcher(&["*.js"], &WalkOptions { ignore: vec![glob], ..walk() });
    assert!(!m.is_match("/p/!a.js"));
    assert!(m.is_match("/p/b.js"));
  }

  fn plugin(owners: &[&str]) -> ViteImportGlobPlugin {
    let plugin = ViteImportGlobPlugin::default();
    for owner in owners {
      plugin.set_globs(owner, vec![matcher(&["pages/*.js"], &walk())]);
    }
    plugin
  }

  fn hot_update(
    plugin: &ViteImportGlobPlugin,
    kind: WatcherChangeKind,
    file: &str,
    modules: &[&str],
  ) -> Option<Vec<ArcStr>> {
    let modules = modules.iter().copied().map(ArcStr::from).collect();
    let args = HookHotUpdateArgs { kind, file: file.into(), modules };
    let ctx = PluginContext::new_napi_context();
    futures::executor::block_on(plugin.hot_update(&ctx, &args)).unwrap()
  }

  #[test]
  fn adds_the_owners_in_a_stable_order() {
    let plugin = plugin(&["/p/b.js", "/p/a.js"]);
    assert_eq!(
      hot_update(&plugin, Create, "/p/pages/c.js", &["/p/pages/c.js"]).unwrap(),
      ["/p/pages/c.js", "/p/a.js", "/p/b.js"]
    );
    assert_eq!(hot_update(&plugin, Delete, "/p/pages/c.js", &[]).unwrap(), ["/p/a.js", "/p/b.js"]);
  }

  #[test]
  fn declines_what_no_glob_matches() {
    let plugin = plugin(&["/p/main.js"]);
    assert_eq!(hot_update(&plugin, Update, "/p/pages/a.js", &["/p/pages/a.js"]), None);
    assert_eq!(hot_update(&plugin, Create, "/p/pages/notes.txt", &[]), None);
    // A deleted directory is reported as itself.
    assert_eq!(hot_update(&plugin, Delete, "/p/pages", &[]), None);
  }
}
