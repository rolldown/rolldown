use std::path::PathBuf;

use arcstr::ArcStr;
use oxc::{
  allocator::{Allocator, ArenaVec},
  ast::{
    ast::{
      Argument, CallExpression, ExportAllDeclaration, ExportFromDeclaration, Expression,
      ImportDeclaration, Program, Statement, StringLiteral,
    },
    builder::AstBuilder,
  },
  ast_visit::{VisitJs, walk_js},
  codegen::{Codegen, CodegenOptions, CodegenReturn, CommentOptions, LegalComment},
  minifier::{ManglePropertyCache, Minifier, MinifierOptions},
  parser::{ParseOptions, Parser},
  span::{SPAN, SourceType},
};
use oxc_sourcemap::SourceMap;
use rolldown_error::{BuildDiagnostic, BuildResult, EventKind, Severity};

use crate::ecma_ast::{
  EcmaAst,
  program_cell::{ProgramCell, ProgramCellDependent, ProgramCellOwner},
};
// Many module ASTs stay alive together until code generation. Size the first arena
// chunk for small inputs and leave room for Oxc's footer in a 16 KiB allocation.
// The arena grows normally if the AST needs more space.
fn allocator_for_source(source: &str) -> Allocator {
  Allocator::with_capacity(source.len().saturating_mul(8).clamp(128, 16 * 1024 - 128))
}

pub struct EcmaCompiler;

impl EcmaCompiler {
  pub fn parse(id: &str, source: impl Into<ArcStr>, ty: SourceType) -> BuildResult<EcmaAst> {
    let source: ArcStr = source.into();
    let allocator = allocator_for_source(&source);
    let inner =
      ProgramCell::try_new(ProgramCellOwner { source: source.clone(), allocator }, |owner| {
        let parser = Parser::new(&owner.allocator, &owner.source, ty).with_options(ParseOptions {
          allow_return_outside_function: true,
          preserve_parens: false,
          ..ParseOptions::default()
        });
        let ret = parser.parse();
        if ret.fatal_error || !ret.diagnostics.is_empty() {
          Err(BuildDiagnostic::from_oxc_diagnostics(
            ret.diagnostics,
            &source.clone(),
            id,
            Severity::Error,
            EventKind::ParseError,
          ))
        } else {
          Ok(ProgramCellDependent { program: ret.program })
        }
      })?;
    Ok(EcmaAst { program: inner, source_type: ty })
  }

  pub fn parse_expr_as_program(
    id: &str,
    source: impl Into<ArcStr>,
    ty: SourceType,
  ) -> BuildResult<EcmaAst> {
    let source: ArcStr = source.into();
    let allocator = allocator_for_source(&source);
    let inner =
      ProgramCell::try_new(ProgramCellOwner { source: source.clone(), allocator }, |owner| {
        let builder = AstBuilder::new(&owner.allocator);
        let parser = Parser::new(&owner.allocator, &owner.source, ty)
          .with_options(ParseOptions { preserve_parens: false, ..ParseOptions::default() });
        let ret = parser.parse_expression();
        match ret {
          Ok(expr) => {
            let program = Program::new(
              SPAN,
              SourceType::default().with_module(true),
              owner.source.as_str(),
              [],
              None,
              [],
              [Statement::new_expression_statement(SPAN, expr, &builder)],
              &builder,
            );
            Ok(ProgramCellDependent { program })
          }
          Err(errors) => Err(BuildDiagnostic::from_oxc_diagnostics(
            errors,
            &source.clone(),
            id,
            Severity::Error,
            EventKind::ParseError,
          )),
        }
      })?;
    Ok(EcmaAst { program: inner, source_type: ty })
  }

  pub fn print_with(ast: &EcmaAst, options: PrintOptions) -> CodegenReturn<'_> {
    Self::print_program_with(ast.program.program(), options)
  }

  /// `print_with` for a program that is not the program of an `EcmaAst`, for example a part of
  /// one.
  pub fn print_program_with<'a>(program: &Program<'a>, options: PrintOptions) -> CodegenReturn<'a> {
    let legal = if options.comments.legal { LegalComment::Inline } else { LegalComment::None };
    Codegen::new()
      .with_options(CodegenOptions {
        comments: CommentOptions {
          normal: false,
          legal,
          jsdoc: options.comments.jsdoc,
          annotation: options.comments.annotation,
        },
        initial_indent: options.initial_indent,
        ascii_only: options.ascii_only,
        source_map_path: options.sourcemap.then(|| PathBuf::from(options.filename)),
        ..CodegenOptions::default()
      })
      .build(program)
  }

  /// Removes dead code from `source_text`, and minifies it when `compress` is `true`.
  #[expect(clippy::too_many_arguments)]
  pub fn dce_or_minify<'a>(
    allocator: &'a Allocator,
    source_text: &'a str,
    source_type: SourceType,
    enable_sourcemap: bool,
    filename: &str,
    compress: bool,
    minify_options: MinifierOptions,
    codegen_options: CodegenOptions,
    watched_specifiers: &[&str],
  ) -> BuildResult<DceOrMinifyReturn<'a>> {
    let ret = Parser::new(allocator, source_text, source_type)
      .with_options(ParseOptions { preserve_parens: false, ..ParseOptions::default() })
      .parse();
    if ret.fatal_error || !ret.diagnostics.is_empty() {
      return Err(
        BuildDiagnostic::from_oxc_diagnostics(
          ret.diagnostics,
          &ArcStr::from(source_text),
          filename,
          Severity::Error,
          EventKind::ParseError,
        )
        .into(),
      );
    }
    let mut program = ret.program;
    // Only a specifier that the source loads can be reported. A `renderChunk` hook can rewrite a
    // specifier before minification, and that is not a removal by the minifier.
    let loaded_before =
      SpecifierLoads::find(&program, watched_specifiers, &vec![true; watched_specifiers.len()]);
    let minifier = Minifier::new(minify_options);
    let ret = if compress {
      minifier.minify(allocator, &mut program)
    } else {
      minifier.dce(allocator, &mut program)
    };
    if codegen_options.comments.jsdoc && codegen_options.comments.legal == LegalComment::None {
      // Oxc can retain legal JSDoc via the JSDoc printer even when legal comments are disabled.
      program.comments.retain(|comment| !comment.is_legal());
    }
    let removed_loads = if loaded_before.contains(&true) {
      let loaded_after = SpecifierLoads::find(&program, watched_specifiers, &loaded_before);
      loaded_before.iter().zip(loaded_after).map(|(before, after)| *before && !after).collect()
    } else {
      vec![false; watched_specifiers.len()]
    };
    let property_mangle_cache = ret.property_mangle_cache;
    let ret = Codegen::new()
      .with_options(CodegenOptions {
        source_map_path: enable_sourcemap.then(|| PathBuf::from(filename)),
        ..codegen_options
      })
      .with_scoping(ret.scoping)
      .with_private_member_mappings(ret.class_private_mappings)
      .build(&program);
    Ok(DceOrMinifyReturn { code: ret.code, map: ret.map, property_mangle_cache, removed_loads })
  }
}

pub struct DceOrMinifyReturn<'a> {
  pub code: String,
  /// The map borrows `source_text` (its `sourcesContent` and token names are slices of it) —
  /// callers that keep it beyond the borrow must `into_owned` it; callers that only feed it to
  /// `collapse_sourcemaps` can use it as-is and skip that copy.
  pub map: Option<SourceMap<'a>>,
  /// Present when property mangling ran.
  pub property_mangle_cache: Option<ManglePropertyCache>,
  /// One entry for each of `watched_specifiers`. An entry is `true` when the source loads the
  /// specifier and the minified program does not. See `SpecifierLoads`.
  pub removed_loads: Vec<bool>,
}

/// Finds which of `specifiers` a program loads. The check uses the possible values of a call's
/// first argument and the sources of import and export declarations. The minifier can rename or
/// inline the `__require` helper, so the check uses arguments for calls.
struct SpecifierLoads<'s> {
  specifiers: &'s [&'s str],
  /// The specifiers to look for.
  wanted: &'s [bool],
  loaded: Vec<bool>,
  /// The number of wanted specifiers not found yet. The walk stops when it is 0.
  missing: usize,
}

impl<'s> SpecifierLoads<'s> {
  /// Returns one entry for each of `specifiers`: `true` when the program loads the specifier and
  /// its entry in `wanted` is `true`.
  fn find(program: &Program<'_>, specifiers: &'s [&'s str], wanted: &'s [bool]) -> Vec<bool> {
    let missing = wanted.iter().filter(|wanted| **wanted).count();
    let mut loads = Self { specifiers, wanted, loaded: vec![false; specifiers.len()], missing };
    if loads.missing > 0 {
      loads.visit_program(program);
    }
    loads.loaded
  }

  fn mark(&mut self, source: &StringLiteral<'_>) {
    for (index, specifier) in self.specifiers.iter().enumerate() {
      if self.wanted[index] && !self.loaded[index] && source.value == *specifier {
        self.loaded[index] = true;
        self.missing -= 1;
      }
    }
  }

  fn mark_argument(&mut self, argument: &Expression<'_>) {
    // Compression can merge require() calls into one call with a conditional or logical argument.
    match argument {
      Expression::StringLiteral(source) => self.mark(source),
      Expression::ConditionalExpression(expression) => {
        self.mark_argument(&expression.consequent);
        self.mark_argument(&expression.alternate);
      }
      Expression::LogicalExpression(expression) => {
        self.mark_argument(&expression.left);
        self.mark_argument(&expression.right);
      }
      _ => {}
    }
  }
}

impl<'a> VisitJs<'a> for SpecifierLoads<'_> {
  fn visit_statements(&mut self, it: &ArenaVec<'a, Statement<'a>>) {
    for statement in it {
      if self.missing == 0 {
        return;
      }
      self.visit_statement(statement);
    }
  }

  fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
    if let Some(argument) = it.arguments.first().and_then(Argument::as_expression) {
      self.mark_argument(argument);
    }
    walk_js::walk_call_expression(self, it);
  }

  fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
    self.mark(&it.source);
  }

  fn visit_export_all_declaration(&mut self, it: &ExportAllDeclaration<'a>) {
    self.mark(&it.source);
  }

  fn visit_export_from_declaration(&mut self, it: &ExportFromDeclaration<'a>) {
    self.mark(&it.source);
  }
}

#[test]
fn basic_test() {
  let ast = EcmaCompiler::parse("", "const a = 1;".to_string(), SourceType::default()).unwrap();
  let code = EcmaCompiler::print_with(&ast, PrintOptions::default()).code;
  assert_eq!(code, "const a = 1;\n");
}

#[test]
fn dce_or_minify_reports_removed_loads() {
  use oxc::minifier::CompressOptions;

  // `merged` and `fallback` have a local callee, so the minifier merges their two calls into one
  // call with a conditional or a logical argument. `name` keeps the string of a removed load.
  let source = "import 'imported';
export * from 'star';
export { named } from 'named';
console.log(require('dropped'));
console.log(require('dropped-and-kept'));
export function nested() {
  return () => require('nested') + require('dropped-and-kept');
}
export const merged = (flag, load) => flag ? load('merged-a') : load('merged-b');
export const fallback = (id, load) => id ? load(id) : load('fallback');
console.log(require('stale'));
export const name = 'stale';";
  // Each watched specifier, and whether minification removes its loads.
  let expected = [
    ("dropped", true),
    ("dropped-and-kept", false),
    ("nested", false),
    ("imported", false),
    ("star", false),
    ("named", false),
    ("absent", false),
    ("merged-a", false),
    ("merged-b", false),
    ("fallback", false),
    ("stale", true),
  ];
  let watched = expected.map(|(specifier, _)| specifier);
  let allocator = Allocator::default();
  let ret = EcmaCompiler::dce_or_minify(
    &allocator,
    source,
    SourceType::mjs(),
    false,
    "input.js",
    true,
    MinifierOptions {
      compress: Some(CompressOptions { drop_console: true, ..CompressOptions::default() }),
      ..MinifierOptions::default()
    },
    CodegenOptions::default(),
    &watched,
  )
  .unwrap();
  assert!(!ret.code.contains("\"dropped\""));
  assert!(ret.code.contains("? \"merged-a\" : \"merged-b\""), "{}", ret.code);
  assert!(ret.code.contains("|| \"fallback\""), "{}", ret.code);
  assert_eq!(ret.removed_loads, expected.map(|(_, removed)| removed));
}
#[derive(Debug, Default)]

pub struct PrintOptions {
  pub comments: PrintCommentsOptions,
  pub filename: String,
  pub sourcemap: bool,
  pub initial_indent: u32,
  pub ascii_only: bool,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PrintCommentsOptions {
  pub legal: bool,
  pub annotation: bool,
  pub jsdoc: bool,
}
