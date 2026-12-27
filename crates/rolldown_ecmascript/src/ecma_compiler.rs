use std::path::PathBuf;

use arcstr::ArcStr;
use oxc::{
  allocator::Allocator,
  ast::{
    ast::{
      ArrowFunctionBody, Expression, FormalParameterKind, FormalParameters, Program, Statement,
    },
    builder::AstBuilder,
  },
  ast_visit::{VisitJsMut, walk_js_mut},
  codegen::{Codegen, CodegenOptions, CodegenReturn, CommentOptions, LegalComment},
  minifier::{
    CompressOptions, ManglePropertiesOptions, ManglePropertyCache, Minifier, MinifierOptions,
    OwnedPropertyMangleCollection, PropertyMangleCollection, SharedPropertyMapping,
  },
  parser::{ParseOptions, Parser, Source},
  semantic::{IsGlobalReference, Scoping},
  span::{GetSpan, SPAN, SourceType},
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
  crate::ast_arena::ast_allocator(source.len().saturating_mul(8).clamp(128, 16 * 1024 - 128))
}

#[derive(Clone, Copy)]
pub enum MinifyMode {
  Compress,
  Dce,
  PreserveTdz,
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
        let builder = AstBuilder::new_fresh(&owner.allocator);
        let ret = Source::from_str(&owner.source, ty, &owner.allocator)
          .parse_expression_with_node_ids(builder.counter());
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

  fn parse_chunk<'a>(
    allocator: &'a Allocator,
    source_text: &'a str,
    source_type: SourceType,
    filename: &str,
  ) -> BuildResult<Program<'a>> {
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
    Ok(ret.program)
  }

  /// The property names of one chunk, copied out so the caller can drop the allocator.
  pub fn collect_property_names(
    allocator: &Allocator,
    source_text: &str,
    source_type: SourceType,
    filename: &str,
    options: &ManglePropertiesOptions,
  ) -> BuildResult<OwnedPropertyMangleCollection> {
    let program = Self::parse_chunk(allocator, source_text, source_type, filename)?;
    Ok(PropertyMangleCollection::from_program(options, &program, allocator).to_owned())
  }

  /// The returned map borrows `source_text` (its `sourcesContent` and token names are slices
  /// of it) — callers that keep it beyond the borrow must `into_owned` it; callers that only
  /// feed it to `collapse_sourcemaps` can use it as-is and skip that copy.
  /// The property-mangle cache is present when property mangling ran. `property_names` renames
  /// properties with names that were assigned for several chunks at once.
  #[expect(clippy::too_many_arguments)]
  pub fn dce_or_minify<'a>(
    allocator: &'a Allocator,
    source_text: &'a str,
    source_type: SourceType,
    enable_sourcemap: bool,
    filename: &str,
    mode: MinifyMode,
    mut minify_options: MinifierOptions,
    codegen_options: CodegenOptions,
    property_names: Option<&SharedPropertyMapping<'_>>,
  ) -> BuildResult<(String, Option<SourceMap<'a>>, Option<ManglePropertyCache>)> {
    let mut program = Self::parse_chunk(allocator, source_text, source_type, filename)?;
    if let Some(property_names) = property_names {
      property_names.rewrite(&mut program, allocator);
    }
    let ret = match mode {
      MinifyMode::Dce => Minifier::new(minify_options).dce(allocator, &mut program),
      MinifyMode::Compress => Minifier::new(minify_options).minify(allocator, &mut program),
      MinifyMode::PreserveTdz => {
        // DCE and call folding can erase a throwing read. See internal-docs/inline-const/design.md.
        if let Some(options) = minify_options.compress.take()
          && (options.drop_console || options.drop_debugger || !options.drop_labels.is_empty())
        {
          let console_scoping =
            options.drop_console.then(|| EcmaAst::make_semantic(&program).into_scoping());
          ApplyDropOptions {
            options: &options,
            console_scoping: console_scoping.as_ref(),
            builder: AstBuilder::from_program(allocator, &program),
          }
          .visit_program(&mut program);
        }
        Minifier::new(minify_options).minify(allocator, &mut program)
      }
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
    Ok((ret.code, ret.map, property_mangle_cache))
  }
}

struct ApplyDropOptions<'a, 's> {
  options: &'s CompressOptions,
  console_scoping: Option<&'s Scoping>,
  builder: AstBuilder<'a>,
}

impl<'a> VisitJsMut<'a> for ApplyDropOptions<'a, '_> {
  fn visit_statement(&mut self, stmt: &mut Statement<'a>) {
    let span = match stmt {
      Statement::DebuggerStatement(debugger) if self.options.drop_debugger => debugger.span,
      Statement::LabeledStatement(labeled)
        if self.options.drop_labels.contains(labeled.label.name.as_str()) =>
      {
        labeled.span
      }
      _ => return walk_js_mut::walk_statement(self, stmt),
    };
    *stmt = Statement::new_empty_statement(span, &self.builder);
  }

  fn visit_expression(&mut self, expr: &mut Expression<'a>) {
    if let Some(scoping) = self.console_scoping
      && let Expression::CallExpression(call) = expr
      && let Some(member) = call.callee.as_member_expression_mut()
    {
      if member.object().is_global_reference_name("console".into(), scoping) {
        *expr = Expression::new_void_0(call.span, &self.builder);
        return;
      }
      if member.static_property_name().is_some_and(|name| name == "bind")
        && let Some(method) = member.object().as_member_expression()
        && method.object().is_global_reference_name("console".into(), scoping)
      {
        let span = method.span();
        let builder = &self.builder;
        *member.object_mut() = Expression::new_arrow_function_expression(
          span,
          false,
          None,
          FormalParameters::boxed(
            span,
            FormalParameterKind::ArrowFormalParameters,
            [],
            None,
            builder,
          ),
          None,
          ArrowFunctionBody::new_function_body(span, [], [], builder),
          builder,
        );
      }
    }
    walk_js_mut::walk_expression(self, expr);
  }
}

#[test]
fn expression_program_shares_node_ids() {
  let mut ast = EcmaCompiler::parse_expr_as_program("", "42", SourceType::default()).unwrap();
  let program = ast.program();
  let Statement::ExpressionStatement(statement) = &program.body[0] else { unreachable!() };
  assert_ne!(statement.expression.node_id(), statement.node_id());
  assert!(statement.node_id().index() < program.next_node_id.get() as usize);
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
