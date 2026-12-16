use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use oxc::ast::ast::{
  self, Argument, ArrayExpressionElement, Expression, ObjectPropertyKind, PropertyKey,
};
use oxc::ast_visit::{VisitJs, walk_js};
use rolldown_common::ImportAttributes;
use rolldown_ecmascript_utils::ExpressionExt;
use rolldown_plugin::{LogWithoutPlugin, PluginContext};
use rolldown_plugin_utils::{
  constants::{ViteImportGlob, ViteImportGlobValue},
  to_string_literal,
};
use rolldown_std_utils::relative_path_to_slash;
use rolldown_utils::{
  ecmascript::{to_ecma_string_literal, to_module_import_export_name_with_ascii, to_usv_str},
  indexmap::FxIndexMap,
};
use string_wizard::MagicString;
use sugar_path::SugarPath;

use crate::matcher::GlobMatcher;

pub struct GlobImportVisit<'a> {
  pub ctx: &'a PluginContext,
  pub id: &'a str,
  pub root: &'a PathBuf,
  pub restore_query_extension: bool,
  pub code: &'a str,
  pub magic_string: Option<MagicString<'a>>,
  pub import_decls: Vec<String>,
  pub errors: Vec<anyhow::Error>,
  pub is_dev_mode: bool,
  pub matchers: Vec<GlobMatcher>,
  pub glob_calls: Vec<GlobCall>,
  pub resolved_globs: FxIndexMap<String, Option<String>>,
}

impl<'ast> VisitJs<'ast> for GlobImportVisit<'_> {
  fn visit_expression(&mut self, expr: &Expression<'ast>) {
    if self.collect_glob_call(expr, ImportGlobOmitType::None) {
      return;
    }
    walk_js::walk_expression(self, expr);
  }
}

/// An `import.meta.glob` call copied out of the AST.
///
/// Its aliased globs (e.g. `$lib/*.js`) are resolved after the AST is dropped, because the AST
/// is not `Send` and can't be held across the `.await`. Blocking on the resolve instead can
/// deadlock: a blocked worker hands its core to a thread from the small blocking pool, and once
/// enough transforms block at once, no core is left to run the resolve.
pub struct GlobCall {
  span: oxc::span::Span,
  omit_type: ImportGlobOmitType,
  options: ImportGlobOptions,
  globs: Vec<String>,
}

#[derive(Debug, Default)]
pub struct ImportGlobOptions {
  eager: bool,
  exhaustive: bool,
  base: Option<String>,
  query: Option<String>,
  import: Option<String>,
  case_sensitive: Option<bool>,
  attributes: ImportAttributes,
}

struct ImportGlobFileData {
  file_path: Option<String>,
  import_path: String,
}

#[derive(Debug)]
pub struct PathWithGlob<'a> {
  pub path: String,
  pub glob: &'a str,
}

impl<'a> PathWithGlob<'a> {
  pub fn new(mut path: String, glob: &'a str) -> Self {
    let j = Self::split_path_and_glob_inner(&path, glob);
    let i = Self::find_glob_syntax(&glob[glob.len() - j..]);
    path.truncate(path.len() - i);
    Self { path, glob: &glob[glob.len() - i..] }
  }

  /// `path` is literal, so its glob syntax is escaped, like vite's `globSafeResolvedPath`.
  pub fn to_absolute_glob(&self) -> String {
    let mut glob = String::with_capacity(self.path.len() + self.glob.len());
    for char in self.path.chars() {
      if matches!(char, '\\' | '*' | '?' | '[' | ']' | '{' | '}') {
        glob.push('\\');
      }
      glob.push(char);
    }
    glob.push_str(self.glob);
    glob
  }

  fn find_glob_syntax(path: &str) -> usize {
    let mut last_slash = 0;
    for (i, b) in path.as_bytes().iter().enumerate() {
      if *b == b'/' {
        last_slash = i;
      } else if b"\\*?[]{}".contains(b) {
        return path.len() - last_slash;
      }
    }
    path.len() - last_slash
  }

  fn split_path_and_glob_inner(path: &str, glob: &str) -> usize {
    let path = path.as_bytes();
    let glob = glob.as_bytes();

    let mut num_equal = 0;
    let max_equal = path.len().min(glob.len());
    while num_equal < max_equal {
      let p = path[path.len() - 1 - num_equal];
      let g = glob[glob.len() - 1 - num_equal];
      if p != g {
        break;
      }
      num_equal += 1;
    }

    num_equal
  }
}

// `walkdir` resolves a root that is a symlink itself, so a linked directory's entries are still walked under the link's path.
fn walk_files(root: PathBuf, exhaustive: bool) -> impl Iterator<Item = walkdir::DirEntry> {
  walkdir::WalkDir::new(root)
    .sort_by(|a, b| a.file_name().cmp(b.file_name()))
    .into_iter()
    .filter_entry(move |entry| {
      exhaustive || entry.depth() == 0 || {
        let path = entry.file_name();
        if path.as_encoded_bytes().first() == Some(&b'.') {
          return false;
        }
        path.to_str().is_none_or(|s| s != "node_modules")
      }
    })
    .filter_map(Result::ok)
    .filter(|entry| !entry.file_type().is_dir())
}

/// The directories this branch walked, as canonical `(root, left through)` pairs, extended with the walk `link` opens.
/// `None` when following `link` would walk in circles.
fn follow_link(link: &Path, walked: &[(PathBuf, PathBuf)]) -> Option<Vec<(PathBuf, PathBuf)>> {
  let target = std::fs::canonicalize(link).ok()?;
  let exit = link.parent().and_then(|dir| std::fs::canonicalize(dir).ok())?;

  let mut walked = walked.to_vec();
  if let Some((_, last_exit)) = walked.last_mut() {
    *last_exit = exit;
  }

  // This is `walkdir`'s loop check: every walked pair spans the directories one walk descended through, and re-entering any of them repeats that tree.
  if walked.iter().any(|(root, exit)| target.starts_with(root) && exit.starts_with(&target)) {
    return None;
  }

  walked.push((target.clone(), target));
  Some(walked)
}

#[derive(Clone, Copy, Debug)]
enum ImportGlobOmitType {
  Keys,
  Values,
  None,
}

impl<'ast> GlobImportVisit<'_> {
  fn collect_glob_call(&mut self, expr: &Expression<'ast>, omit_type: ImportGlobOmitType) -> bool {
    let Some(call_expr) = expr.as_call_expression() else { return false };
    let ast::Expression::StaticMemberExpression(ref mem_expr) = call_expr.callee else {
      return false;
    };

    match &mem_expr.object {
      Expression::Identifier(id)
        if matches!(omit_type, ImportGlobOmitType::None) && id.name == "Object" =>
      {
        let omit_type = match mem_expr.property.name.as_str() {
          "keys" => ImportGlobOmitType::Values,
          "values" => ImportGlobOmitType::Keys,
          _ => return false,
        };
        let [arg] = call_expr.arguments.as_slice() else { return false };
        let Some(arg_expr) = arg.as_expression() else { return false };
        self.collect_glob_call(arg_expr, omit_type)
      }
      Expression::ImportMeta(_) if mem_expr.property.name == "glob" => {
        // The same checks as vite's `parseImportGlob`, in its order: argument count,
        // glob literals, then the options object.
        let arg_count = call_expr.arguments.len();
        if !(1..=2).contains(&arg_count) {
          self.errors.push(anyhow::anyhow!(
            "Invalid glob import syntax: Expected 1-2 arguments, but got {arg_count}"
          ));
          return true;
        }

        // import.meta.glob('./dir/*.js')
        let Some(globs) = Self::glob_values(&call_expr.arguments[0], &mut self.errors) else {
          return true;
        };

        // import.meta.glob(['./dir/*.js'], { import: 'setup' })
        let mut options = ImportGlobOptions::default();
        if let Some(arg) = call_expr.arguments.get(1)
          && !Self::update_options(arg, &mut options, self.ctx, &mut self.errors)
        {
          return true;
        }

        self.glob_calls.push(GlobCall { span: call_expr.span, omit_type, options, globs });
        true
      }
      _ => false,
    }
  }

  pub async fn resolve_globs(&mut self) {
    for glob in self.glob_calls.iter().flat_map(|call| &call.globs) {
      let glob = glob.strip_prefix('!').unwrap_or(glob);
      if !Self::needs_resolve(glob) || self.resolved_globs.contains_key(glob) {
        continue;
      }
      let is_sub_imports_pattern = glob.starts_with('#') && glob.contains('*');
      let mut custom = rolldown_plugin::CustomField::new();
      custom.insert(ViteImportGlob, ViteImportGlobValue(is_sub_imports_pattern));
      let resolved_id = self
        .ctx
        .resolve(
          glob,
          Some(self.id),
          Some(rolldown_plugin::PluginContextResolveOptions {
            custom: Arc::new(custom),
            ..Default::default()
          }),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .map(|resolved| {
          path_posix::normalize(&rolldown_utils::pattern_filter::normalize_path(
            resolved.id.as_str(),
          ))
          .into_owned()
        });
      self.resolved_globs.insert(glob.to_string(), resolved_id);
    }
  }

  pub fn transform(&mut self) {
    for (call_index, call) in std::mem::take(&mut self.glob_calls).into_iter().enumerate() {
      let mut files: Vec<ImportGlobFileData> = vec![];

      // {
      //   './dir/ind.js': __glob__0_0_,
      //   './dir/foo.js': () => import('./dir/foo.js'),
      //   './dir/bar.js': () => import('./dir/bar.js?raw').then((m) => m.setup),
      // }
      if self.eval_glob_expr(&call.globs, &mut files, &call.options).is_some() {
        self.generate_glob_object_expression(
          call_index,
          &files,
          &call.options,
          call.omit_type,
          call.span,
        );
      }
    }

    if !self.import_decls.is_empty() {
      self
        .magic_string
        .get_or_insert_with(|| MagicString::new(self.code))
        .prepend(self.import_decls.join("\n"));
    }
  }

  fn generate_glob_object_expression(
    &mut self,
    call_index: usize,
    files: &[ImportGlobFileData],
    options: &ImportGlobOptions,
    omit_type: ImportGlobOmitType,
    span: oxc::span::Span,
  ) {
    let import_attributes =
      if options.attributes.is_empty() || matches!(omit_type, ImportGlobOmitType::Values) {
        String::new()
      } else {
        let entries = options
          .attributes
          .iter()
          .map(|(key, value)| {
            format!(
              "{}: {}",
              to_module_import_export_name_with_ascii(key, false),
              to_ecma_string_literal(value, false)
            )
          })
          .collect::<Vec<_>>()
          .join(", ");
        if options.eager {
          format!(" with {{ {entries} }}")
        } else {
          format!(", {{ with: {{ {entries} }} }}")
        }
      };

    let properties = files.iter().enumerate().map(|(index, file_data)| {
      let import_path = &file_data.import_path;
      let formatted_file = if let Some(query) = &options.query {
        let normalized_query = if query != "?raw" && self.restore_query_extension {
          let path = Path::new(&import_path);
          let extension = path.extension().and_then(|p| p.to_str()).unwrap_or_default();
          &format!("{query}&lang.{extension}")
        } else {
          query
        };
        Cow::Owned(format!("{import_path}{normalized_query}"))
      } else {
        Cow::Borrowed(import_path)
      };

      let formatted_file = to_string_literal(&formatted_file);
      let value: Cow<'_, str> = if matches!(omit_type, ImportGlobOmitType::Values) {
        Cow::Borrowed("0")
      } else if options.eager {
        // import * as __import_glob__0_0_ from './dir/foo.js'
        // const modules = {
        //   './dir/foo.js': __import_glob__0_0_,
        // }
        let name = format!(
          "__import_glob__{}_{}_",
          itoa::Buffer::new().format(call_index),
          itoa::Buffer::new().format(index)
        );

        let module_specifier = match options.import.as_deref() {
          Some("*") | None => {
            format!("* as {name}")
          }
          Some(import) => {
            format!("{{ {} as {name} }}", to_module_import_export_name_with_ascii(import, false))
          }
        };

        self
          .import_decls
          .push(format!("import {module_specifier} from {formatted_file}{import_attributes};"));

        Cow::Owned(name)
      } else {
        // () => import('./dir/bar.js') or () => import('./dir/foo.js').then((m) => m.setup)
        Cow::Owned(match options.import.as_deref() {
          Some(import) if import != "*" => {
            format!(
              "() => import({formatted_file}{import_attributes}).then((m) => m[{}])",
              to_string_literal(import)
            )
          }
          _ => format!("() => import({formatted_file}{import_attributes})"),
        })
      };

      if let Some(file_path) = &file_data.file_path {
        (file_path, value)
      } else {
        (import_path, value)
      }
    });

    // Preserve line breaks from original code for sourcemap alignment
    let line_breaks = "\n".repeat(span.source_text(self.code).matches('\n').count());
    let replacement = match omit_type {
      ImportGlobOmitType::Keys => {
        format!(
          "[{}{line_breaks}]",
          properties.map(|(_, value)| value).collect::<Vec<_>>().join(",")
        )
      }
      ImportGlobOmitType::Values => format!(
        "{{{}{line_breaks}}}",
        properties
          .map(|(file, value)| format!("{}: {value}", to_string_literal(file)))
          .collect::<Vec<_>>()
          .join(",")
      ),
      ImportGlobOmitType::None => format!(
        "/* #__PURE__ */ Object.assign({{{}{line_breaks}}})",
        properties
          .map(|(file, value)| format!("{}: {value}", to_string_literal(file)))
          .collect::<Vec<_>>()
          .join(",")
      ),
    };

    self
      .magic_string
      .get_or_insert_with(|| string_wizard::MagicString::new(self.code))
      .update(span.start, span.end, replacement)
      .expect("update should not fail in import glob plugin");
  }
}

impl GlobImportVisit<'_> {
  fn is_virtual_module(&self) -> bool {
    // https://vite.dev/guide/api-plugin.html#virtual-modules-convention
    self.id.starts_with("virtual:") || self.id.starts_with('\0') || !self.id.contains('/')
  }

  fn needs_resolve(glob: &str) -> bool {
    !(glob.starts_with('/')
      || glob.starts_with("**")
      || glob.starts_with("./")
      || glob.starts_with("../"))
  }

  fn to_absolute_glob<'a>(
    &self,
    glob: &'a str,
    dir: &str,
    root: &str,
    base: Option<&str>,
  ) -> Option<PathWithGlob<'a>> {
    let dir = if let Some(base) = base {
      if let Some(base) = base.strip_prefix('/') {
        path_posix::join(&[root, base])
      } else {
        path_posix::join(&[dir, base])
      }
    } else {
      Cow::Borrowed(dir)
    };
    let absolute_glob = if let Some(glob) = glob.strip_prefix('/') {
      path_posix::join(&[root, glob])
    } else if glob.starts_with("**") {
      path_posix::join(&[root, glob])
    } else if glob.starts_with("./") || glob.starts_with("../") {
      path_posix::join(&[&dir, glob])
    } else {
      let resolved_id = self.resolved_globs.get(glob).and_then(Option::as_ref);
      if let Some(id) = resolved_id
        && Path::new(id.as_str()).is_absolute()
      {
        return Some(PathWithGlob::new(id.clone(), glob));
      }

      // Deliberately a warning, not an error, although vite's `toAbsoluteGlob` throws
      // here: tsdown enables this plugin by default and libraries in the wild carry
      // such globs, so the build keeps going with the call left untransformed (#6106).
      self.ctx.warn(LogWithoutPlugin {
        message: format!(
          "Invalid glob pattern: `{glob}`{} in file '{}'. Glob patterns must start with:\n  • '/' for absolute paths from project root\n  • './' or '../' for relative paths\n  • '**/' for recursive matching from project root\n  • '#' for subpath imports (with '*' wildcard)",
         resolved_id
              .map(|id| format!(" (resolved: `{id}`)"))
              .unwrap_or_default(),
          self.id.relative(self.root).display()
        ),
        ..Default::default()
      });

      return None;
    };
    Some(PathWithGlob::new(absolute_glob.into_owned(), glob))
  }

  fn relative_path(&self, path: &Path, to: Option<&Path>) -> String {
    let path = relative_path_to_slash(path, to.unwrap_or(self.root));
    if path.starts_with("./") || path.starts_with("../") {
      path
    } else {
      let prefix = if to.is_none() { "/" } else { "./" };
      format!("{prefix}{path}")
    }
  }

  fn get_common_base(&self, globs: &[PathWithGlob]) -> Cow<'_, str> {
    let Some((head, tail)) = globs.split_first() else {
      return self.root.to_slash_lossy();
    };

    let first = head.path.as_bytes();
    let mut end = first.len();
    for PathWithGlob { path, .. } in tail {
      let bytes = path.as_bytes();
      let max_len = end.min(bytes.len());

      let mut i = 0;
      let mut last_slash = 0;
      while i < max_len && first[i] == bytes[i] {
        if first[i] == b'/' {
          last_slash = i;
        }
        i += 1;
      }

      // If the walk finished at `max_len` (not a byte mismatch), `i` itself
      // may already be a deeper boundary than any separator we recorded —
      // e.g. when one path fully matched the other up to a segment split.
      if i == max_len
        && (i == first.len() || first[i] == b'/')
        && (i == bytes.len() || bytes[i] == b'/')
      {
        last_slash = i;
      }

      end = last_slash;
      if end == 0 {
        break;
      }
    }

    if end == 0 { self.root.to_slash_lossy() } else { Cow::Owned(head.path[..end].to_string()) }
  }

  fn eval_glob_expr(
    &mut self,
    values: &[String],
    files: &mut Vec<ImportGlobFileData>,
    options: &ImportGlobOptions,
  ) -> Option<()> {
    let root = Path::new(&self.root);
    let is_virtual_module = self.is_virtual_module();

    let dir = if is_virtual_module {
      root
    } else {
      let id = Path::new(self.id);
      id.parent().unwrap_or(root)
    };

    let dir_slash = dir.to_slash_lossy();
    let root_slash = root.to_slash_lossy();

    let mut is_relative = true;
    let mut positive_globs = vec![];
    for value in values.iter().filter(|value| !value.starts_with('!')) {
      positive_globs.push(self.to_absolute_glob(
        value,
        &dir_slash,
        &root_slash,
        options.base.as_deref(),
      )?);
      if !value.starts_with('.') {
        is_relative = false;
      }
    }

    let common = self.get_common_base(&positive_globs).into_owned();

    let mut negated_globs = vec![];
    for glob in values.iter().filter_map(|value| value.strip_prefix('!')) {
      // Like the `cwd` vite passes to tinyglobby, a negated `**` glob starts where the walk
      // starts, which can be outside `root`.
      negated_globs.push(if glob.starts_with("**") {
        PathWithGlob::new(path_posix::join(&[&common, glob]).into_owned(), glob)
      } else {
        self.to_absolute_glob(glob, &dir_slash, &root_slash, options.base.as_deref())?
      });
    }

    if negated_globs.is_empty() && positive_globs.is_empty() {
      return Some(());
    }

    let case_sensitive = options.case_sensitive.unwrap_or(true);
    // `fast_glob` has no case-insensitive flag, so we approximate it by lowercasing
    // both the glob (base + pattern) and the candidate path before matching. This
    // matches picomatch's `nocase` for ASCII; it may diverge on character-class
    // ranges (e.g. `[A-Z]`) or non-ASCII case folding, which is acceptable here.
    let insensitive_globs = (!case_sensitive).then(|| {
      let lower = |globs: &[PathWithGlob]| {
        globs
          .iter()
          .map(|glob| (glob.path.to_lowercase(), glob.glob.to_lowercase()))
          .collect::<Vec<_>>()
      };
      (lower(&negated_globs), lower(&positive_globs))
    });

    if is_virtual_module && is_relative && options.base.as_ref().is_none() {
      self.errors.push(anyhow::anyhow!("In virtual modules, all globs must start with '/'"));
      return None;
    }

    // Nothing can match, and the common base would be the whole root.
    if positive_globs.is_empty() {
      return Some(());
    }

    let common_path = Path::new(&common);

    if self.is_dev_mode {
      self.watch_walk_root(common_path);
      let to_absolute_globs =
        |globs: &[PathWithGlob]| globs.iter().map(PathWithGlob::to_absolute_glob).collect();
      // A glob that globstar rejects gets no matcher. The walk does not fail on it either.
      if let Ok(matcher) = GlobMatcher::new(
        to_absolute_globs(&positive_globs),
        to_absolute_globs(&negated_globs),
        options.exhaustive,
        case_sensitive,
      ) {
        self.matchers.push(matcher);
      }
    }

    let root = std::fs::canonicalize(common_path).unwrap_or_else(|_| common_path.to_path_buf());

    // `walkdir`'s `follow_links` needs `same-file`, which has no wasm implementation, so walk every directory symlink from its own root instead.
    // See https://github.com/BurntSushi/same-file/issues/68
    let mut stack =
      vec![(walk_files(common_path.to_path_buf(), options.exhaustive), vec![(root.clone(), root)])];
    while !stack.is_empty() {
      let top = stack.len() - 1;
      let Some(entry) = stack[top].0.next() else {
        stack.pop();
        continue;
      };

      let file = entry.path();

      // A linked directory is walked right here, so its files keep the position they had while `walkdir` followed links itself.
      // A link at depth 0 is the root `walkdir` already resolved, so only deeper ones open a walk.
      if entry.file_type().is_symlink() {
        let Ok(metadata) = std::fs::metadata(file) else {
          continue;
        };
        if metadata.is_dir() {
          if entry.depth() > 0 {
            let walked = follow_link(file, &stack[top].1);
            if let Some(walked) = walked {
              stack.push((walk_files(file.to_path_buf(), options.exhaustive), walked));
            }
          }
          continue;
        }
      }

      let path = file.to_slash_lossy();

      // Skip the file itself if it matches the glob pattern, to avoid self-importing.
      if self.id == path {
        continue;
      }

      let matches = match &insensitive_globs {
        None => {
          let matches_rule = |v: &PathWithGlob| -> bool {
            path.strip_prefix(&v.path).is_some_and(|path| fast_glob::glob_match(v.glob, path))
          };
          !negated_globs.iter().any(matches_rule) && positive_globs.iter().any(matches_rule)
        }
        Some((negated, positive)) => {
          let path = path.to_lowercase();
          let matches_rule = |(base, glob): &(String, String)| -> bool {
            path.strip_prefix(base).is_some_and(|path| fast_glob::glob_match(glob, path))
          };
          !negated.iter().any(matches_rule) && positive.iter().any(matches_rule)
        }
      };

      if !matches {
        continue;
      }

      let file_path = self.relative_path(file, None);
      if is_virtual_module {
        let import_path =
          if file_path.starts_with('/') { file_path } else { format!("/{file_path}") };
        let file_path = options.base.as_ref().map(|base| {
          self.relative_path(file, Some(&self.root.join(base.strip_prefix('/').unwrap_or(base))))
        });
        files.push(ImportGlobFileData { file_path, import_path });
        continue;
      }

      let import_path = self.relative_path(file, Some(dir));
      let file_path = if let Some(base) = &options.base {
        let base_path = if let Some(base) = base.strip_prefix('/') {
          self.root.join(base)
        } else {
          dir.join(base)
        };
        Some(self.relative_path(file, Some(&base_path)))
      } else if is_relative {
        None
      } else {
        Some(file_path)
      };

      files.push(ImportGlobFileData { file_path, import_path });
    }

    Some(())
  }

  /// A directory is watched with everything below it, so the walk root covers all the walk
  /// reads. The watcher can only wait for a missing path whose parent exists.
  fn watch_walk_root(&self, walk_root: &Path) {
    // The id of a virtual module can make it relative.
    if walk_root.is_absolute() {
      let path =
        walk_root.ancestors().take_while(|path| !path.exists()).last().unwrap_or(walk_root);
      self.ctx.add_watch_file(&path.to_slash_lossy());
    }
  }

  /// Reads and validates the options object like vite's `parseGlobOptions`. Returns
  /// `false` with an error pushed when a check fails; vite's error messages are kept.
  fn update_options(
    arg: &Argument,
    options: &mut ImportGlobOptions,
    ctx: &PluginContext,
    errors: &mut Vec<anyhow::Error>,
  ) -> bool {
    let Argument::ObjectExpression(obj) = arg else {
      errors.push(anyhow::anyhow!(
        "Invalid glob import syntax: Expected the second argument to be an object literal, but got \"{}\"",
        Self::argument_type_name(arg)
      ));
      return false;
    };

    // vite evaluates the whole options object with `evalValue`, so a spread or a key it
    // cannot resolve is "not static". Unknown keys and type checks run per key, in
    // order; the `base`, `query` object and `as` checks run afterwards, like vite.
    let mut as_option = None;
    let mut base_option = None;
    let mut import_option = None;
    let mut query = None;
    let mut query_object = None;
    for prop in &obj.properties {
      let ObjectPropertyKind::ObjectProperty(p) = prop else {
        errors.push(Self::not_static_error());
        return false;
      };
      let Some(key) = Self::static_property_key(&p.key) else {
        errors.push(Self::not_static_error());
        return false;
      };

      match key.as_str() {
        "as" | "import" | "base" => {
          let Some(value) = Self::string_option_value(&p.value, &key, errors) else {
            return false;
          };
          // An empty string is falsy for vite and acts like the option is absent.
          let value = (!value.is_empty()).then_some(value);
          match key.as_str() {
            "as" => as_option = value,
            "import" => import_option = value,
            _ => base_option = value,
          }
        }
        "eager" | "exhaustive" | "caseSensitive" => match p.value.get_inner_expression() {
          Expression::BooleanLiteral(bool) => match key.as_str() {
            "eager" => options.eager = bool.value,
            "exhaustive" => options.exhaustive = bool.value,
            _ => options.case_sensitive = Some(bool.value),
          },
          value => {
            Self::push_type_error(&key, "boolean", value, errors);
            return false;
          }
        },
        "query" => match p.value.get_inner_expression() {
          // A duplicate key overwrites the earlier one, like a JS object.
          Expression::ObjectExpression(query_obj) => {
            query_object = Some(query_obj);
            query = None;
          }
          value => match value.as_static_module_request() {
            // An empty string is falsy for vite and acts like the option is absent.
            Some(value) => {
              query = (!value.is_empty()).then(|| value.into_owned());
              query_object = None;
            }
            None => {
              Self::push_type_error(&key, "object or string", value, errors);
              return false;
            }
          },
        },
        // `with` is a rolldown extension for import attributes; vite's JS plugin
        // rejects it as unknown, so there is no message to align with.
        "with" => match p.value.get_inner_expression() {
          Expression::ObjectExpression(attributes) => {
            options.attributes =
              ImportAttributes::from_entries(attributes.properties.iter().filter_map(|property| {
                let property = property.as_property()?;
                let key = property.key.literal_name()?;
                let value = property.value.get_inner_expression().as_static_module_request()?;
                Some((to_usv_str(key.as_js_str()).into_owned(), value))
              }));
          }
          value => {
            Self::push_type_error(&key, "object", value, errors);
            return false;
          }
        },
        _ => {
          errors.push(anyhow::anyhow!("Unknown glob option \"{key}\""));
          return false;
        }
      }
    }

    if let Some(base) = &base_option {
      if base.starts_with('!') {
        errors.push(anyhow::anyhow!("Option \"base\" cannot start with \"!\""));
        return false;
      }
      if !base.starts_with('/') && !base.starts_with("./") && !base.starts_with("../") {
        errors.push(anyhow::anyhow!(
          "Option \"base\" must start with '/', './' or '../', but got \"{base}\""
        ));
        return false;
      }
    }
    options.base = base_option;

    if let Some(query_obj) = query_object {
      // vite checks each value is a string, number or boolean, then `stringifyQuery`s.
      let mut query_string = String::from("?");
      for prop in &query_obj.properties {
        let ObjectPropertyKind::ObjectProperty(p) = prop else {
          errors.push(Self::not_static_error());
          return false;
        };
        let Some(key) = Self::static_property_key(&p.key) else {
          errors.push(Self::not_static_error());
          return false;
        };
        let value = p.value.get_inner_expression();
        let value: Cow<'_, str> = match value {
          Expression::BooleanLiteral(v) => Cow::Borrowed(if v.value { "true" } else { "false" }),
          Expression::NumericLiteral(v) => Cow::Owned(v.value.to_string()),
          _ => match value.as_static_module_request() {
            Some(value) => value,
            None => {
              match Self::typeof_name(value) {
                Some(ty) => errors.push(anyhow::anyhow!(
                  "Expected glob option \"query.{key}\" to be of type string, number, or boolean, but got {ty}"
                )),
                None => errors.push(Self::not_static_error()),
              }
              return false;
            }
          },
        };
        if query_string.len() != 1 {
          query_string.push('&');
        }
        write!(query_string, "{key}={value}").unwrap();
      }
      // An empty object stringifies to no query at all.
      query = (query_string.len() != 1).then_some(query_string);
    }

    // `as` is deprecated but still supported, like vite's `parseGlobOptions`.
    if let Some(as_value) = &as_option {
      let force_default = matches!(as_value.as_str(), "raw" | "url");
      let import_suggestion = if force_default { ", import: 'default'" } else { "" };
      ctx.warn(LogWithoutPlugin {
        message: format!(
          "The glob option \"as\" has been deprecated in favour of \"query\". Please update `as: '{as_value}'` to `query: '?{as_value}'{import_suggestion}`."
        ),
        ..Default::default()
      });

      if force_default {
        match import_option.as_deref() {
          None => import_option = Some("default".to_string()),
          Some("default" | "*") => {}
          Some(import) => {
            errors.push(anyhow::anyhow!(
              "Option \"import\" can only be \"default\" or \"*\" when \"as\" is \"{as_value}\", but got \"{import}\""
            ));
            return false;
          }
        }
      }

      if query.is_some() {
        errors.push(anyhow::anyhow!("Options \"as\" and \"query\" cannot be used together"));
        return false;
      }
      query = Some(as_value.clone());
    }
    options.import = import_option;

    options.query =
      query.map(|query| if query.starts_with('?') { query } else { format!("?{query}") });

    true
  }

  /// The name of a statically known property key, including computed literals
  /// (`{ ['eager']: 1 }` is `eager` after evaluation, like vite's `evalValue`).
  fn static_property_key(key: &PropertyKey) -> Option<String> {
    match key {
      PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
      PropertyKey::StaticStringLiteral(str) | PropertyKey::StringLiteral(str) => {
        Some(to_usv_str(str.value).into_owned())
      }
      PropertyKey::TemplateLiteral(lit) => {
        lit.single_quasi().map(|str| to_usv_str(str).into_owned())
      }
      PropertyKey::StaticNumericLiteral(num) | PropertyKey::NumericLiteral(num) => {
        Some(num.value.to_string())
      }
      PropertyKey::StaticBigIntLiteral(int) | PropertyKey::BigIntLiteral(int) => {
        Some(int.value.to_string())
      }
      _ => None,
    }
  }

  /// A statically evaluable string option value, with vite's type check.
  fn string_option_value(
    value: &Expression,
    key: &str,
    errors: &mut Vec<anyhow::Error>,
  ) -> Option<String> {
    let value = value.get_inner_expression();
    match value.as_static_module_request() {
      Some(value) => Some(value.into_owned()),
      None => {
        Self::push_type_error(key, "string", value, errors);
        None
      }
    }
  }

  /// The JS `typeof` of a statically evaluable expression, `None` for a dynamic one.
  fn typeof_name(expr: &Expression) -> Option<&'static str> {
    match expr.get_inner_expression() {
      Expression::BooleanLiteral(_) => Some("boolean"),
      Expression::NullLiteral(_)
      | Expression::RegExpLiteral(_)
      | Expression::ObjectExpression(_)
      | Expression::ArrayExpression(_) => Some("object"),
      Expression::NumericLiteral(_) => Some("number"),
      Expression::BigIntLiteral(_) => Some("bigint"),
      Expression::StringLiteral(_) => Some("string"),
      Expression::TemplateLiteral(lit) if lit.expressions.is_empty() => Some("string"),
      Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => {
        Some("function")
      }
      Expression::Identifier(id) if id.name == "undefined" => Some("undefined"),
      _ => None,
    }
  }

  fn not_static_error() -> anyhow::Error {
    anyhow::anyhow!("Vite is unable to parse the glob options as the value is not static")
  }

  fn push_type_error(
    key: &str,
    allowed: &str,
    value: &Expression,
    errors: &mut Vec<anyhow::Error>,
  ) {
    errors.push(match Self::typeof_name(value) {
      Some(ty) => {
        anyhow::anyhow!("Expected glob option \"{key}\" to be of type {allowed}, but got {ty}")
      }
      None => Self::not_static_error(),
    });
  }

  /// An ESTree-ish node type name for the "second argument" error message.
  fn argument_type_name(arg: &Argument) -> &'static str {
    match arg {
      Argument::SpreadElement(_) => "SpreadElement",
      Argument::Identifier(_) => "Identifier",
      Argument::ArrayExpression(_) => "ArrayExpression",
      Argument::ObjectExpression(_) => "ObjectExpression",
      Argument::CallExpression(_) => "CallExpression",
      Argument::TemplateLiteral(_) => "TemplateLiteral",
      Argument::ArrowFunctionExpression(_) => "ArrowFunctionExpression",
      Argument::FunctionExpression(_) => "FunctionExpression",
      Argument::BooleanLiteral(_)
      | Argument::NullLiteral(_)
      | Argument::NumericLiteral(_)
      | Argument::BigIntLiteral(_)
      | Argument::RegExpLiteral(_)
      | Argument::StringLiteral(_) => "Literal",
      Argument::TSAsExpression(_) => "TSAsExpression",
      Argument::TSSatisfiesExpression(_) => "TSSatisfiesExpression",
      Argument::TSTypeAssertion(_) => "TSTypeAssertion",
      Argument::TSNonNullExpression(_) => "TSNonNullExpression",
      _ => "Expression",
    }
  }

  /// The glob arguments, with the literal validation of vite's `parseImportGlob`.
  fn glob_values(arg: &Argument, errors: &mut Vec<anyhow::Error>) -> Option<Vec<String>> {
    let mut values = vec![];
    match arg {
      Argument::StringLiteral(str) => values.push(to_usv_str(str.value)),
      Argument::TemplateLiteral(lit) => {
        if let Some(str) = lit.single_quasi() {
          values.push(to_usv_str(str));
        } else {
          errors.push(Self::dynamic_template_error());
          return None;
        }
      }
      Argument::ArrayExpression(array_expr) => {
        for expr in &array_expr.elements {
          match expr {
            ArrayExpressionElement::StringLiteral(str) => values.push(to_usv_str(str.value)),
            ArrayExpressionElement::TemplateLiteral(lit) => {
              if let Some(str) = lit.single_quasi() {
                values.push(to_usv_str(str));
              } else {
                errors.push(Self::dynamic_template_error());
                return None;
              }
            }
            // vite skips holes (`[, './a.js']`); its `validateLiteral(null)` returns early.
            ArrayExpressionElement::Elision(_) => {}
            _ => {
              errors.push(Self::glob_literal_error(Self::element_typeof(expr)));
              return None;
            }
          }
        }
      }
      _ => {
        errors.push(Self::glob_literal_error(Self::argument_typeof(arg)));
        return None;
      }
    }
    Some(values.into_iter().map(Cow::into_owned).collect())
  }

  /// The error for a glob that is not a string. `value_type` is the JS `typeof` of a
  /// non-string literal (`import.meta.glob(1)`); `None` covers everything else.
  fn glob_literal_error(value_type: Option<&'static str>) -> anyhow::Error {
    anyhow::anyhow!(match value_type {
      Some(ty) => {
        format!("Invalid glob import syntax: Expected glob to be a string, but got \"{ty}\"")
      }
      None => "Invalid glob import syntax: Could only use literals".to_string(),
    })
  }

  fn dynamic_template_error() -> anyhow::Error {
    anyhow::anyhow!(
      "Invalid glob import syntax: Expected glob to be a string, but got dynamic template literal"
    )
  }

  /// `typeof` of a glob literal that is not a string (`true`, `1`, `null`, `/re/`).
  fn argument_typeof(arg: &Argument) -> Option<&'static str> {
    match arg {
      Argument::BooleanLiteral(_) => Some("boolean"),
      Argument::NumericLiteral(_) => Some("number"),
      Argument::BigIntLiteral(_) => Some("bigint"),
      Argument::NullLiteral(_) | Argument::RegExpLiteral(_) => Some("object"),
      _ => None,
    }
  }

  fn element_typeof(element: &ArrayExpressionElement) -> Option<&'static str> {
    match element {
      ArrayExpressionElement::BooleanLiteral(_) => Some("boolean"),
      ArrayExpressionElement::NumericLiteral(_) => Some("number"),
      ArrayExpressionElement::BigIntLiteral(_) => Some("bigint"),
      ArrayExpressionElement::NullLiteral(_) | ArrayExpressionElement::RegExpLiteral(_) => {
        Some("object")
      }
      _ => None,
    }
  }
}
