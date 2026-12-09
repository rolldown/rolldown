use itertools::Itertools;
use oxc::allocator::GetAllocator;
use oxc::allocator::{Allocator, ReplaceWith, TakeIn};
use oxc::ast::ast::{self, BindingPattern, Declaration, Statement};
use oxc::ast::builder::{AstBuilder, GetAstBuilder};
use oxc::ast_visit::{VisitJsMut, walk_js_mut};
use oxc::span::{SPAN, Span};
use rolldown_ecmascript_utils::{ExpressionExt, StatementExt};
use rustc_hash::FxHashSet;

/// Pre-process is a essential step to make rolldown generate correct and efficient code.
pub struct PreProcessor<'ast, 'a> {
  ast_builder: AstBuilder<'ast>,
  keep_names: bool,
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
  /// Empty when `import_defer` is off.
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
    keep_names: bool,
    drop_labels: Option<&'a FxHashSet<String>>,
    import_defer: bool,
  ) -> Self {
    Self {
      ast_builder: AstBuilder::new(alloc),
      keep_names,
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

  /// split `var a = 1, b = 2;` into `var a = 1; var b = 2;`
  fn split_var_declaration(
    &self,
    var_decl: &mut ast::VariableDeclaration<'ast>,
    named_decl_span: Option<Span>,
  ) -> Vec<Statement<'ast>> {
    // Keep the original statement span on the first replacement (on the export
    // wrapper when there is one, on the declaration itself otherwise) so
    // comments attached to the statement's start position stay attached.
    let var_decl_span = var_decl.span;
    var_decl
      .declarations
      .take_in(self)
      .into_iter()
      .enumerate()
      .map(|(i, declarator)| {
        let new_decl = ast::VariableDeclaration::boxed(
          if i == 0 && named_decl_span.is_none() { var_decl_span } else { SPAN },
          var_decl.kind,
          oxc::allocator::Vec::from_iter_in([declarator], self),
          var_decl.declare,
          self,
        );
        if let Some(named_decl_span) = named_decl_span {
          Statement::new_export_declaration(
            if i == 0 { named_decl_span } else { SPAN },
            Declaration::VariableDeclaration(new_decl),
            self,
          )
        } else {
          Statement::VariableDeclaration(new_decl)
        }
      })
      .collect_vec()
  }

  fn should_split_var_declaration(var_decl: &ast::VariableDeclaration<'ast>) -> bool {
    var_decl.declarations.len() > 1
      && var_decl
        .declarations
        .iter()
        .all(|declarator| matches!(declarator.id, BindingPattern::BindingIdentifier(_)))
  }

  /// Read-only mirror of [`Self::split_multi_declarator`].
  fn will_split_multi_declarator(
    stmt: &Statement<'ast>,
    top_level: bool,
    keep_names: bool,
  ) -> bool {
    match stmt {
      Statement::ExportDeclaration(export_decl) => matches!(
        &export_decl.declaration,
        Declaration::VariableDeclaration(var_decl) if Self::should_split_var_declaration(var_decl)
      ),
      Statement::VariableDeclaration(var_decl) => {
        (top_level || keep_names) && Self::should_split_var_declaration(var_decl)
      }
      _ => false,
    }
  }

  /// Decide whether a single statement should be split into one statement per
  /// declarator, and if so produce the replacement statements.
  ///
  /// The decision is made here — at the statement level, where the full
  /// statement (export wrapper included) is visible — so every statement is
  /// inspected exactly once by exactly one caller. There is no deferred
  /// replacement map and no exported-vs-bare ambiguity, which is what made the
  /// previous two-visitor approach (and its `next_declaration_is_exported`
  /// referee flag) fragile.
  ///
  /// - `export var a = 1, b = 2;` -> `export var a = 1; export var b = 2;` (always; per-export tree-shaking)
  /// - `var a = 1, b = 2;` at top level -> `var a = 1; var b = 2;` (always; per-declarator tree-shaking)
  /// - `var a = 1, b = 2;` nested -> `var a = 1; var b = 2;` (only under `keepNames`)
  /// - `const [a] = iterable, b = 2;` -> left grouped; destructuring can perform iterator/property work
  ///
  /// Tree-shaking includes whole top-level statements, so a bare multi-declarator
  /// statement must be split too: demanding one declarator (via `export { a }`, or
  /// any other reference) would otherwise keep all of them, and the dce-only
  /// minifier can't clean up declarators that reference each other in a cycle
  /// (see rolldown/rolldown#10165). Nested declarations never get their own
  /// statement info, so splitting them only matters for `keepNames`. The split is
  /// limited to plain identifier bindings because destructuring has binding-time
  /// effects that are not represented after the declarator is isolated.
  fn split_multi_declarator(
    &self,
    stmt: &mut Statement<'ast>,
    top_level: bool,
  ) -> Option<Vec<Statement<'ast>>> {
    match stmt {
      Statement::ExportDeclaration(export_decl) => {
        let export_decl_span = export_decl.span;
        let Declaration::VariableDeclaration(var_decl) = &mut export_decl.declaration else {
          return None;
        };
        Self::should_split_var_declaration(var_decl)
          .then(|| self.split_var_declaration(var_decl, Some(export_decl_span)))
      }
      Statement::VariableDeclaration(var_decl) => ((top_level || self.keep_names)
        && Self::should_split_var_declaration(var_decl))
      .then(|| self.split_var_declaration(var_decl, None)),
      _ => None,
    }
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
    let mut seen_non_hoisted = false;
    let mut needs_rebuild_body = false;
    for stmt in &program.body {
      if stmt.is_module_declaration_with_source() {
        if seen_non_hoisted {
          needs_rebuild_body = true;
          break;
        }
      } else {
        seen_non_hoisted = true;
        if Self::will_split_multi_declarator(stmt, true, self.keep_names) {
          needs_rebuild_body = true;
          break;
        }
      }
    }

    if self.import_defer {
      self.vite_ignore_positions = program
        .comments
        .iter()
        .filter(|comment| comment.is_vite())
        .map(|comment| comment.attached_to)
        .collect();
      self.vite_ignore_positions.sort_unstable();
    }

    if !needs_rebuild_body {
      for stmt in &mut program.body {
        if !self.try_drop_labeled(stmt) {
          walk_js_mut::walk_statement(self, stmt);
        }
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
      if let Some(split) = self.split_multi_declarator(&mut stmt, true) {
        top_level_stmt_temp_storage.extend(split);
      } else if stmt.is_module_declaration_with_source() {
        program.body.push(stmt);
      } else {
        top_level_stmt_temp_storage.push(stmt);
      }
    }
    program.body.extend(top_level_stmt_temp_storage);
  }

  /// Single-statement slots (e.g. a braceless `if (cond) var a = fn, b = fn;`)
  /// don't go through `visit_statements`, so the split is handled here too.
  /// Because the split yields several statements that can't occupy a single
  /// slot, the result is wrapped in a block.
  fn visit_statement(&mut self, it: &mut Statement<'ast>) {
    if self.drop_labels.is_none() && !self.keep_names {
      walk_js_mut::walk_statement(self, it);
      return;
    }
    if self.try_drop_labeled(it) {
      return;
    }
    walk_js_mut::walk_statement(self, it);
    if let Some(split) = self.split_multi_declarator(it, false) {
      self.invalidated_scoping = true;
      *it =
        Statement::new_block_statement(SPAN, oxc::allocator::Vec::from_iter_in(split, self), self);
    }
  }

  /// If `keep_names` is true, we keep the names of (function/class) variable
  /// declarations even when they are not top level, by splitting multi-declarator
  /// `var`s here so each binding becomes independently tree-shakeable.
  fn visit_statements(&mut self, it: &mut oxc::allocator::Vec<'ast, Statement<'ast>>) {
    if !self.keep_names {
      walk_js_mut::walk_statements(self, it);
      return;
    }
    if !it.iter().any(|stmt| Self::will_split_multi_declarator(stmt, false, true)) {
      for stmt in it.iter_mut() {
        if !self.try_drop_labeled(stmt) {
          walk_js_mut::walk_statement(self, stmt);
        }
      }
      return;
    }
    self.invalidated_scoping = true;
    let stmts = it.take_in(self);
    for mut stmt in stmts {
      if self.try_drop_labeled(&mut stmt) {
        it.push(stmt);
        continue;
      }
      walk_js_mut::walk_statement(self, &mut stmt);
      if let Some(split) = self.split_multi_declarator(&mut stmt, false) {
        it.extend(split);
      } else {
        it.push(stmt);
      }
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
    // transpose `import(test ? 'a' : 'b')` into `test ? import('a') : import('b')`
    else if matches!(it, ast::Expression::ImportExpression(expr)
      if expr.options.is_none()
        && matches!(expr.source, ast::Expression::ConditionalExpression(_)))
    {
      self.invalidated_scoping = true;
      it.replace_with(|old| {
        let ast::Expression::ImportExpression(import_expr) = old else { unreachable!() };
        let ast::Expression::ConditionalExpression(cond_expr) = import_expr.unbox().source else {
          unreachable!()
        };
        let cond_expr = cond_expr.unbox();
        ast::Expression::new_conditional_expression(
          SPAN,
          cond_expr.test,
          ast::Expression::new_import_expression(SPAN, cond_expr.consequent, None, None, self),
          ast::Expression::new_import_expression(SPAN, cond_expr.alternate, None, None, self),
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
    keep_names: bool,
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
      let mut pre_processor = PreProcessor::new(allocator, case.keep_names, drop_labels_opt, false);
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
        name: "top-level var split invalidates",
        source: "var a = 1, b = 2;",
        expect_invalidated: true,
        expect_top_level_stmts: 2,
        ..Default::default()
      },
      PreProcessorCase {
        name: "top-level export const split invalidates",
        source: "export const a = 1, b = 2;",
        expect_invalidated: true,
        expect_top_level_stmts: 2,
        ..Default::default()
      },
      PreProcessorCase {
        name: "nested block split under keep_names invalidates",
        source: "function f() { var a = () => 1, b = () => 2; return a() + b(); }",
        keep_names: true,
        expect_invalidated: true,
        expect_top_level_stmts: 1,
        ..Default::default()
      },
      PreProcessorCase {
        name: "nested block unchanged under keep_names does not invalidate",
        source: "function f() { const a = 1; const b = 2; return a + b; }",
        keep_names: true,
        expect_top_level_stmts: 1,
        ..Default::default()
      },
      PreProcessorCase {
        name: "nested single-stmt split under keep_names invalidates",
        source: "if (cond) var a = () => 1, b = () => 2;",
        keep_names: true,
        expect_invalidated: true,
        expect_top_level_stmts: 1,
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
