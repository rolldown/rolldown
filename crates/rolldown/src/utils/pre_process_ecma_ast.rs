use std::path::Path;

use arcstr::ArcStr;
use oxc::ast::ast::Program;
use oxc::ast::ast::{self, CommentContent};
use oxc::ast::ast::{
  BindingPattern, Declaration, ExportDefaultDeclarationKind, Expression, Function, Statement,
  VariableDeclarator,
};
use oxc::ast_visit::{VisitJs, VisitJsMut, walk_js, walk_js_mut};
use oxc::diagnostics::{LabeledSpan, Severity as OxcSeverity};
use oxc::minifier::{CompressOptions, Compressor, TreeShakeOptions};
use oxc::semantic::{ScopeFlags, Scoping, Stats, SymbolId};
use oxc::span::Span;
use oxc::syntax::symbol::SymbolFlags;
use oxc::transformer::Transformer;
use oxc::transformer_plugins::{
  InjectGlobalVariables, ReplaceGlobalDefines, ReplaceGlobalDefinesConfig,
};
use oxc_str::CompactStr;

use rolldown_common::{ConstExportMeta, ConstantValue, ModuleId, NormalizedBundlerOptions};
use rolldown_ecmascript::{EcmaAst, WithMutFields, semantic_builder_for_transform};
use rolldown_ecmascript_utils::contains_script_closing_tag;
use rolldown_error::{BatchedBuildDiagnostic, BuildDiagnostic, BuildResult, EventKind, Severity};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ast_scanner::facade_symbol_reserve;
use crate::types::oxc_parse_type::OxcParseType;

use super::parse_to_ecma_ast::ParseToEcmaAstResult;
use super::tweak_ast_for_scanning::{DeferPhaseRemoval, PreProcessor};

/// The span and the message of the warning for a deferred import that `PreProcessor` lowers.
fn import_defer_removal_warning(
  removal: DeferPhaseRemoval,
  is_dev_mode: bool,
) -> (oxc::span::Span, &'static str) {
  match removal {
    // `prepare_build_context` turns `experimental.importDefer` off in dev mode.
    DeferPhaseRemoval::OptionOff(span) if is_dev_mode => (
      span,
      "`import defer` is currently lowered to a normal import in dev mode. This changes execution timing because side effects run immediately instead of when the deferred import is first used. Dev mode does not support the deferred evaluation yet, also when `experimental.importDefer` is `true`.",
    ),
    DeferPhaseRemoval::OptionOff(span) => (
      span,
      "`import defer` is currently lowered to a normal import. This changes execution timing because side effects run immediately instead of when the deferred import is first used. Set `experimental.importDefer` to `true` to keep the deferred evaluation.",
    ),
    DeferPhaseRemoval::NonStaticSpecifier(span) => (
      span,
      "`import.defer()` with a specifier that is not a static string is lowered to `import()`. The module evaluates when it loads, not at the first access to its namespace.",
    ),
    DeferPhaseRemoval::IgnoredByComment(span) => (
      span,
      "`import.defer()` with a `/* @vite-ignore */` comment is lowered to `import()`. The module evaluates when it loads, not at the first access to its namespace.",
    ),
  }
}

/// Match the three syntactic forms in `AstScanner::handle_top_level_await`.
/// Skip nested function bodies, but visit computed class keys and heritage.
#[derive(Default)]
struct TopLevelAwait(Option<Span>);

impl<'ast> VisitJs<'ast> for TopLevelAwait {
  fn visit_function(&mut self, _: &Function<'ast>, _: ScopeFlags) {}
  fn visit_arrow_function_expression(&mut self, _: &ast::ArrowFunctionExpression<'ast>) {}
  fn visit_static_block(&mut self, _: &ast::StaticBlock<'ast>) {}

  fn visit_statement(&mut self, stmt: &Statement<'ast>) {
    if self.0.is_none() {
      walk_js::walk_statement(self, stmt);
    }
  }

  fn visit_await_expression(&mut self, expr: &ast::AwaitExpression<'ast>) {
    self.0.get_or_insert(expr.span);
  }

  fn visit_for_of_statement(&mut self, stmt: &ast::ForOfStatement<'ast>) {
    if stmt.r#await {
      self.0.get_or_insert(stmt.span);
    } else {
      walk_js::walk_for_of_statement(self, stmt);
    }
  }

  fn visit_variable_declaration(&mut self, decl: &ast::VariableDeclaration<'ast>) {
    if decl.kind == ast::VariableDeclarationKind::AwaitUsing {
      self.0.get_or_insert(decl.span);
    } else {
      walk_js::walk_variable_declaration(self, decl);
    }
  }
}

#[derive(Default)]
pub struct PreProcessEcmaAst {
  /// Semantic statistics.
  stats: Stats,
}

impl PreProcessEcmaAst {
  #[expect(clippy::too_many_arguments)]
  pub fn build(
    &mut self,
    mut ast: EcmaAst,
    stable_id: &str,
    module_id: &ModuleId,
    should_warn_on_invalid_annotation: bool,
    parsed_type: &OxcParseType,
    replace_global_define_config: Option<&ReplaceGlobalDefinesConfig>,
    bundle_options: &NormalizedBundlerOptions,
    has_lazy_export: bool,
  ) -> BuildResult<ParseToEcmaAstResult> {
    let resolved_id = module_id.as_str();
    let source = ast.source().clone();

    // Step 0: Move directive comments attached to 0 so that it's not removed when the directives are removed
    if !ast.program().directives.is_empty() && !ast.program().comments.is_empty() {
      // SAFETY: Only comment offsets are changed.
      unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, .. }| {
        let mut i = 0;
        for directive in &program.directives {
          while i < program.comments.len() {
            let comment = &mut program.comments[i];
            if comment.attached_to == directive.span.start {
              comment.attached_to = 0;
            } else if comment.attached_to > directive.span.start {
              break;
            }
            i += 1;
          }
        }
      });
    }

    // Step 1: Build initial semantic data and check for semantic errors.
    let cell = ast.program_cell();
    let semantic_ret = cell.with_dependent(|_owner, dep| {
      semantic_builder_for_transform().with_check_syntax_error(true).build(&dep.program)
    });

    let diagnostics = semantic_ret.diagnostics;
    if diagnostics.has_errors() {
      return Err(
        BuildDiagnostic::from_oxc_diagnostics(
          diagnostics.into_iter().filter(|d| d.severity == OxcSeverity::Error),
          &source,
          resolved_id,
          Severity::Error,
          EventKind::ParseError,
        )
        .into(),
      );
    }
    let mut warnings = BuildDiagnostic::from_oxc_diagnostics(
      diagnostics,
      &source,
      resolved_id,
      Severity::Warning,
      EventKind::ParseError,
    );
    // Surface invalid annotations flagged by oxc (issue #8898).
    // oxc marks misplaced `PURE` and `NO_SIDE_EFFECTS` comments with their
    // respective `NotApplied` variants when the parser cannot apply them.
    // Aligns with Rollup's `INVALID_ANNOTATION` log code.
    if should_warn_on_invalid_annotation {
      warnings.extend(invalid_annotation_warnings(cell.program(), &source, resolved_id));
    }

    self.stats = semantic_ret.semantic.stats();
    let mut scoping = Some(semantic_ret.semantic.into_scoping());
    self.clear_no_side_effects_replaceable_by_eval(&mut ast, &mut scoping);

    // Extract enum member values before the transformer converts enums.
    // This runs before Step 3 (transformer) because `optimize_const_enums` / `optimize_enums`
    // remove or rewrite enum declarations, making member values unrecoverable afterward.
    //
    // Both const and regular enums are extracted so member accesses can be inlined.
    // Tree-shaking in `include_statements.rs` skips including the enum declaration
    // when a member access will be inlined. Regular enum IIFEs are `@__PURE__`, so
    // they are naturally tree-shaken if no other references keep them alive.
    // Enums are a TypeScript-only construct, so only Ts/Tsx modules can declare
    // them. For plain JS/JSX modules, skip the full symbol-table walk and the map
    // allocation entirely (the result would always be empty).
    //
    // Only top-level enums are collected. The transformer inlines member accesses inside this
    // module, and other modules can only import top-level enums. They are keyed by name here
    // because the symbol ids change when the scoping is rebuilt. A top-level name has one
    // binding, so the final map is keyed by that binding.
    let enum_values_by_name = if matches!(parsed_type, OxcParseType::Ts | OxcParseType::Tsx) {
      let scoping_ref = scoping.as_mut().unwrap();
      let mut enum_values: FxHashMap<CompactStr, FxHashMap<CompactStr, ConstExportMeta>> =
        FxHashMap::default();

      // Walk enum declarations → body scopes → member bindings to collect values.
      for symbol_id in scoping_ref.symbol_ids() {
        let flags = scoping_ref.symbol_flags(symbol_id);
        if !(flags.is_const_enum() || flags.contains(SymbolFlags::RegularEnum))
          || scoping_ref.symbol_scope_id(symbol_id) != scoping_ref.root_scope_id()
        {
          continue;
        }
        let Some(body_scopes) = scoping_ref.get_enum_body_scopes(symbol_id) else { continue };
        let members =
          enum_values.entry(CompactStr::from(scoping_ref.symbol_name(symbol_id))).or_default();

        for &body_scope in body_scopes {
          for (member_name, &member_sym) in scoping_ref.get_bindings(body_scope) {
            if let Some(value) = scoping_ref.get_enum_member_value(member_sym) {
              let rolldown_value = match value {
                oxc::syntax::constant_value::ConstantValue::Number(n) => ConstantValue::Number(*n),
                oxc::syntax::constant_value::ConstantValue::String(s) => {
                  ConstantValue::String(s.to_string())
                }
              };
              members.insert(
                CompactStr::from(member_name.as_str()),
                ConstExportMeta::new(rolldown_value, false),
              );
            }
          }
        }
      }
      enum_values
    } else {
      FxHashMap::default()
    };

    // Step 2: Run define plugin.
    if let Some(replace_global_define_config) = replace_global_define_config {
      // SAFETY: ReplaceGlobalDefines builds replacement expressions in the program's arena.
      unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
        let ret = ReplaceGlobalDefines::new(allocator, replace_global_define_config.clone())
          .build(scoping.take().unwrap(), program);
        if !ret.changed {
          scoping = Some(ret.scoping);
        }
      });
    }

    // Step 3: Transform TypeScript and jsx.
    // Note: Currently, the newest syntax oxc_transform can lower is ES2026
    // explicit resource management (`using`); the ES2025 regexp features are
    // not transformed. `LOWERABLE_ES_FEATURES` in `rolldown_common` holds the
    // full list `should_transform_js` is decided from.
    let is_not_js = !matches!(parsed_type, OxcParseType::Js);
    let mut preserve_jsx = false;
    if is_not_js
      || bundle_options.transform_options.should_transform_js
      // Run transformer on JS files containing `</script` to handle tagged template literals.
      || contains_script_closing_tag(source.as_bytes())
    {
      // SAFETY: Transformer allocates new nodes in the program's arena.
      unsafe { ast.program_cell_mut() }.with_mut(|fields| {
        // Pass file path only for non-JS modules (TS/TSX/JSX) to enable tsconfig discovery.
        // For plain JS files, we skip tsconfig lookup since they don't need TS-specific transformations.
        let transform_options = bundle_options
          .transform_options
          .options_for_file(is_not_js.then_some(Path::new(module_id.raw_id())), &mut warnings)?;
        if !transform_options.jsx.jsx_plugin {
          preserve_jsx = true;
        }

        let scoping = self.recreate_scoping(&mut scoping, fields.program);
        // The source phase marker and import attributes are not part of the file name, e.g.
        // `_jsxFileName`.
        let stable_path = stable_id.strip_suffix(module_id.raw_id_suffix()).unwrap_or(stable_id);
        let ret = Transformer::new(fields.allocator, Path::new(stable_path), &transform_options)
          .build_with_scoping(scoping, fields.program);

        let diagnostics = ret.diagnostics;
        if diagnostics.has_errors() {
          return Err(BatchedBuildDiagnostic::from(BuildDiagnostic::from_oxc_diagnostics(
            diagnostics.into_iter().filter(|d| d.severity == OxcSeverity::Error),
            &source,
            resolved_id,
            Severity::Error,
            EventKind::TransformError,
          )));
        }
        warnings.extend(BuildDiagnostic::from_oxc_diagnostics(
          diagnostics,
          &source,
          resolved_id,
          Severity::Warning,
          EventKind::ToleratedTransform,
        ));
        Ok(())
      })?;
    }

    let program = ast.program();
    debug_assert!(
      program.source_type.is_javascript(),
      "ECMAScript transform must produce a JavaScript AST"
    );

    // Step 4: Run inject plugin.
    if !bundle_options.inject.is_empty() {
      // SAFETY: InjectGlobalVariables builds its imports and references in the program's arena.
      unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
        let new_scoping = self.recreate_scoping(&mut scoping, program);
        let inject_config = bundle_options.oxc_inject_global_variables_config.clone();
        let ret = InjectGlobalVariables::new(allocator, inject_config).build(new_scoping, program);
        if !ret.changed {
          scoping = Some(ret.scoping);
        }
      });
    }

    // Step 5: Run DCE.
    // Avoid DCE for lazy export.
    let tla_before_dce = if bundle_options.treeshake.is_some() && !has_lazy_export {
      self.eliminate_dead_code(&mut ast, &mut scoping, bundle_options)
    } else {
      None
    };

    // Step 6: Modify AST for Rolldown.
    // SAFETY: PreProcessor builds new nodes in the program's arena.
    let (scoping, import_defer_spans, facade_symbol_reserve) = unsafe { ast.program_cell_mut() }
      .with_mut(|WithMutFields { program, allocator, .. }| {
        let mut pre_processor = PreProcessor::new(
          allocator,
          bundle_options.keep_names,
          Some(&bundle_options.drop_labels),
          bundle_options.experimental.is_import_defer_enabled(),
        );
        pre_processor.visit_program(program);
        let defer_spans = pre_processor.take_defer_spans();
        let facade_symbol_reserve =
          facade_symbol_reserve(program, bundle_options.is_dev_mode_enabled());
        (self.build_scoping(program, facade_symbol_reserve), defer_spans, facade_symbol_reserve)
      });

    let is_dev_mode = bundle_options.is_dev_mode_enabled();
    warnings.extend(import_defer_spans.into_iter().map(|removal| {
      let (span, message) = import_defer_removal_warning(removal, is_dev_mode);
      BuildDiagnostic::oxc_error(
        source.clone(),
        resolved_id.to_string(),
        String::new(),
        message.to_string(),
        vec![LabeledSpan::at(span.start..span.end, "The deferred phase is removed here.")],
        EventKind::UnsupportedFeatureError,
      )
      .with_severity_warning()
    }));

    let enum_member_value_map = enum_values_by_name
      .into_iter()
      .filter_map(|(name, members)| {
        Some((scoping.get_root_binding(name.as_str().into())?, members))
      })
      .collect();

    Ok(ParseToEcmaAstResult {
      tla_before_dce,
      ast,
      scoping,
      facade_symbol_reserve,
      has_lazy_export,
      warnings,
      preserve_jsx,
      enum_member_value_map,
    })
  }

  fn eliminate_dead_code(
    &mut self,
    ast: &mut EcmaAst,
    scoping: &mut Option<Scoping>,
    bundle_options: &NormalizedBundlerOptions,
  ) -> Option<Span> {
    let mut before_dce = TopLevelAwait::default();
    // Even an unreachable await makes evaluation asynchronous. Keep its
    // location for deferred preparation, without retaining the dead code.
    // See internal-docs/import-defer/implementation.md#top-level-await.
    if bundle_options.experimental.is_import_defer_enabled()
      && bundle_options.format.is_esm()
      && ast.source().contains("await")
    {
      before_dce.visit_program(ast.program());
    }
    // SAFETY: Compressor uses the program's arena for replacement nodes.
    unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
      let scoping = self.recreate_scoping(scoping, program);
      let mut treeshake = TreeShakeOptions::from(&bundle_options.treeshake);
      treeshake.invalid_import_side_effects = true;
      let options = CompressOptions {
        target: bundle_options.transform_options.target.clone(),
        treeshake,
        ..CompressOptions::dce()
      };
      Compressor::new(allocator).dead_code_elimination_with_scoping(program, scoping, options);
    });
    before_dce.0
  }

  /// oxc treats every call of a `@__NO_SIDE_EFFECTS__` binding as pure. Direct `eval` can replace
  /// a `let`, a `var` or a function declaration without a write reference, so drop the
  /// annotation of each such binding before the dead code elimination runs.
  fn clear_no_side_effects_replaceable_by_eval(
    &mut self,
    ast: &mut EcmaAst,
    scoping: &mut Option<Scoping>,
  ) {
    let scoping_ref = scoping.as_ref().unwrap();
    if !scoping_ref.root_scope_flags().contains_direct_eval() {
      return;
    }
    let symbols = scoping_ref
      .no_side_effects()
      .iter()
      .copied()
      .filter(|&symbol_id| {
        !scoping_ref.symbol_flags(symbol_id).is_const_variable()
          && scoping_ref.scope_flags(scoping_ref.symbol_scope_id(symbol_id)).contains_direct_eval()
      })
      .collect::<FxHashSet<_>>();
    if symbols.is_empty() {
      return;
    }
    // SAFETY: The visitor only clears annotations and rebuilds semantic IDs.
    unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, .. }| {
      ClearNoSideEffects { symbols: &symbols }.visit_program(program);
      *scoping = Some(self.recreate_scoping(&mut None, program));
    });
  }

  fn recreate_scoping(&mut self, scoping: &mut Option<Scoping>, program: &Program<'_>) -> Scoping {
    if let Some(scoping) = scoping.take() {
      return scoping;
    }
    self.build_scoping(program, 0)
  }

  /// Builds a scoping with room for `extra_symbols` more symbols than the previous build created.
  fn build_scoping(&mut self, program: &Program<'_>, extra_symbols: u32) -> Scoping {
    let ret = semantic_builder_for_transform()
      // Preallocate memory for the underlying data structures.
      .with_stats(Stats { symbols: self.stats.symbols + extra_symbols, ..self.stats })
      .build(program)
      .semantic;
    self.stats = ret.stats();
    ret.into_scoping()
  }
}

fn function_declaration_stmt_start(stmt: &Statement<'_>) -> Option<u32> {
  match stmt {
    Statement::FunctionDeclaration(decl) => Some(decl.span.start),
    Statement::ExportDeclaration(e) => match &e.declaration {
      Declaration::FunctionDeclaration(decl) => Some(decl.span.start),
      _ => None,
    },
    Statement::ExportDefaultDeclaration(e) => match &e.declaration {
      ExportDefaultDeclarationKind::FunctionDeclaration(decl) => Some(decl.span.start),
      _ => None,
    },
    _ => None,
  }
}

struct FunctionDeclarationStartMatcher {
  target_statement_starts: FxHashSet<u32>,
  matched_statement_starts: FxHashSet<u32>,
  remaining_target_count: usize,
}

impl FunctionDeclarationStartMatcher {
  fn new(target_statement_starts: FxHashSet<u32>) -> Self {
    let remaining_target_count = target_statement_starts.len();
    Self {
      target_statement_starts,
      matched_statement_starts: FxHashSet::default(),
      remaining_target_count,
    }
  }
}

impl<'ast> VisitJs<'ast> for FunctionDeclarationStartMatcher {
  fn visit_program(&mut self, program: &Program<'ast>) {
    for stmt in &program.body {
      if self.remaining_target_count == 0 {
        break;
      }
      self.visit_statement(stmt);
    }
  }

  fn visit_statement(&mut self, stmt: &Statement<'ast>) {
    if self.remaining_target_count == 0 {
      return;
    }
    if let Some(start) = function_declaration_stmt_start(stmt) {
      if self.target_statement_starts.contains(&start)
        && self.matched_statement_starts.insert(start)
      {
        self.remaining_target_count -= 1;
      }
    }
    if self.remaining_target_count > 0 {
      walk_js::walk_statement(self, stmt);
    }
  }
}

/// Drops `@__NO_SIDE_EFFECTS__` from the functions that initialize `symbols`.
struct ClearNoSideEffects<'a> {
  symbols: &'a FxHashSet<SymbolId>,
}

impl<'ast> VisitJsMut<'ast> for ClearNoSideEffects<'_> {
  fn visit_function(&mut self, func: &mut Function<'ast>, flags: ScopeFlags) {
    if func.id.as_ref().is_some_and(|id| self.symbols.contains(&id.symbol_id())) {
      func.pure = false;
    }
    walk_js_mut::walk_function(self, func, flags);
  }

  fn visit_variable_declarator(&mut self, decl: &mut VariableDeclarator<'ast>) {
    if let BindingPattern::BindingIdentifier(id) = &decl.id
      && self.symbols.contains(&id.symbol_id())
    {
      match &mut decl.init {
        Some(Expression::FunctionExpression(func)) => func.pure = false,
        Some(Expression::ArrowFunctionExpression(func)) => func.pure = false,
        _ => {}
      }
    }
    walk_js_mut::walk_variable_declarator(self, decl);
  }
}

fn invalid_annotation_warnings(
  program: &Program<'_>,
  source: &ArcStr,
  resolved_id: &str,
) -> Vec<BuildDiagnostic> {
  let not_applied_comments: Vec<_> = program
    .comments
    .iter()
    .filter(|comment| {
      matches!(
        comment.content,
        CommentContent::PureNotApplied | CommentContent::NoSideEffectsNotApplied
      )
    })
    .collect();

  if not_applied_comments.is_empty() {
    return Vec::new();
  }

  let target_statement_starts: FxHashSet<u32> = not_applied_comments
    .iter()
    .filter(|comment| comment.content == CommentContent::PureNotApplied)
    .map(|comment| comment.attached_to)
    .collect();
  let mut function_declaration_start_matcher =
    FunctionDeclarationStartMatcher::new(target_statement_starts);
  function_declaration_start_matcher.visit_program(program);

  not_applied_comments
    .into_iter()
    .map(|comment| {
      let span = comment.span;
      let annotation = source[span.start as usize..span.end as usize].to_string();
      let is_before_function_declaration = comment.content == CommentContent::PureNotApplied
        && function_declaration_start_matcher
          .matched_statement_starts
          .contains(&comment.attached_to);
      BuildDiagnostic::invalid_annotation(
        resolved_id.to_string(),
        annotation,
        source.clone(),
        span,
        is_before_function_declaration,
        comment.content == CommentContent::NoSideEffectsNotApplied,
      )
      .with_severity_warning()
    })
    .collect()
}

#[cfg(test)]
mod tests {
  use oxc::span::SourceType;
  use rolldown_ecmascript::EcmaCompiler;
  use rolldown_error::Severity;

  use super::invalid_annotation_warnings;

  #[test]
  fn invalid_annotations_have_warning_severity_and_matching_guidance() {
    let mut ast = EcmaCompiler::parse(
      "main.js",
      "/* #__PURE__ */ globalThis.foo; /* #__NO_SIDE_EFFECTS__ */ globalThis.bar;",
      SourceType::default(),
    )
    .unwrap();
    let source = ast.source().clone();
    let warnings = invalid_annotation_warnings(ast.program(), &source, "main.js");

    assert_eq!(warnings.len(), 2);
    for (warning, anchor) in warnings.iter().zip(["pure", "no-side-effects"]) {
      assert_eq!(warning.severity(), Severity::Warning);
      let rendered = warning.to_diagnostic().convert_to_string(false);
      assert!(rendered.contains(&format!(
        "Correct annotation placement: https://rolldown.rs/in-depth/dead-code-elimination#{anchor}"
      )));
    }
  }
}
