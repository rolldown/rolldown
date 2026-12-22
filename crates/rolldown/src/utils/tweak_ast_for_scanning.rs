use oxc::allocator::GetAllocator;
use oxc::allocator::{Allocator, ReplaceWith, TakeIn};
use oxc::ast::ast::{self, Statement};
use oxc::ast::builder::{AstBuilder, GetAstBuilder};
use oxc::ast_visit::{VisitJsMut, walk_js_mut};
use oxc::span::{GetSpan, SPAN, Span};
use rolldown_ecmascript_utils::{ExpressionExt, StatementExt};
use rustc_hash::FxHashSet;

/// Pre-process is a essential step to make rolldown generate correct and efficient code.
pub struct PreProcessor<'ast, 'a> {
  ast_builder: AstBuilder<'ast>,
  /// Labels listed in `transform.dropLabels`. When non-empty, any matching
  /// `LabeledStatement` is replaced with an empty statement before scanning,
  /// so dynamic imports nested inside the dropped block never enter the
  /// module graph.
  drop_labels: Option<&'a FxHashSet<String>>,
  /// `experimental.importDefer`. When it is off, the `defer` phase of each
  /// import is removed. When it is on, the phase stays, except for an
  /// `import.defer()` whose specifier is not a static string or that has a
  /// `/* @vite-ignore */` comment.
  import_defer: bool,
  /// True whenever `PreProcessor` performs a mutation that changes AST shape,
  /// statement order, bindings, or creates nodes with `NodeId::DUMMY` (everything
  /// except clearing `ImportPhase::Defer`, which `oxc_semantic` never reads).
  invalidated_scoping: bool,
  /// The positions that the `/* @vite-ignore */` comments attach to, in order.
  vite_ignore_positions: Vec<u32>,
  /// The `import defer ...` statements / expressions whose `defer` phase
  /// was lowered to a regular import. Read after `visit_program` to emit the
  /// `UNSUPPORTED_FEATURE` warning.
  defer_spans: Vec<DeferPhaseRemoval>,
}

/// An import whose `defer` phase the pre-processor removed.
#[derive(Debug, Clone, Copy)]
pub enum DeferPhaseRemoval {
  /// `experimental.importDefer` is off.
  OptionOff(Span),
  /// `import.defer(expr)` where `expr` is not a static string. Rolldown cannot
  /// know the module at build time, so it keeps `import(expr)`.
  NonStaticSpecifier(Span),
  /// `import.defer()` with a `/* @vite-ignore */` comment. The scanner adds no
  /// import record for such a call, so the build cannot defer its module.
  IgnoredByComment(Span),
}

impl<'ast, 'a> PreProcessor<'ast, 'a> {
  pub fn new(
    alloc: &'ast Allocator,
    program: &ast::Program<'ast>,
    drop_labels: Option<&'a FxHashSet<String>>,
    import_defer: bool,
  ) -> Self {
    Self {
      ast_builder: AstBuilder::from_program(alloc, program),
      drop_labels: drop_labels.filter(|set| !set.is_empty()),
      import_defer,
      invalidated_scoping: false,
      vite_ignore_positions: vec![],
      defer_spans: vec![],
    }
  }

  pub fn invalidated_scoping(&self) -> bool {
    self.invalidated_scoping
  }

  /// Whether a `/* @vite-ignore */` comment attaches to a token in `span`. The scanner uses the
  /// same rule (`is_import_expr_ignored_by_comment`).
  fn has_vite_ignore_comment(&self, span: Span) -> bool {
    let index = self.vite_ignore_positions.partition_point(|&position| position < span.start);
    self.vite_ignore_positions.get(index).is_some_and(|&position| position < span.end)
  }

  pub fn take_defer_spans(&mut self) -> Vec<DeferPhaseRemoval> {
    std::mem::take(&mut self.defer_spans)
  }

  /// Replace `it` with an empty statement when it is a `LabeledStatement`
  /// whose label name appears in `drop_labels`. Returns true if a replacement
  /// was performed, so callers can skip walking into the dropped subtree.
  fn try_drop_labeled(&mut self, it: &mut Statement<'ast>) -> bool {
    let Some(labels) = self.drop_labels else { return false };
    if let Statement::LabeledStatement(stmt) = it
      && labels.contains(stmt.label.name.as_str())
    {
      *it = ast::Statement::new_empty_statement(stmt.span, self);
      self.invalidated_scoping = true;
      return true;
    }
    false
  }
}

impl<'ast> VisitJsMut<'ast> for PreProcessor<'ast, '_> {
  fn visit_import_declaration(&mut self, it: &mut ast::ImportDeclaration<'ast>) {
    if !self.import_defer && matches!(it.phase, Some(ast::ImportPhase::Defer)) {
      self.defer_spans.push(DeferPhaseRemoval::OptionOff(it.span));
      it.phase = None;
    }
    walk_js_mut::walk_import_declaration(self, it);
  }

  fn visit_program(&mut self, program: &mut ast::Program<'ast>) {
    self.vite_ignore_positions = program
      .comments
      .iter()
      .filter(|comment| comment.is_vite())
      .map(|comment| comment.attached_to)
      .collect();
    self.vite_ignore_positions.sort_unstable();

    let needs_hoisting = program
      .body
      .iter()
      .skip_while(|stmt| stmt.is_module_declaration_with_source())
      .any(StatementExt::is_module_declaration_with_source);
    if !needs_hoisting {
      for stmt in &mut program.body {
        self.visit_statement(stmt);
      }
      return;
    }

    self.invalidated_scoping = true;
    let original_body = program.body.take_in(self);
    program.body.reserve_exact(original_body.len());
    let mut top_level_stmt_temp_storage = Vec::with_capacity(
      original_body.iter().filter(|stmt| !stmt.is_module_declaration_with_source()).count(),
    );

    for mut stmt in original_body {
      if self.try_drop_labeled(&mut stmt) {
        top_level_stmt_temp_storage.push(stmt);
        continue;
      }
      walk_js_mut::walk_statement(self, &mut stmt);
      if stmt.is_module_declaration_with_source() {
        program.body.push(stmt);
      } else {
        top_level_stmt_temp_storage.push(stmt);
      }
    }
    program.body.extend(top_level_stmt_temp_storage);
  }

  fn visit_statement(&mut self, it: &mut Statement<'ast>) {
    if !self.try_drop_labeled(it) {
      walk_js_mut::walk_statement(self, it);
    }
  }

  fn visit_import_expression(&mut self, it: &mut ast::ImportExpression<'ast>) {
    if matches!(it.phase, Some(ast::ImportPhase::Defer)) {
      if !self.import_defer {
        self.defer_spans.push(DeferPhaseRemoval::OptionOff(it.span));
        it.phase = None;
      } else if it.source.as_static_module_request().is_none() {
        self.defer_spans.push(DeferPhaseRemoval::NonStaticSpecifier(it.span));
        it.phase = None;
      } else if self.has_vite_ignore_comment(it.span) {
        self.defer_spans.push(DeferPhaseRemoval::IgnoredByComment(it.span));
        it.phase = None;
      }
    }
    walk_js_mut::walk_import_expression(self, it);
  }

  fn visit_expression(&mut self, it: &mut ast::Expression<'ast>) {
    // transpose `require(test ? 'a' : 'b')` into `test ? require('a') : require('b')`
    if matches!(it, ast::Expression::CallExpression(expr)
    if expr.callee.is_specific_id("require")
      && expr.arguments.len() == 1
      && matches!(
        expr.arguments[0].as_expression(),
        Some(ast::Expression::ConditionalExpression(_))
      ))
    {
      self.invalidated_scoping = true;
      it.replace_with(|old| {
        let ast::Expression::CallExpression(call_expr) = old else { unreachable!() };
        let Some(ast::Argument::ConditionalExpression(cond_expr)) =
          call_expr.unbox().arguments.into_iter().next()
        else {
          unreachable!()
        };
        let cond_expr = cond_expr.unbox();
        ast::Expression::new_conditional_expression(
          SPAN,
          cond_expr.test,
          ast::Expression::new_call_expression(
            SPAN,
            ast::Expression::new_identifier(SPAN, "require", self),
            None,
            [ast::Argument::from(cond_expr.consequent)],
            false,
            self,
          ),
          ast::Expression::new_call_expression(
            SPAN,
            ast::Expression::new_identifier(SPAN, "require", self),
            None,
            [ast::Argument::from(cond_expr.alternate)],
            false,
            self,
          ),
          self,
        )
      });
    }
    // transpose `import(test ? 'a' : 'b')` into `test ? import('a') : import('b')`. Both imports
    // keep the phase. An import with a `/* @vite-ignore */` comment stays as it is, so the
    // scanner still ignores it.
    else if matches!(it, ast::Expression::ImportExpression(expr)
      if expr.options.is_none()
        && matches!(expr.source, ast::Expression::ConditionalExpression(_))
        && !self.has_vite_ignore_comment(expr.span))
    {
      self.invalidated_scoping = true;
      it.replace_with(|old| {
        let ast::Expression::ImportExpression(import_expr) = old else { unreachable!() };
        let import_expr = import_expr.unbox();
        let ast::Expression::ConditionalExpression(cond_expr) = import_expr.source else {
          unreachable!()
        };
        let cond_expr = cond_expr.unbox();
        let (consequent_span, alternate_span) =
          (cond_expr.consequent.span(), cond_expr.alternate.span());
        ast::Expression::new_conditional_expression(
          SPAN,
          cond_expr.test,
          ast::Expression::new_import_expression(
            consequent_span,
            cond_expr.consequent,
            None,
            import_expr.phase,
            self,
          ),
          ast::Expression::new_import_expression(
            alternate_span,
            cond_expr.alternate,
            None,
            import_expr.phase,
            self,
          ),
          self,
        )
      });
    }
    walk_js_mut::walk_expression(self, it);
  }
}

impl<'ast> GetAstBuilder<'ast> for PreProcessor<'ast, '_> {
  type Builder = AstBuilder<'ast>;

  #[inline]
  fn builder(&self) -> &AstBuilder<'ast> {
    &self.ast_builder
  }
}

impl<'ast> GetAllocator<'ast> for PreProcessor<'ast, '_> {
  #[inline]
  fn allocator(&self) -> &'ast Allocator {
    self.ast_builder.allocator()
  }
}

#[cfg(test)]
mod tests {
  use oxc::ast_visit::VisitJsMut;
  use oxc::span::SourceType;
  use rolldown_ecmascript::{EcmaCompiler, WithMutFields};
  use rustc_hash::FxHashSet;

  use super::PreProcessor;

  #[derive(Default)]
  struct PreProcessorCase {
    name: &'static str,
    source: &'static str,
    drop_label: Option<&'static str>,
    expect_invalidated: bool,
    expect_defer_spans: usize,
    expect_top_level_stmts: usize,
  }

  fn run_pre_processor_case(case: &PreProcessorCase) {
    let mut ast = EcmaCompiler::parse("test.js", case.source, SourceType::mjs()).unwrap();
    let drop_labels: FxHashSet<String> = case.drop_label.into_iter().map(str::to_string).collect();
    let drop_labels_opt = (!drop_labels.is_empty()).then_some(&drop_labels);

    // SAFETY: PreProcessor builds new nodes in the program's arena.
    unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
      let mut pre_processor = PreProcessor::new(allocator, program, drop_labels_opt, false);
      pre_processor.visit_program(program);
      assert_eq!(
        pre_processor.invalidated_scoping(),
        case.expect_invalidated,
        "invalidated_scoping mismatch for case: {}",
        case.name
      );
      assert_eq!(
        pre_processor.take_defer_spans().len(),
        case.expect_defer_spans,
        "defer_spans len mismatch for case: {}",
        case.name
      );
      assert_eq!(
        program.body.len(),
        case.expect_top_level_stmts,
        "body len mismatch for case: {}",
        case.name
      );
    });
  }

  #[test]
  fn pre_processor_invalidation_matrix() {
    let cases = [
      PreProcessorCase {
        name: "unchanged esm",
        source: "import x from 'a'; export const y = x + 1;",
        expect_top_level_stmts: 2,
        ..Default::default()
      },
      PreProcessorCase {
        name: "import defer declaration lowered does not invalidate",
        source: "import defer * as ns from 'a'; console.log(ns);",
        expect_defer_spans: 1,
        expect_top_level_stmts: 2,
        ..Default::default()
      },
      PreProcessorCase {
        name: "import.defer expression lowered does not invalidate",
        source: "export const p = import.defer('a');",
        expect_defer_spans: 1,
        expect_top_level_stmts: 1,
        ..Default::default()
      },
      PreProcessorCase {
        name: "hoisted import invalidates",
        source: "console.log(1); import 'a';",
        expect_invalidated: true,
        expect_top_level_stmts: 2,
        ..Default::default()
      },
      PreProcessorCase {
        name: "hoisted import defer lowers phase and invalidates",
        source: "console.log(1); import defer * as ns from 'a';",
        expect_invalidated: true,
        expect_defer_spans: 1,
        expect_top_level_stmts: 2,
        ..Default::default()
      },
      PreProcessorCase {
        name: "drop_labels top-level match invalidates",
        source: "DEBUG: console.log(1); export const x = 1;",
        drop_label: Some("DEBUG"),
        expect_invalidated: true,
        expect_top_level_stmts: 2,
        ..Default::default()
      },
      PreProcessorCase {
        name: "drop_labels nested match invalidates",
        source: "export function f() { DEBUG: console.log(1); }",
        drop_label: Some("DEBUG"),
        expect_invalidated: true,
        expect_top_level_stmts: 1,
        ..Default::default()
      },
      PreProcessorCase {
        name: "drop_labels non-matching label does not invalidate",
        source: "KEEP: console.log(1);",
        drop_label: Some("DEBUG"),
        expect_top_level_stmts: 1,
        ..Default::default()
      },
      PreProcessorCase {
        name: "require conditional transpose invalidates",
        source: "const x = require(cond ? 'a' : 'b');",
        expect_invalidated: true,
        expect_top_level_stmts: 1,
        ..Default::default()
      },
      PreProcessorCase {
        name: "import conditional transpose invalidates",
        source: "const p = import(cond ? 'a' : 'b');",
        expect_invalidated: true,
        expect_top_level_stmts: 1,
        ..Default::default()
      },
    ];

    for case in &cases {
      run_pre_processor_case(case);
    }
  }
}
