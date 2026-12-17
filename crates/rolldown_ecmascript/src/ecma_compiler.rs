use std::path::PathBuf;

use arcstr::ArcStr;
use oxc::{
  allocator::Allocator,
  ast::{
    ast::{Program, Statement},
    builder::AstBuilder,
  },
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
    let options = ParseOptions {
      allow_return_outside_function: true,
      preserve_parens: false,
      ..ParseOptions::default()
    };
    Self::parse_with(id, source, ty, options)
  }

  pub fn parse_with(
    id: &str,
    source: impl Into<ArcStr>,
    ty: SourceType,
    options: ParseOptions,
  ) -> BuildResult<EcmaAst> {
    let source: ArcStr = source.into();
    let allocator = allocator_for_source(&source);
    let inner =
      ProgramCell::try_new(ProgramCellOwner { source: source.clone(), allocator }, |owner| {
        let parser = Parser::new(&owner.allocator, &owner.source, ty).with_options(options);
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

  /// The returned map borrows `source_text` (its `sourcesContent` and token names are slices
  /// of it) — callers that keep it beyond the borrow must `into_owned` it; callers that only
  /// feed it to `collapse_sourcemaps` can use it as-is and skip that copy.
  /// The property-mangle cache is present when property mangling ran.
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
  ) -> BuildResult<(String, Option<SourceMap<'a>>, Option<ManglePropertyCache>)> {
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
    Ok(Self::dce_or_minify_program(
      allocator,
      &mut program,
      enable_sourcemap,
      filename,
      compress,
      minify_options,
      codegen_options,
    ))
  }

  pub fn dce_or_minify_program<'a>(
    allocator: &'a Allocator,
    program: &mut Program<'a>,
    enable_sourcemap: bool,
    filename: &str,
    compress: bool,
    minify_options: MinifierOptions,
    codegen_options: CodegenOptions,
  ) -> (String, Option<SourceMap<'a>>, Option<ManglePropertyCache>) {
    let minifier = Minifier::new(minify_options);
    let ret =
      if compress { minifier.minify(allocator, program) } else { minifier.dce(allocator, program) };
    if codegen_options.comments.jsdoc && codegen_options.comments.legal == LegalComment::None {
      // Oxc can retain legal JSDoc via the JSDoc printer even when legal comments are disabled.
      program.comments.retain(|comment| !comment.is_legal());
    }
    let property_mangle_cache = ret.property_mangle_cache;
    let ret = Codegen::new()
      .with_options(CodegenOptions {
        source_map_path: enable_sourcemap.then(|| PathBuf::from(filename)),
        ..codegen_options
      })
      .with_scoping(ret.scoping)
      .with_private_member_mappings(ret.class_private_mappings)
      .build(program);
    (ret.code, ret.map, property_mangle_cache)
  }
}

#[test]
fn basic_test() {
  let ast = EcmaCompiler::parse("", "const a = 1;".to_string(), SourceType::default()).unwrap();
  let code = EcmaCompiler::print_with(&ast, PrintOptions::default()).code;
  assert_eq!(code, "const a = 1;\n");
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
