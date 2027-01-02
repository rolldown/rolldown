use std::borrow::Cow;
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use globstar::escape;
use globstar_walk::{Walk, WalkOptions};
use oxc::ast::ast::{
  self, Argument, CallExpression, Expression, ObjectExpression, ObjectPropertyKind, UnaryOperator,
};
use oxc::ast_visit::{VisitJs, walk_js};
use oxc::diagnostics::OxcDiagnostic;
use oxc::span::{GetSpan, Span};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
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

/// The bytes that ufo's `encodeQueryValue` encodes.
const QUERY_VALUE: &AsciiSet = &CONTROLS
  .add(b' ')
  .add(b'"')
  .add(b'#')
  .add(b'%')
  .add(b'&')
  .add(b'+')
  .add(b'/')
  .add(b'<')
  .add(b'>')
  .add(b'[')
  .add(b'\\')
  .add(b']')
  .add(b'{')
  .add(b'}');

/// The bytes that ufo's `encodeQueryKey` encodes.
const QUERY_KEY: &AsciiSet = &QUERY_VALUE.add(b'=');

pub struct GlobImportVisit<'a> {
  pub ctx: &'a PluginContext,
  pub id: &'a str,
  pub root: &'a PathBuf,
  pub restore_query_extension: bool,
  pub code: &'a str,
  pub magic_string: Option<MagicString<'a>>,
  pub import_decls: Vec<String>,
  pub errors: Vec<OxcDiagnostic>,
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
  span: Span,
  omit_type: ImportGlobOmitType,
  options: ImportGlobOptions,
  globs: Vec<String>,
}

#[derive(Debug, Default)]
pub struct ImportGlobOptions {
  eager: bool,
  defer: bool,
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

  /// The glob below `base`. The literal path is escaped, and so is a `!` the glob starts with,
  /// which would otherwise read as a negation.
  pub fn to_glob_below(&self, base: &Path) -> Option<String> {
    let rest = Path::new(&self.path).strip_prefix(base).ok()?.to_slash_lossy();
    let glob = self.glob.trim_start_matches('/');
    Some(if !rest.is_empty() {
      format!("{}/{glob}", escape(&rest))
    } else if glob.starts_with('!') {
      format!("\\{glob}")
    } else {
      glob.to_owned()
    })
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

/// The deepest directory all `globs` lie in, like vite's `getCommonBase`, so it can be a root:
/// `/`, or `C:/` on Windows. `None` when there are no globs, or when they lie on different
/// Windows drives, where no one walk reaches them all.
fn get_common_base<'a>(globs: &'a [PathWithGlob]) -> Option<&'a Path> {
  let (head, tail) = globs.split_first()?;
  let mut base = Path::new(&head.path);
  for glob in tail {
    while !Path::new(&glob.path).starts_with(base) {
      base = base.parent()?;
    }
  }
  Some(base)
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
        match self.parse_glob_call(call_expr) {
          Ok((globs, options)) => {
            self.glob_calls.push(GlobCall { span: call_expr.span, omit_type, options, globs });
          }
          Err(error) => self.errors.push(error),
        }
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
      if call.options.eager
        && call.options.defer
        && call.options.import.as_deref().is_some_and(|import| import != "*")
      {
        self.errors.push(
          OxcDiagnostic::error(
            "Invalid glob import options: `phase: \"defer\"` with `eager: true` cannot be used with named `import`",
          )
          .with_label(call.span),
        );
        continue;
      }

      let mut files: Vec<ImportGlobFileData> = vec![];

      // {
      //   './dir/ind.js': __glob__0_0_,
      //   './dir/foo.js': () => import('./dir/foo.js'),
      //   './dir/bar.js': () => import('./dir/bar.js?raw').then((m) => m.setup),
      // }
      if self.eval_glob_expr(&call, &mut files).is_some() {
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
    span: Span,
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

        let import_keyword = if options.defer { "import defer" } else { "import" };
        self.import_decls.push(format!(
          "{import_keyword} {module_specifier} from {formatted_file}{import_attributes};"
        ));

        Cow::Owned(name)
      } else {
        // () => import('./dir/bar.js') or () => import.defer('./dir/bar.js')
        let import_callee = if options.defer { "import.defer" } else { "import" };
        Cow::Owned(match options.import.as_deref() {
          Some(import) if import != "*" => {
            format!(
              "() => {import_callee}({formatted_file}{import_attributes}).then((m) => m[{}])",
              to_string_literal(import)
            )
          }
          _ => format!("() => {import_callee}({formatted_file}{import_attributes})"),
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

  fn eval_glob_expr(&mut self, call: &GlobCall, files: &mut Vec<ImportGlobFileData>) -> Option<()> {
    let GlobCall { globs: values, options, span, .. } = call;
    if values.is_empty() {
      return Some(());
    }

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

    // The directory the globs share, which vite gives tinyglobby as `cwd`. The walk starts there.
    let base = get_common_base(&positive_globs).unwrap_or(root);

    // As in vite, negated globs are read below `base`: a `**` glob starts there, and one that
    // starts above it leaves nothing out.
    let mut ignore = vec![];
    for glob in values.iter().filter_map(|value| value.strip_prefix('!')) {
      if glob.starts_with("**") {
        ignore.push(glob.to_owned());
      } else {
        let glob = self.to_absolute_glob(glob, &dir_slash, &root_slash, options.base.as_deref())?;
        ignore.extend(glob.to_glob_below(base));
      }
    }

    let case_sensitive = options.case_sensitive.unwrap_or(true);

    if is_virtual_module && is_relative && options.base.as_ref().is_none() {
      self.errors.push(
        OxcDiagnostic::error("In virtual modules, all globs must start with '/'").with_label(*span),
      );
      return None;
    }

    // Nothing can match, and the common base would be the whole root.
    if positive_globs.is_empty() {
      return Some(());
    }

    // A glob that ends in `/` names a folder, so it imports nothing, as in vite; the walk would
    // read it as every file below.
    let patterns: Vec<_> = positive_globs
      .iter()
      .filter(|glob| !glob.glob.ends_with('/'))
      .filter_map(|glob| glob.to_glob_below(base))
      .collect();
    if patterns.is_empty() {
      return Some(());
    }
    // As in vite, `node_modules` is left out below `base`, so one that `base` lies in is kept.
    if !options.exhaustive {
      ignore.push("**/node_modules/**".to_owned());
    }
    let walk_options = WalkOptions {
      dot: options.exhaustive,
      case_insensitive: !case_sensitive,
      ignore,
      ..WalkOptions::new(base)
    };

    let invalid_pattern = |err: &dyn Display| {
      OxcDiagnostic::error(format!("Invalid glob import pattern: {err}")).with_label(*span)
    };
    if self.is_dev_mode {
      for glob in &positive_globs {
        self.watch_glob_base(Path::new(&glob.path));
      }
      let matcher = GlobMatcher::new(&patterns, &walk_options)
        .map_err(|err| self.errors.push(invalid_pattern(&err)))
        .ok()?;
      self.matchers.push(matcher);
    }

    // A folder that cannot be read is skipped, as in tinyglobby. The files are sorted by path,
    // like vite, and the file itself is left out, to avoid self-importing.
    let mut found: Vec<_> = Walk::from_patterns(&patterns, walk_options)
      .map_err(|err| self.errors.push(invalid_pattern(&err)))
      .ok()?
      .filter_map(Result::ok)
      .map(|entry| entry.path().to_slash_lossy().into_owned())
      .filter(|file| file != self.id)
      .collect();
    found.sort_unstable();
    for file in &found {
      let file = Path::new(file);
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

  /// A directory is watched with everything below it, so a glob's base covers every file the
  /// glob can match. The walk root would not do: it is `/` for globs that share no other
  /// directory. The watcher can only wait for a missing path whose parent exists.
  fn watch_glob_base(&self, base: &Path) {
    // The id of a virtual module can make it relative.
    if base.is_absolute() {
      let path = base.ancestors().take_while(|path| !path.exists()).last().unwrap_or(base);
      self.ctx.add_watch_file(&path.to_slash_lossy());
    }
  }
}

/// The value of a literal, or of `!` or `-` on one, since minifiers write `true` as `!0`.
enum StaticValue<'a, 'ast> {
  String(Cow<'ast, str>),
  Boolean(bool),
  Number(f64),
  Object(&'a ObjectExpression<'ast>),
  /// A value no option takes: its `typeof`, or `null`, `array` or `regexp`.
  Other(&'static str),
}

impl<'a, 'ast> StaticValue<'a, 'ast> {
  fn new(expr: &'a Expression<'ast>) -> Option<Self> {
    let expr = expr.get_inner_expression();
    Some(match expr {
      Expression::StringLiteral(_) | Expression::TemplateLiteral(_) => {
        Self::String(expr.as_static_module_request()?)
      }
      Expression::BooleanLiteral(lit) => Self::Boolean(lit.value),
      Expression::NumericLiteral(lit) => Self::Number(lit.value),
      Expression::ObjectExpression(object) => Self::Object(object),
      Expression::UnaryExpression(unary) => match (unary.operator, Self::new(&unary.argument)?) {
        (UnaryOperator::LogicalNot, Self::Boolean(value)) => Self::Boolean(!value),
        (UnaryOperator::LogicalNot, Self::Number(value)) => Self::Boolean(value == 0.0),
        (UnaryOperator::UnaryNegation, Self::Number(value)) => Self::Number(-value),
        _ => return None,
      },
      Expression::NullLiteral(_) => Self::Other("null"),
      Expression::ArrayExpression(_) => Self::Other("array"),
      Expression::RegExpLiteral(_) => Self::Other("regexp"),
      Expression::BigIntLiteral(_) => Self::Other("bigint"),
      Expression::ArrowFunctionExpression(_)
      | Expression::FunctionExpression(_)
      | Expression::ClassExpression(_) => Self::Other("function"),
      Expression::Identifier(id) if id.name == "undefined" => Self::Other("undefined"),
      _ => return None,
    })
  }

  fn kind(&self) -> &'static str {
    match self {
      Self::String(_) => "string",
      Self::Boolean(_) => "boolean",
      Self::Number(_) => "number",
      Self::Object(_) => "object",
      Self::Other(type_of) => type_of,
    }
  }
}

// The checks of vite's `parseImportGlob` and `parseGlobOptions`.
impl<'ast> GlobImportVisit<'_> {
  fn parse_glob_call(
    &self,
    call: &CallExpression<'ast>,
  ) -> Result<(Vec<String>, ImportGlobOptions), OxcDiagnostic> {
    let (globs, options) = match call.arguments.as_slice() {
      [globs] => (globs, None),
      [globs, options] => (globs, Some(options)),
      arguments => {
        return Err(
          OxcDiagnostic::error(format!(
            "Invalid glob import syntax: Expected 1-2 arguments, but got {}",
            arguments.len()
          ))
          .with_label(call.span),
        );
      }
    };

    // import.meta.glob('./dir/*.js')
    let globs = Self::parse_globs(globs)?;

    // import.meta.glob(['./dir/*.js'], { import: 'setup' })
    let options = match options {
      Some(argument) => match argument.as_expression().map(Expression::get_inner_expression) {
        Some(Expression::ObjectExpression(options)) => self.parse_options(options)?,
        expression => {
          // As in vite, the error reports the ESTree type of the second argument.
          let type_name = match expression {
            Some(expr) => Self::estree_type_name(expr),
            None => "SpreadElement",
          };
          return Err(
            OxcDiagnostic::error(format!(
              "Invalid glob import syntax: Expected the second argument to be an object literal, but got \"{type_name}\""
            ))
            .with_label(argument.span()),
          );
        }
      },
      None => ImportGlobOptions::default(),
    };

    Ok((globs, options))
  }

  fn parse_globs(argument: &Argument<'ast>) -> Result<Vec<String>, OxcDiagnostic> {
    match argument.as_expression().map(Expression::get_inner_expression) {
      Some(Expression::ArrayExpression(array)) => array
        .elements
        .iter()
        .filter(|element| !element.is_elision())
        .map(|element| Self::parse_glob(element.as_expression(), element.span()))
        .collect(),
      glob => Ok(vec![Self::parse_glob(glob, argument.span())?]),
    }
  }

  /// `glob` is `None` for a spread.
  fn parse_glob(glob: Option<&Expression<'ast>>, span: Span) -> Result<String, OxcDiagnostic> {
    let reason = match glob.and_then(StaticValue::new) {
      Some(StaticValue::String(glob)) => return Ok(glob.into_owned()),
      Some(value) => {
        Cow::Owned(format!("Expected glob to be a string, but got \"{}\"", value.kind()))
      }
      None => Cow::Borrowed(match glob.map(Expression::get_inner_expression) {
        Some(Expression::TemplateLiteral(_)) => {
          "Expected glob to be a string, but got dynamic template literal"
        }
        _ => "Could only use literals",
      }),
    };
    Err(OxcDiagnostic::error(format!("Invalid glob import syntax: {reason}")).with_label(span))
  }

  /// The ESTree type name of an expression, as reported in vite's errors.
  fn estree_type_name(expr: &Expression<'ast>) -> &'static str {
    match expr {
      Expression::BooleanLiteral(_)
      | Expression::NullLiteral(_)
      | Expression::NumericLiteral(_)
      | Expression::BigIntLiteral(_)
      | Expression::RegExpLiteral(_)
      | Expression::StringLiteral(_) => "Literal",
      Expression::TemplateLiteral(_) => "TemplateLiteral",
      Expression::Identifier(_) => "Identifier",
      Expression::ImportMeta(_) | Expression::NewTarget(_) => "MetaProperty",
      Expression::Super(_) => "Super",
      Expression::ArrayExpression(_) => "ArrayExpression",
      Expression::ArrowFunctionExpression(_) => "ArrowFunctionExpression",
      Expression::AssignmentExpression(_) => "AssignmentExpression",
      Expression::AwaitExpression(_) => "AwaitExpression",
      Expression::BinaryExpression(_) | Expression::PrivateInExpression(_) => "BinaryExpression",
      Expression::CallExpression(_) => "CallExpression",
      Expression::ChainExpression(_) => "ChainExpression",
      Expression::ClassExpression(_) => "ClassExpression",
      Expression::ConditionalExpression(_) => "ConditionalExpression",
      Expression::FunctionExpression(_) => "FunctionExpression",
      Expression::ImportExpression(_) => "ImportExpression",
      Expression::LogicalExpression(_) => "LogicalExpression",
      Expression::NewExpression(_) => "NewExpression",
      Expression::ObjectExpression(_) => "ObjectExpression",
      Expression::ParenthesizedExpression(_) => "ParenthesizedExpression",
      Expression::SequenceExpression(_) => "SequenceExpression",
      Expression::TaggedTemplateExpression(_) => "TaggedTemplateExpression",
      Expression::ThisExpression(_) => "ThisExpression",
      Expression::UnaryExpression(_) => "UnaryExpression",
      Expression::UpdateExpression(_) => "UpdateExpression",
      Expression::YieldExpression(_) => "YieldExpression",
      Expression::JSXElement(_) => "JSXElement",
      Expression::JSXFragment(_) => "JSXFragment",
      Expression::TSAsExpression(_) => "TSAsExpression",
      Expression::TSSatisfiesExpression(_) => "TSSatisfiesExpression",
      Expression::TSTypeAssertion(_) => "TSTypeAssertion",
      Expression::TSNonNullExpression(_) => "TSNonNullExpression",
      Expression::TSInstantiationExpression(_) => "TSInstantiationExpression",
      Expression::V8IntrinsicExpression(_) => "V8IntrinsicExpression",
      Expression::ComputedMemberExpression(_)
      | Expression::StaticMemberExpression(_)
      | Expression::PrivateFieldExpression(_) => "MemberExpression",
    }
  }

  fn parse_options(
    &self,
    object: &ObjectExpression<'ast>,
  ) -> Result<ImportGlobOptions, OxcDiagnostic> {
    // As in vite, an empty string is the same as no option.
    let non_empty = |value: Cow<'_, str>| (!value.is_empty()).then(|| value.into_owned());

    let mut options = ImportGlobOptions::default();
    let mut as_option = None;
    for property in &object.properties {
      let (key, value) = Self::parse_property(property)?;
      let kind = value.kind();
      let error = |message: String| Err(OxcDiagnostic::error(message).with_label(property.span()));
      let type_error = |expected: &str| {
        error(format!("Expected glob option \"{key}\" to be of type {expected}, but got {kind}"))
      };

      match (key.as_str(), value) {
        ("eager", StaticValue::Boolean(value)) => options.eager = value,
        ("exhaustive", StaticValue::Boolean(value)) => options.exhaustive = value,
        ("caseSensitive", StaticValue::Boolean(value)) => options.case_sensitive = Some(value),
        ("as", StaticValue::String(value)) => as_option = non_empty(value),
        ("import", StaticValue::String(value)) => options.import = non_empty(value),
        ("base", StaticValue::String(base)) => {
          if base.starts_with('!') {
            return error("Option \"base\" cannot start with \"!\"".to_owned());
          }
          if !base.is_empty() && !["/", "./", "../"].iter().any(|prefix| base.starts_with(prefix)) {
            return error(format!(
              "Option \"base\" must start with '/', './' or '../', but got \"{base}\""
            ));
          }
          options.base = non_empty(base);
        }
        ("query", StaticValue::String(query)) => options.query = non_empty(query),
        ("query", StaticValue::Object(query)) => options.query = Self::stringify_query(query)?,
        // `phase` and `with` are rolldown extensions. Vite's JS plugin rejects them.
        ("phase", StaticValue::String(phase)) => {
          options.defer = match phase.as_ref() {
            "defer" => true,
            "evaluation" => false,
            _ => {
              return error(format!(
                "Expected glob option \"phase\" to be \"defer\" or \"evaluation\", but got \"{phase}\""
              ));
            }
          };
        }
        ("with", StaticValue::Object(attributes)) => {
          options.attributes = Self::parse_attributes(attributes)?;
        }
        ("eager" | "exhaustive" | "caseSensitive", _) => return type_error("boolean"),
        ("as" | "import" | "base" | "phase", _) => return type_error("string"),
        ("query", _) => return type_error("object or string"),
        ("with", _) => return type_error("object"),
        _ => return error(format!("Unknown glob option \"{key}\"")),
      }
    }

    if let Some(as_option) = as_option {
      let implies_default = matches!(as_option.as_str(), "raw" | "url");
      let import_suggestion = if implies_default { ", import: 'default'" } else { "" };
      self.ctx.warn(LogWithoutPlugin {
        message: format!(
          "The glob option \"as\" has been deprecated in favour of \"query\". Please update `as: '{as_option}'` to `query: '?{as_option}'{import_suggestion}`."
        ),
        id: Some(self.id.to_owned()),
        ..Default::default()
      });

      if implies_default {
        let import = options.import.get_or_insert_with(|| "default".to_owned());
        if !matches!(import.as_str(), "default" | "*") {
          return Err(
            OxcDiagnostic::error(format!(
              "Option \"import\" can only be \"default\" or \"*\" when \"as\" is \"{as_option}\", but got \"{import}\""
            ))
            .with_label(object.span),
          );
        }
      }
      if options.query.is_some() {
        return Err(
          OxcDiagnostic::error("Options \"as\" and \"query\" cannot be used together")
            .with_label(object.span),
        );
      }
      options.query = Some(as_option);
    }

    if let Some(query) = &mut options.query
      && !query.starts_with('?')
    {
      query.insert(0, '?');
    }

    Ok(options)
  }

  /// Like ufo's `stringifyQuery`, which vite uses.
  fn stringify_query(query: &ObjectExpression<'ast>) -> Result<Option<String>, OxcDiagnostic> {
    let encode = |text: &str, set| utf8_percent_encode(text, set).to_string().replace("%20", "+");
    let mut result = String::new();
    for property in &query.properties {
      let (key, value) = Self::parse_property(property)?;
      let value = match value {
        StaticValue::String(value) => value,
        StaticValue::Boolean(value) => Cow::Owned(value.to_string()),
        StaticValue::Number(value) => Cow::Owned(value.to_string()),
        value => {
          return Err(
            OxcDiagnostic::error(format!(
              "Expected glob option \"query.{key}\" to be of type string, number, or boolean, but got {}",
              value.kind()
            ))
            .with_label(property.span()),
          );
        }
      };
      result.push(if result.is_empty() { '?' } else { '&' });
      result += &encode(&key, QUERY_KEY);
      if !value.is_empty() {
        result.push('=');
        result += &encode(&value, QUERY_VALUE);
      }
    }
    Ok((!result.is_empty()).then_some(result))
  }

  fn parse_attributes(
    attributes: &ObjectExpression<'ast>,
  ) -> Result<ImportAttributes, OxcDiagnostic> {
    let entries = attributes
      .properties
      .iter()
      .map(|property| match Self::parse_property(property)? {
        (key, StaticValue::String(value)) => Ok((key, value)),
        (key, value) => Err(
          OxcDiagnostic::error(format!(
            "Expected glob option \"with.{key}\" to be of type string, but got {}",
            value.kind()
          ))
          .with_label(property.span()),
        ),
      })
      .collect::<Result<Vec<_>, _>>()?;
    Ok(ImportAttributes::from_entries(entries))
  }

  fn parse_property<'a>(
    property: &'a ObjectPropertyKind<'ast>,
  ) -> Result<(String, StaticValue<'a, 'ast>), OxcDiagnostic> {
    property
      .as_property()
      .and_then(|property| {
        let key = property.key.static_name()?;
        Some((to_usv_str(key.as_js_str()).into_owned(), StaticValue::new(&property.value)?))
      })
      .ok_or_else(|| {
        OxcDiagnostic::error("Glob options can only use literal keys and values")
          .with_label(property.span())
      })
  }
}
