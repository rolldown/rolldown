use std::path::PathBuf;

use arcstr::ArcStr;
use oxc::{
  allocator::{Allocator, Box as ArenaBox, CloneIn},
  ast::{
    ast::{ImportDeclaration, ImportDeclarationSpecifier, ImportPhase, Program, Statement, Str},
    builder::AstBuilder,
  },
  codegen::{Codegen, CodegenOptions, CodegenReturn, CommentOptions, LegalComment},
  minifier::{ManglePropertyCache, Minifier, MinifierOptions},
  parser::{ParseOptions, Parser},
  semantic::SemanticBuilder,
  span::{SPAN, SourceType},
};
use oxc_sourcemap::SourceMap;
use rolldown_error::{BuildDiagnostic, BuildResult, EventKind, Severity};
use rustc_hash::FxHashSet;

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
    // Oxc's unused-import compression drops unused `import defer * as ns from 'ext'` declarations,
    // even though evaluating a deferred import's module graph still runs any top-level `await` in
    // `ext`. Keep any `import defer` declarations that compression removes, before mangling runs.
    let saved_defer_imports: Vec<ArenaBox<'a, ImportDeclaration<'a>>> =
      if source_type.is_module() && minify_options.compress.is_some() {
        program
          .body
          .iter()
          .filter_map(|stmt| match stmt {
            Statement::ImportDeclaration(decl) if decl.phase == Some(ImportPhase::Defer) => {
              Some(decl.clone_in(allocator))
            }
            _ => None,
          })
          .collect()
      } else {
        vec![]
      };
    let ret = if saved_defer_imports.is_empty() {
      let minifier = Minifier::new(minify_options);
      if compress {
        minifier.minify(allocator, &mut program)
      } else {
        minifier.dce(allocator, &mut program)
      }
    } else {
      let MinifierOptions { mangle, mangle_properties, compress: compress_options } =
        minify_options;
      let phase1 = Minifier::new(MinifierOptions {
        mangle: None,
        mangle_properties,
        compress: compress_options,
      });
      let mut ret = if compress {
        phase1.minify(allocator, &mut program)
      } else {
        phase1.dce(allocator, &mut program)
      };
      restore_dropped_defer_imports(allocator, &mut program, saved_defer_imports);
      if mangle.is_some() {
        let mangle_ret =
          Minifier::new(MinifierOptions { mangle, mangle_properties: None, compress: None })
            .minify(allocator, &mut program);
        ret.scoping = mangle_ret.scoping;
        ret.class_private_mappings = mangle_ret.class_private_mappings;
      }
      ret
    };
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
      .build(&program);
    Ok((ret.code, ret.map, property_mangle_cache))
  }
}

fn restore_dropped_defer_imports<'a>(
  allocator: &'a Allocator,
  program: &mut Program<'a>,
  saved_defer_imports: Vec<ArenaBox<'a, ImportDeclaration<'a>>>,
) {
  let dropped: Vec<_> = saved_defer_imports
    .into_iter()
    .filter(|saved| {
      !program.body.iter().any(|stmt| {
        matches!(
          stmt,
          Statement::ImportDeclaration(decl)
            if decl.phase == Some(ImportPhase::Defer) && decl.span == saved.span
        )
      })
    })
    .collect();
  if dropped.is_empty() {
    return;
  }
  let semantic = SemanticBuilder::new().build(program).semantic;
  let scoping = semantic.scoping();
  let mut used_names: FxHashSet<String> = scoping
    .get_bindings(scoping.root_scope_id())
    .keys()
    .chain(scoping.root_unresolved_references().keys())
    .map(ToString::to_string)
    .collect();

  for mut decl in dropped {
    if let Some(specifiers) = decl.specifiers.as_mut()
      && let Some(ImportDeclarationSpecifier::ImportNamespaceSpecifier(spec)) =
        specifiers.first_mut()
    {
      let original = spec.local.name.as_str();
      if !used_names.insert(original.to_string()) {
        let mut suffix = 1usize;
        let candidate = loop {
          let name = format!("{original}${suffix}");
          if used_names.insert(name.clone()) {
            break name;
          }
          suffix += 1;
        };
        spec.local.name = Str::from_str_in(&candidate, &allocator).into();
      }
    }
    let source_start = decl.source.span.start;
    let insert_idx = program
      .body
      .iter()
      .position(|stmt| module_request_source_start(stmt).is_some_and(|start| start > source_start))
      .or_else(|| {
        program
          .body
          .iter()
          .rposition(|stmt| module_request_source_start(stmt).is_some())
          .map(|idx| idx + 1)
      })
      .unwrap_or(0);
    program.body.insert(insert_idx, Statement::ImportDeclaration(decl));
  }
}

/// Returns the original `source` span start of any ESM module-request statement (`import`,
/// `export * from`, `export { ... } from`). Using `source.span.start` rather than the outer
/// statement span keeps the original request order even when minification merges an earlier
/// `import` with a later `export { ... }` into an `export ... from` declaration whose outer span
/// comes from the `export`.
fn module_request_source_start(stmt: &Statement<'_>) -> Option<u32> {
  match stmt {
    Statement::ImportDeclaration(decl) => Some(decl.source.span.start),
    Statement::ExportAllDeclaration(decl) => Some(decl.source.span.start),
    Statement::ExportFromDeclaration(decl) => Some(decl.source.span.start),
    _ => None,
  }
}

#[test]
fn basic_test() {
  let ast = EcmaCompiler::parse("", "const a = 1;".to_string(), SourceType::default()).unwrap();
  let code = EcmaCompiler::print_with(&ast, PrintOptions::default()).code;
  assert_eq!(code, "const a = 1;\n");
}

#[test]
fn dce_and_minify_keep_unused_import_defer() {
  let allocator = Allocator::default();
  let source = "\
import \"a\";
import defer * as ns from \"ext\" with { type: \"json\" };
import \"b\";
{ let ns = 1; console.log(ns); }
";
  let (dce_code, _, _) = EcmaCompiler::dce_or_minify(
    &allocator,
    source,
    SourceType::mjs(),
    false,
    "main.js",
    false,
    MinifierOptions {
      mangle: None,
      mangle_properties: None,
      compress: Some(oxc::minifier::CompressOptions::dce()),
    },
    CodegenOptions::default(),
  )
  .unwrap();
  assert!(dce_code.contains("import defer * as "), "unexpected dce output: {dce_code}");
  assert!(dce_code.contains("with { type: \"json\" }"), "lost import attributes: {dce_code}");
  let a_pos = dce_code.find("import \"a\";").unwrap();
  let defer_pos = dce_code.find("import defer * as ").unwrap();
  let b_pos = dce_code.find("import \"b\";").unwrap();
  assert!(a_pos < defer_pos && defer_pos < b_pos, "import order changed: {dce_code}");

  let (min_code, _, _) = EcmaCompiler::dce_or_minify(
    &allocator,
    source,
    SourceType::mjs(),
    false,
    "main.js",
    true,
    MinifierOptions {
      mangle: Some(oxc::minifier::MangleOptions::default()),
      mangle_properties: None,
      compress: Some(oxc::minifier::CompressOptions::smallest()),
    },
    CodegenOptions { minify: true, ..CodegenOptions::default() },
  )
  .unwrap();
  assert!(min_code.contains("import defer*as "), "unexpected minified output: {min_code}");
  // Must parse cleanly with no duplicate identifier collision even if compression flattened `{ let ns = 1 }`.
  EcmaCompiler::parse("main.js", min_code.as_str(), SourceType::mjs()).unwrap();
}

#[test]
fn dce_and_minify_keep_import_defer_order_among_reexports() {
  let allocator = Allocator::default();
  let source = "\
export * from \"./before-star.mjs\";
import { x } from \"./before-merged.mjs\";
import defer * as ns from \"./ext.mjs\";
export { y } from \"./after-named.mjs\";
export { x };
";
  for (compress, mangle) in [(false, None), (true, Some(oxc::minifier::MangleOptions::default()))] {
    let (code, _, _) = EcmaCompiler::dce_or_minify(
      &allocator,
      source,
      SourceType::mjs(),
      false,
      "main.js",
      compress,
      MinifierOptions {
        mangle,
        mangle_properties: None,
        compress: Some(if compress {
          oxc::minifier::CompressOptions::smallest()
        } else {
          oxc::minifier::CompressOptions::dce()
        }),
      },
      CodegenOptions { minify: compress, ..CodegenOptions::default() },
    )
    .unwrap();
    let before_star = code.find("./before-star.mjs").unwrap();
    let before_merged = code.find("./before-merged.mjs").unwrap();
    let defer_ext = code.find("./ext.mjs").unwrap();
    let after_named = code.find("./after-named.mjs").unwrap();
    assert!(
      before_star < before_merged && before_merged < defer_ext && defer_ext < after_named,
      "module request order changed (compress={compress}): {code}"
    );
  }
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
