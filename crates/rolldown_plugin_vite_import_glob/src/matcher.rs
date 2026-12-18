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
    return false;
  }
}
