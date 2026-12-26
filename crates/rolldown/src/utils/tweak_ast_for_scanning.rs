use oxc::allocator::{Allocator, GetAllocator, ReplaceWith, TakeIn};
use oxc::ast::ast::{self, Statement};
use oxc::ast::builder::{AstBuilder, GetAstBuilder};
use oxc::ast_visit::{VisitJs, VisitJsMut, walk_js, walk_js_mut};
use oxc::semantic::{ReferenceId, Scoping, SymbolId};
use oxc::span::{GetSpan, SPAN, Span};
use oxc::syntax::symbol::SymbolFlags;
use rolldown_common::ModuleDefFormat;
use rolldown_ecmascript_utils::{ExpressionExt, StatementExt};
use rustc_hash::{FxHashMap, FxHashSet};

/// Pre-process is a essential step to make rolldown generate correct and efficient code.
pub struct PreProcessor<'ast, 'a> {
  ast_builder: AstBuilder<'ast>,
  /// used to store none_hoisted statements.
  top_level_stmt_temp_storage: Vec<Statement<'ast>>,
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
  /// True when the pass changed the AST shape, the statement order or the bindings.
  /// Clearing `ImportPhase::Defer` does not count, `oxc_semantic` never reads it.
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
      top_level_stmt_temp_storage: vec![],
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
    let original_body = program.body.take_in(self);
    program.body.reserve_exact(original_body.len());
    self.top_level_stmt_temp_storage = Vec::with_capacity(
      original_body.iter().filter(|stmt| !stmt.is_module_declaration_with_source()).count(),
    );

    for mut stmt in original_body {
      if self.try_drop_labeled(&mut stmt) {
        self.top_level_stmt_temp_storage.push(stmt);
        continue;
      }
      walk_js_mut::walk_statement(self, &mut stmt);
      if stmt.is_module_declaration_with_source() {
        self.invalidated_scoping |= !self.top_level_stmt_temp_storage.is_empty();
        program.body.push(stmt);
      } else {
        self.top_level_stmt_temp_storage.push(stmt);
      }
    }
    program.body.extend(std::mem::take(&mut self.top_level_stmt_temp_storage));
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum CjsParamLoweringKind {
  /// `exports` / `module`: redeclaring a CJS wrapper parameter with `var` refers to the parameter
  /// itself, so `var exports = init` lowers to `exports = init` and `var exports;` is dropped.
  AssignOrDrop,
  /// `require`: not a parameter of `__commonJSMin`, so only self-preserving fallback declarations
  /// (`var require;`, `var require = require || null;`, etc.) without later mutations are dropped.
  DropOnly,
}

/// Lowers top-level `var` redeclarations of CommonJS wrapper parameters (`exports`, `module`,
/// `require`) before module DCE and AST scanning.
///
/// In Node.js, CommonJS modules run inside `(function(exports, require, module, ...) { ... })`, so
/// a root-scoped `var exports = exports || {}` reuses the `exports` parameter instead of creating a
/// new `undefined`-initialized local. Without lowering before DCE, `oxc_semantic` binds `exports`/
/// `module`/`require` as root locals, allowing module DCE to fold uninitialized `.js` CJS bindings
/// to `undefined` and hiding them from CJS parameter detection and `require()` bundling.
pub fn lower_cjs_wrapper_param_var_declarations<'ast>(
  allocator: &'ast Allocator,
  program: &mut ast::Program<'ast>,
  scoping: &Scoping,
  module_def_format: ModuleDefFormat,
  has_runtime_require: bool,
) -> bool {
  if matches!(
    module_def_format,
    ModuleDefFormat::EsmMjs | ModuleDefFormat::EsmMts | ModuleDefFormat::EsmPackageJson
  ) {
    return false;
  }

  let root_var_binding = |name: &str| -> Option<SymbolId> {
    let sym = scoping.get_root_binding(name.into())?;
    let flags = scoping.symbol_flags(sym);
    (flags.contains(SymbolFlags::FunctionScopedVariable) && !flags.is_function()).then_some(sym)
  };

  let mut candidates: Vec<(SymbolId, CjsParamLoweringKind)> = Vec::new();
  if let Some(sym) = root_var_binding("exports") {
    candidates.push((sym, CjsParamLoweringKind::AssignOrDrop));
  }
  if let Some(sym) = root_var_binding("module") {
    candidates.push((sym, CjsParamLoweringKind::AssignOrDrop));
  }
  if let Some(sym) = root_var_binding("require") {
    // Only drop `var require` when no other write mutates `require`.
    if scoping.get_resolved_references(sym).all(|r| !r.is_write()) {
      candidates.push((sym, CjsParamLoweringKind::DropOnly));
    }
  }
  if candidates.is_empty() {
    return false;
  }

  // Never rewrite ES modules (`import`, `export`, or top-level `await`).
  if has_esm_syntax(program) {
    return false;
  }

  // Preserve Annex B `try {} catch (exports) { var exports = ... }` semantics.
  let catch_vars: FxHashSet<SymbolId> =
    scoping.catch_var_bindings().map(|(_, var_sym)| var_sym).collect();
  candidates.retain(|(sym, _)| !catch_vars.contains(sym));
  if candidates.is_empty() {
    return false;
  }

  let mut validator = CjsParamVarValidator::new(scoping, &candidates, has_runtime_require);
  validator.visit_program(program);

  let is_explicit_cjs = matches!(
    module_def_format,
    ModuleDefFormat::Cjs | ModuleDefFormat::Cts | ModuleDefFormat::CjsPackageJson
  );
  let has_other_cjs_signal = is_explicit_cjs
    || validator.has_top_level_return
    || ["exports", "module", "require"]
      .iter()
      .any(|name| scoping.root_unresolved_references().contains_key(*name));

  let mut eligible: FxHashMap<SymbolId, CjsParamLoweringKind> = FxHashMap::default();
  for &(sym, kind) in &candidates {
    let info = &validator.info[&sym];
    if info.ineligible || !info.saw_declarator {
      continue;
    }
    match kind {
      CjsParamLoweringKind::AssignOrDrop => {
        // Only lower when the module can actually observe the initial CJS parameter value. An
        // unconditional top-level `var exports = { ... }` that never reads the initial parameter
        // detaches immediately and behaves identically as a local variable (preserving DCE).
        if !info.reads_initial_value() {
          continue;
        }
      }
      CjsParamLoweringKind::DropOnly => {
        // Never drop `var require = ...` in an unknown-format `.js` file with no CJS signals
        // (e.g., RequireJS / AMD loaders with `var require = require || createLoader()`).
        if !has_other_cjs_signal
          && !eligible.values().any(|k| *k == CjsParamLoweringKind::AssignOrDrop)
        {
          continue;
        }
      }
    }
    eligible.insert(sym, kind);
  }

  if eligible.is_empty() {
    return false;
  }

  let mut rewriter = CjsParamVarRewriter {
    ast_builder: AstBuilder::from_program(allocator, program),
    eligible,
    changed: false,
  };
  rewriter.visit_program(program);
  rewriter.changed
}

struct TopLevelAwaitFinder(bool);

impl<'ast> VisitJs<'ast> for TopLevelAwaitFinder {
  fn visit_await_expression(&mut self, _: &ast::AwaitExpression<'ast>) {
    self.0 = true;
  }

  fn visit_for_of_statement(&mut self, stmt: &ast::ForOfStatement<'ast>) {
    if stmt.r#await {
      self.0 = true;
      return;
    }
    walk_js::walk_for_of_statement(self, stmt);
  }

  fn visit_function(&mut self, _: &ast::Function<'ast>, _: oxc::semantic::ScopeFlags) {}
  fn visit_arrow_function_expression(&mut self, _: &ast::ArrowFunctionExpression<'ast>) {}
  fn visit_static_block(&mut self, _: &ast::StaticBlock<'ast>) {}
}

fn has_esm_syntax(program: &ast::Program<'_>) -> bool {
  if program.body.iter().any(Statement::is_module_declaration) {
    return true;
  }
  let mut finder = TopLevelAwaitFinder(false);
  finder.visit_program(program);
  finder.0
}

fn is_sym_ident(expr: &ast::Expression<'_>, sym: SymbolId, scoping: &Scoping) -> bool {
  matches!(
    expr.without_parentheses(),
    ast::Expression::Identifier(id)
      if id.reference_id.get().and_then(|rid| scoping.get_reference(rid).symbol_id()) == Some(sym)
  )
}

fn string_literal_value<'a>(expr: &'a ast::Expression<'a>) -> Option<&'a str> {
  match expr.without_parentheses() {
    ast::Expression::StringLiteral(s) => s.value.as_str(),
    _ => None,
  }
}

/// Returns `Some(true)` if `test` is guaranteed truthy when `sym` is a function (CJS `require`),
/// `Some(false)` if guaranteed falsy, or `None` otherwise.
fn eval_typeof_require_check(
  test: &ast::Expression<'_>,
  sym: SymbolId,
  scoping: &Scoping,
) -> Option<bool> {
  let ast::Expression::BinaryExpression(bin) = test.without_parentheses() else {
    return None;
  };
  let is_eq = match bin.operator {
    ast::BinaryOperator::StrictEquality | ast::BinaryOperator::Equality => true,
    ast::BinaryOperator::StrictInequality | ast::BinaryOperator::Inequality => false,
    _ => return None,
  };
  let is_typeof_sym = |e: &ast::Expression<'_>| {
    matches!(
      e.without_parentheses(),
      ast::Expression::UnaryExpression(u)
        if u.operator == ast::UnaryOperator::Typeof && is_sym_ident(&u.argument, sym, scoping)
    )
  };
  let tag = if is_typeof_sym(&bin.left) {
    string_literal_value(&bin.right)?
  } else if is_typeof_sym(&bin.right) {
    string_literal_value(&bin.left)?
  } else {
    return None;
  };
  match tag {
    "function" => Some(is_eq),
    "undefined" => Some(!is_eq),
    _ => None,
  }
}

/// Returns `true` when `init` is a side-effect-free self-preserving fallback for the CommonJS
/// `require` function parameter (e.g. `require`, `require || null`, `require ?? null`,
/// `typeof require === 'function' ? require : null`).
fn is_self_preserving_require_init(
  init: &ast::Expression<'_>,
  sym: SymbolId,
  scoping: &Scoping,
) -> bool {
  if is_sym_ident(init, sym, scoping) {
    return true;
  }
  match init.without_parentheses() {
    ast::Expression::LogicalExpression(logical)
      if matches!(logical.operator, ast::LogicalOperator::Or | ast::LogicalOperator::Coalesce) =>
    {
      is_sym_ident(&logical.left, sym, scoping)
    }
    ast::Expression::ConditionalExpression(cond) => {
      if is_sym_ident(&cond.test, sym, scoping) {
        is_sym_ident(&cond.consequent, sym, scoping)
      } else if let Some(known) = eval_typeof_require_check(&cond.test, sym, scoping) {
        if known {
          is_sym_ident(&cond.consequent, sym, scoping)
        } else {
          is_sym_ident(&cond.alternate, sym, scoping)
        }
      } else {
        false
      }
    }
    _ => false,
  }
}

fn is_static_require_call(
  call: &ast::CallExpression<'_>,
  sym: SymbolId,
  scoping: &Scoping,
) -> bool {
  !call.optional
    && is_sym_ident(&call.callee, sym, scoping)
    && match call.arguments.first() {
      Some(ast::Argument::StringLiteral(_)) => true,
      Some(ast::Argument::TemplateLiteral(tpl)) => tpl.is_no_substitution_template(),
      _ => false,
    }
}

#[derive(Default)]
struct CandidateValidationInfo {
  saw_declarator: bool,
  ineligible: bool,
  /// Position of the first unconditional top-level `var sym = <non-self-reading-init>` declarator.
  first_unconditional_init_end: Option<u32>,
  /// Whether any read can happen before `first_unconditional_init_end` (including reads inside
  /// nested functions/arrows/static blocks, reads inside the declarator's own initializer, or a
  /// declarator with no initializer).
  may_read_before_init: bool,
}

impl CandidateValidationInfo {
  fn reads_initial_value(&self) -> bool {
    self.may_read_before_init || self.first_unconditional_init_end.is_none()
  }
}

struct CjsParamVarValidator<'a> {
  scoping: &'a Scoping,
  kinds: FxHashMap<SymbolId, CjsParamLoweringKind>,
  info: FxHashMap<SymbolId, CandidateValidationInfo>,
  has_runtime_require: bool,
  has_top_level_return: bool,
  unconditional_top_level: bool,
  deferred_scope_depth: u32,
  with_depth: u32,
  /// Reference IDs inside a `DropOnly` declarator's own initializer or safe `require('...')` /
  /// `typeof require` positions, which do not need a runtime `require` binding.
  safe_require_refs: FxHashSet<ReferenceId>,
}

impl<'a> CjsParamVarValidator<'a> {
  fn new(
    scoping: &'a Scoping,
    candidates: &[(SymbolId, CjsParamLoweringKind)],
    has_runtime_require: bool,
  ) -> Self {
    let mut kinds = FxHashMap::default();
    let mut info = FxHashMap::default();
    let has_direct_eval = scoping.root_scope_flags().contains_direct_eval();
    for &(sym, kind) in candidates {
      kinds.insert(sym, kind);
      info.insert(
        sym,
        CandidateValidationInfo { may_read_before_init: has_direct_eval, ..Default::default() },
      );
    }
    Self {
      scoping,
      kinds,
      info,
      has_runtime_require,
      has_top_level_return: false,
      unconditional_top_level: false,
      deferred_scope_depth: 0,
      with_depth: 0,
      safe_require_refs: FxHashSet::default(),
    }
  }

  fn collect_expr_refs(&mut self, expr: &ast::Expression<'_>, sym: SymbolId) {
    struct RefCollector<'a> {
      scoping: &'a Scoping,
      sym: SymbolId,
      out: &'a mut FxHashSet<ReferenceId>,
    }
    impl<'ast> VisitJs<'ast> for RefCollector<'_> {
      fn visit_identifier_reference(&mut self, ident: &ast::IdentifierReference<'ast>) {
        if let Some(rid) = ident.reference_id.get()
          && self.scoping.get_reference(rid).symbol_id() == Some(self.sym)
        {
          self.out.insert(rid);
        }
      }
    }
    RefCollector { scoping: self.scoping, sym, out: &mut self.safe_require_refs }
      .visit_expression(expr);
  }

  fn expr_reads_symbol(&self, expr: &ast::Expression<'_>, sym: SymbolId) -> bool {
    struct ReadFinder<'a> {
      scoping: &'a Scoping,
      sym: SymbolId,
      found: bool,
    }
    impl<'ast> VisitJs<'ast> for ReadFinder<'_> {
      fn visit_identifier_reference(&mut self, ident: &ast::IdentifierReference<'ast>) {
        if !self.found
          && let Some(rid) = ident.reference_id.get()
        {
          let reference = self.scoping.get_reference(rid);
          if reference.is_read() && reference.symbol_id() == Some(self.sym) {
            self.found = true;
          }
        }
      }
    }
    let mut finder = ReadFinder { scoping: self.scoping, sym, found: false };
    finder.visit_expression(expr);
    finder.found
  }

  fn mark_pattern_ineligible(&mut self, pat: &ast::BindingPattern<'_>) {
    struct PatternScanner<'a, 'b> {
      validator: &'a mut CjsParamVarValidator<'b>,
    }
    impl<'ast> VisitJs<'ast> for PatternScanner<'_, '_> {
      fn visit_binding_identifier(&mut self, ident: &ast::BindingIdentifier<'ast>) {
        if let Some(sym) = ident.symbol_id.get()
          && let Some(entry) = self.validator.info.get_mut(&sym)
        {
          entry.ineligible = true;
        }
      }
    }
    PatternScanner { validator: self }.visit_binding_pattern(pat);
  }

  fn validate_var_decl(&mut self, decl: &ast::VariableDeclaration<'_>, in_for_init: bool) {
    if decl.kind != ast::VariableDeclarationKind::Var || self.deferred_scope_depth > 0 {
      return;
    }
    for declarator in &decl.declarations {
      let ast::BindingPattern::BindingIdentifier(id) = &declarator.id else {
        self.mark_pattern_ineligible(&declarator.id);
        continue;
      };
      let Some(sym) = id.symbol_id.get() else {
        continue;
      };
      let Some(&kind) = self.kinds.get(&sym) else {
        continue;
      };
      let entry = self.info.get_mut(&sym).expect("candidate entry exists");
      entry.saw_declarator = true;
      if in_for_init && decl.declarations.len() > 1 {
        entry.ineligible = true;
        continue;
      }
      match kind {
        CjsParamLoweringKind::DropOnly => {
          if self.with_depth > 0 {
            entry.ineligible = true;
            continue;
          }
          if let Some(init) = &declarator.init {
            if is_self_preserving_require_init(init, sym, self.scoping) {
              self.collect_expr_refs(init, sym);
            } else {
              self.info.get_mut(&sym).expect("candidate entry exists").ineligible = true;
            }
          }
        }
        CjsParamLoweringKind::AssignOrDrop => match &declarator.init {
          None => {
            entry.may_read_before_init = true;
          }
          Some(init) => {
            if self.expr_reads_symbol(init, sym) {
              self.info.get_mut(&sym).expect("candidate entry exists").may_read_before_init = true;
            } else if self.unconditional_top_level && !in_for_init {
              let entry = self.info.get_mut(&sym).expect("candidate entry exists");
              entry.first_unconditional_init_end.get_or_insert(declarator.span.end);
            }
          }
        },
      }
    }
  }
}

impl<'ast> VisitJs<'ast> for CjsParamVarValidator<'_> {
  fn visit_program(&mut self, program: &ast::Program<'ast>) {
    for stmt in &program.body {
      let prev = self.unconditional_top_level;
      self.unconditional_top_level = matches!(stmt, Statement::VariableDeclaration(_));
      self.visit_statement(stmt);
      self.unconditional_top_level = prev;
    }

    if !self.has_runtime_require {
      for (&sym, &kind) in &self.kinds {
        if kind != CjsParamLoweringKind::DropOnly {
          continue;
        }
        let has_bare_read = self
          .scoping
          .get_resolved_reference_ids(sym)
          .iter()
          .any(|rid| !self.safe_require_refs.contains(rid));
        if has_bare_read {
          self.info.get_mut(&sym).expect("candidate entry exists").ineligible = true;
        }
      }
    }
  }

  fn visit_return_statement(&mut self, stmt: &ast::ReturnStatement<'ast>) {
    if self.deferred_scope_depth == 0 {
      self.has_top_level_return = true;
    }
    walk_js::walk_return_statement(self, stmt);
  }

  fn visit_with_statement(&mut self, stmt: &ast::WithStatement<'ast>) {
    let prev_top = self.unconditional_top_level;
    self.with_depth += 1;
    self.unconditional_top_level = false;
    walk_js::walk_with_statement(self, stmt);
    self.with_depth -= 1;
    self.unconditional_top_level = prev_top;
  }

  fn visit_variable_declaration(&mut self, decl: &ast::VariableDeclaration<'ast>) {
    self.validate_var_decl(decl, false);
    let prev = self.unconditional_top_level;
    self.unconditional_top_level = false;
    walk_js::walk_variable_declaration(self, decl);
    self.unconditional_top_level = prev;
  }

  fn visit_for_statement(&mut self, stmt: &ast::ForStatement<'ast>) {
    let prev = self.unconditional_top_level;
    self.unconditional_top_level = false;
    if let Some(ast::ForStatementInit::VariableDeclaration(decl)) = &stmt.init {
      self.validate_var_decl(decl, true);
      for declarator in &decl.declarations {
        self.visit_binding_pattern(&declarator.id);
        if let Some(init) = &declarator.init {
          self.visit_expression(init);
        }
      }
    } else if let Some(init) = &stmt.init {
      self.visit_for_statement_init(init);
    }
    if let Some(test) = &stmt.test {
      self.visit_expression(test);
    }
    if let Some(update) = &stmt.update {
      self.visit_expression(update);
    }
    self.visit_statement(&stmt.body);
    self.unconditional_top_level = prev;
  }

  fn visit_for_in_statement(&mut self, stmt: &ast::ForInStatement<'ast>) {
    let prev = self.unconditional_top_level;
    self.unconditional_top_level = false;
    if self.deferred_scope_depth == 0
      && let ast::ForStatementLeft::VariableDeclaration(decl) = &stmt.left
    {
      for declarator in &decl.declarations {
        self.mark_pattern_ineligible(&declarator.id);
      }
    }
    walk_js::walk_for_in_statement(self, stmt);
    self.unconditional_top_level = prev;
  }

  fn visit_for_of_statement(&mut self, stmt: &ast::ForOfStatement<'ast>) {
    let prev = self.unconditional_top_level;
    self.unconditional_top_level = false;
    if self.deferred_scope_depth == 0
      && let ast::ForStatementLeft::VariableDeclaration(decl) = &stmt.left
    {
      for declarator in &decl.declarations {
        self.mark_pattern_ineligible(&declarator.id);
      }
    }
    walk_js::walk_for_of_statement(self, stmt);
    self.unconditional_top_level = prev;
  }

  fn visit_call_expression(&mut self, call: &ast::CallExpression<'ast>) {
    if !self.has_runtime_require {
      for (&sym, &kind) in &self.kinds {
        if kind == CjsParamLoweringKind::DropOnly && is_static_require_call(call, sym, self.scoping)
        {
          if let ast::Expression::Identifier(id) = call.callee.without_parentheses()
            && let Some(rid) = id.reference_id.get()
          {
            self.safe_require_refs.insert(rid);
          }
        }
      }
    }
    walk_js::walk_call_expression(self, call);
  }

  fn visit_unary_expression(&mut self, unary: &ast::UnaryExpression<'ast>) {
    if !self.has_runtime_require && unary.operator == ast::UnaryOperator::Typeof {
      if let ast::Expression::Identifier(id) = unary.argument.without_parentheses()
        && let Some(rid) = id.reference_id.get()
        && let Some(sym) = self.scoping.get_reference(rid).symbol_id()
        && self.kinds.get(&sym) == Some(&CjsParamLoweringKind::DropOnly)
      {
        self.safe_require_refs.insert(rid);
      }
    }
    walk_js::walk_unary_expression(self, unary);
  }

  fn visit_identifier_reference(&mut self, ident: &ast::IdentifierReference<'ast>) {
    if let Some(rid) = ident.reference_id.get() {
      let reference = self.scoping.get_reference(rid);
      if reference.is_read()
        && let Some(sym) = reference.symbol_id()
        && let Some(entry) = self.info.get_mut(&sym)
        && (self.deferred_scope_depth > 0
          || entry.first_unconditional_init_end.is_none_or(|end| ident.span.start < end))
      {
        entry.may_read_before_init = true;
      }
    }
  }

  fn visit_function(&mut self, func: &ast::Function<'ast>, flags: oxc::semantic::ScopeFlags) {
    let prev_top = self.unconditional_top_level;
    self.deferred_scope_depth += 1;
    self.unconditional_top_level = false;
    walk_js::walk_function(self, func, flags);
    self.deferred_scope_depth -= 1;
    self.unconditional_top_level = prev_top;
  }

  fn visit_arrow_function_expression(&mut self, arrow: &ast::ArrowFunctionExpression<'ast>) {
    let prev_top = self.unconditional_top_level;
    self.deferred_scope_depth += 1;
    self.unconditional_top_level = false;
    walk_js::walk_arrow_function_expression(self, arrow);
    self.deferred_scope_depth -= 1;
    self.unconditional_top_level = prev_top;
  }

  fn visit_static_block(&mut self, block: &ast::StaticBlock<'ast>) {
    let prev_top = self.unconditional_top_level;
    self.deferred_scope_depth += 1;
    self.unconditional_top_level = false;
    walk_js::walk_static_block(self, block);
    self.deferred_scope_depth -= 1;
    self.unconditional_top_level = prev_top;
  }
}

struct CjsParamVarRewriter<'ast> {
  ast_builder: AstBuilder<'ast>,
  eligible: FxHashMap<SymbolId, CjsParamLoweringKind>,
  changed: bool,
}

impl<'ast> GetAstBuilder<'ast> for CjsParamVarRewriter<'ast> {
  type Builder = AstBuilder<'ast>;

  #[inline]
  fn builder(&self) -> &AstBuilder<'ast> {
    &self.ast_builder
  }
}

impl<'ast> GetAllocator<'ast> for CjsParamVarRewriter<'ast> {
  #[inline]
  fn allocator(&self) -> &'ast Allocator {
    self.ast_builder.allocator()
  }
}

impl<'ast> CjsParamVarRewriter<'ast> {
  fn declarator_action(
    &self,
    declarator: &ast::VariableDeclarator<'ast>,
  ) -> Option<CjsParamLoweringKind> {
    let ast::BindingPattern::BindingIdentifier(id) = &declarator.id else {
      return None;
    };
    let sym = id.symbol_id.get()?;
    self.eligible.get(&sym).copied()
  }

  fn rewrite_var_declaration_into(
    &mut self,
    mut decl: oxc::allocator::Box<'ast, ast::VariableDeclaration<'ast>>,
    out: &mut oxc::allocator::Vec<'ast, Statement<'ast>>,
  ) {
    let decl_span = decl.span;
    let mut emitted_any = false;
    let mut pending = oxc::allocator::Vec::new_in(self);
    let flush_pending = |pending: &mut oxc::allocator::Vec<'ast, ast::VariableDeclarator<'ast>>,
                         out: &mut oxc::allocator::Vec<'ast, Statement<'ast>>,
                         emitted_any: &mut bool,
                         builder: &AstBuilder<'ast>| {
      if !pending.is_empty() {
        let decls = std::mem::replace(pending, oxc::allocator::Vec::new_in(builder));
        out.push(Statement::new_variable_declaration(
          decl_span,
          ast::VariableDeclarationKind::Var,
          decls,
          false,
          builder,
        ));
        *emitted_any = true;
      }
    };

    for mut declarator in decl.declarations.take_in(self) {
      match self.declarator_action(&declarator) {
        None => pending.push(declarator),
        Some(CjsParamLoweringKind::DropOnly) => {
          self.changed = true;
        }
        Some(CjsParamLoweringKind::AssignOrDrop) => {
          self.changed = true;
          if let Some(init) = declarator.init.take() {
            flush_pending(&mut pending, out, &mut emitted_any, &self.ast_builder);
            let ast::BindingPattern::BindingIdentifier(id) = declarator.id else {
              unreachable!("validated simple BindingIdentifier");
            };
            // Preserve `decl_span` on the first emitted statement so leading comments attached to
            // `var exports = ...` stay attached.
            let stmt_span = if emitted_any { declarator.span } else { decl_span };
            let assign = ast::Expression::new_assignment_expression(
              declarator.span,
              ast::AssignmentOperator::Assign,
              ast::AssignmentTarget::new_assignment_target_identifier(
                id.span,
                id.name.as_str(),
                self,
              ),
              init,
              self,
            );
            out.push(Statement::new_expression_statement(stmt_span, assign, self));
            emitted_any = true;
          }
        }
      }
    }
    flush_pending(&mut pending, out, &mut emitted_any, &self.ast_builder);
  }

  fn rewrite_statement_list(&mut self, stmts: &mut oxc::allocator::Vec<'ast, Statement<'ast>>) {
    let needs_rewrite = stmts.iter().any(|stmt| {
      matches!(
        stmt,
        Statement::VariableDeclaration(decl)
          if decl.kind == ast::VariableDeclarationKind::Var
            && decl.declarations.iter().any(|d| self.declarator_action(d).is_some())
      )
    });
    if !needs_rewrite {
      for stmt in stmts.iter_mut() {
        self.visit_statement(stmt);
      }
      return;
    }

    let original = stmts.take_in(self);
    stmts.reserve(original.len());
    for mut stmt in original {
      let is_target_var = matches!(
        &stmt,
        Statement::VariableDeclaration(decl)
          if decl.kind == ast::VariableDeclarationKind::Var
            && decl.declarations.iter().any(|d| self.declarator_action(d).is_some())
      );
      if is_target_var {
        let Statement::VariableDeclaration(decl) = stmt else { unreachable!() };
        self.rewrite_var_declaration_into(decl, stmts);
      } else {
        self.visit_statement(&mut stmt);
        stmts.push(stmt);
      }
    }
  }
}

impl<'ast> VisitJsMut<'ast> for CjsParamVarRewriter<'ast> {
  fn visit_program(&mut self, program: &mut ast::Program<'ast>) {
    self.rewrite_statement_list(&mut program.body);
  }

  fn visit_block_statement(&mut self, block: &mut ast::BlockStatement<'ast>) {
    self.rewrite_statement_list(&mut block.body);
  }

  fn visit_switch_case(&mut self, case: &mut ast::SwitchCase<'ast>) {
    self.rewrite_statement_list(&mut case.consequent);
  }

  fn visit_for_statement(&mut self, stmt: &mut ast::ForStatement<'ast>) {
    if let Some(ast::ForStatementInit::VariableDeclaration(decl)) = &mut stmt.init
      && decl.kind == ast::VariableDeclarationKind::Var
      && decl.declarations.len() == 1
      && let Some(action) = self.declarator_action(&decl.declarations[0])
    {
      self.changed = true;
      match action {
        CjsParamLoweringKind::DropOnly => {
          stmt.init = None;
        }
        CjsParamLoweringKind::AssignOrDrop => {
          let Some(ast::ForStatementInit::VariableDeclaration(mut decl)) = stmt.init.take() else {
            unreachable!();
          };
          let mut declarator = decl.declarations.pop().expect("single declarator");
          stmt.init = declarator.init.take().map(|init| {
            let ast::BindingPattern::BindingIdentifier(id) = declarator.id else {
              unreachable!("validated simple BindingIdentifier");
            };
            ast::ForStatementInit::from(ast::Expression::new_assignment_expression(
              declarator.span,
              ast::AssignmentOperator::Assign,
              ast::AssignmentTarget::new_assignment_target_identifier(
                id.span,
                id.name.as_str(),
                self,
              ),
              init,
              self,
            ))
          });
        }
      }
    }
    self.visit_statement(&mut stmt.body);
  }

  fn visit_statement(&mut self, stmt: &mut Statement<'ast>) {
    let is_target_var = matches!(
      &*stmt,
      Statement::VariableDeclaration(decl)
        if decl.kind == ast::VariableDeclarationKind::Var
          && decl.declarations.iter().any(|d| self.declarator_action(d).is_some())
    );
    if is_target_var {
      let span = stmt.span();
      let Statement::VariableDeclaration(decl) = stmt.take_in(self) else { unreachable!() };
      let mut out = oxc::allocator::Vec::new_in(self);
      self.rewrite_var_declaration_into(decl, &mut out);
      *stmt = match out.len() {
        0 => Statement::new_empty_statement(span, self),
        1 => out.pop().expect("single statement"),
        _ => Statement::new_block_statement(span, out, self),
      };
      return;
    }
    walk_js_mut::walk_statement(self, stmt);
  }

  fn visit_function(&mut self, _: &mut ast::Function<'ast>, _: oxc::semantic::ScopeFlags) {}
  fn visit_arrow_function_expression(&mut self, _: &mut ast::ArrowFunctionExpression<'ast>) {}
  fn visit_static_block(&mut self, _: &mut ast::StaticBlock<'ast>) {}
}

#[cfg(test)]
mod tests {
  use oxc::ast_visit::VisitJsMut;
  use oxc::span::SourceType;
  use rolldown_common::ModuleDefFormat;
  use rolldown_ecmascript::{
    EcmaCompiler, ToSourceString, WithMutFields, semantic_builder_for_transform,
  };
  use rustc_hash::FxHashSet;

  use super::{PreProcessor, lower_cjs_wrapper_param_var_declarations};

  #[test]
  fn invalidates_scoping_only_when_the_ast_changes() {
    let drop_labels = FxHashSet::from_iter(["DEBUG".to_string()]);
    for (source, expected) in [
      ("import x from 'a'; export const y = x;", false),
      ("import defer * as ns from 'a'; import.defer('b');", false),
      ("KEEP: foo();", false),
      ("foo(); import 'a';", true),
      ("DEBUG: foo();", true),
      ("require(cond ? 'a' : 'b');", true),
      ("import(cond ? 'a' : 'b');", true),
    ] {
      let mut ast = EcmaCompiler::parse("test.js", source, SourceType::mjs()).unwrap();
      // SAFETY: PreProcessor builds new nodes in the program's arena.
      unsafe { ast.program_cell_mut() }.with_mut(|WithMutFields { program, allocator, .. }| {
        let mut pre_processor = PreProcessor::new(allocator, program, Some(&drop_labels), false);
        pre_processor.visit_program(program);
        assert_eq!(pre_processor.invalidated_scoping(), expected, "{source}");
      });
    }
  }

  #[test]
  fn lowers_cjs_wrapper_param_var_declarations_safely() {
    let cases = [
      // Basic CJS patterns
      (
        ModuleDefFormat::Cjs,
        true,
        "var exports = exports || {}; exports.a = 1;",
        true,
        "exports = exports || {};\nexports.a = 1;\n",
      ),
      (
        ModuleDefFormat::Cjs,
        true,
        "var module = module || {}; module.exports = 1;",
        true,
        "module = module || {};\nmodule.exports = 1;\n",
      ),
      (
        ModuleDefFormat::Cjs,
        true,
        "var require = require || null; require('./a');",
        true,
        "require(\"./a\");\n",
      ),
      (
        ModuleDefFormat::Cjs,
        true,
        "var require = typeof require === 'function' ? require : null; require('./a');",
        true,
        "require(\"./a\");\n",
      ),
      (
        ModuleDefFormat::Cjs,
        true,
        "var require = require; require('./a');",
        true,
        "require(\"./a\");\n",
      ),
      // Multi-declarator preserves exact evaluation order
      (
        ModuleDefFormat::Cjs,
        true,
        "var a = 1, exports = exports || {}, b = 2;",
        true,
        "var a = 1;\nexports = exports || {};\nvar b = 2;\n",
      ),
      // Single-statement slot wraps multi-statement expansion in a block
      (
        ModuleDefFormat::Cjs,
        true,
        "if (cond) var a = 1, exports = exports || {};",
        true,
        "if (cond) {\n\tvar a = 1;\n\texports = exports || {};\n}\n",
      ),
      // Conditional branch & deferred function reads in unknown-format `.js` are lowered
      (
        ModuleDefFormat::Unknown,
        true,
        "if (typeof window !== 'undefined') { var exports = {}; } exports.a = 1;",
        true,
        "if (typeof window !== \"undefined\") {\n\texports = {};\n}\nexports.a = 1;\n",
      ),
      (
        ModuleDefFormat::Unknown,
        true,
        "function init() { exports.a = 1; } init(); var exports = {};",
        true,
        "function init() {\n\texports.a = 1;\n}\ninit();\nexports = {};\n",
      ),
      // Unconditional top-level overwrite without reading initial parameter stays untouched (keeps DCE)
      (
        ModuleDefFormat::Cjs,
        true,
        "var exports = { local: true }; exports.x = 1;",
        false,
        "var exports = { local: true };\nexports.x = 1;\n",
      ),
      (
        ModuleDefFormat::Unknown,
        true,
        "var exports = 1; console.log(exports);",
        false,
        "var exports = 1;\nconsole.log(exports);\n",
      ),
      // Unknown-format `.js` with no CJS signals must NOT drop `var require = ...`
      (
        ModuleDefFormat::Unknown,
        true,
        "var require = require || createLoader(); require('mod');",
        false,
        "var require = require || createLoader();\nrequire(\"mod\");\n",
      ),
      // Without runtime require (e.g. IIFE), static require calls & typeof are safe, bare `if (require)` is not
      (
        ModuleDefFormat::Cjs,
        false,
        "var require = require || null; if (typeof require === 'function') require('./a');",
        true,
        "if (typeof require === \"function\") require(\"./a\");\n",
      ),
      (
        ModuleDefFormat::Cjs,
        false,
        "var require = require || null; if (require) require('./a');",
        false,
        "var require = require || null;\nif (require) require(\"./a\");\n",
      ),
      // All ESM declaration forms (including `export const` and `export { a } from`) are untouched
      (
        ModuleDefFormat::EsmMjs,
        true,
        "var exports = exports || {};",
        false,
        "var exports = exports || {};\n",
      ),
      (
        ModuleDefFormat::Unknown,
        true,
        "export const a = 1; var exports = exports || {};",
        false,
        "export const a = 1;\nvar exports = exports || {};\n",
      ),
      (
        ModuleDefFormat::Unknown,
        true,
        "export { a } from './a'; var exports = exports || {};",
        false,
        "export { a } from \"./a\";\nvar exports = exports || {};\n",
      ),
      (
        ModuleDefFormat::Unknown,
        true,
        "import x from './x'; var exports = exports || {};",
        false,
        "import x from \"./x\";\nvar exports = exports || {};\n",
      ),
      // Function declarations, local require overrides, `with`, destructuring, and catch-var are untouched
      (
        ModuleDefFormat::Cjs,
        true,
        "function exports() {} var exports;",
        false,
        "function exports() {}\nvar exports;\n",
      ),
      (
        ModuleDefFormat::Cjs,
        true,
        "var require = () => 'local'; require('./a');",
        false,
        "var require = () => \"local\";\nrequire(\"./a\");\n",
      ),
      (
        ModuleDefFormat::Cjs,
        true,
        "var require = require || null; require = custom;",
        false,
        "var require = require || null;\nrequire = custom;\n",
      ),
      (
        ModuleDefFormat::Cjs,
        true,
        "with (obj) { var require = require || null; }",
        false,
        "with(obj) {\n\tvar require = require || null;\n}\n",
      ),
      (
        ModuleDefFormat::Cjs,
        true,
        "try {} catch (exports) { var exports = 1; }",
        false,
        "try {} catch (exports) {\n\tvar exports = 1;\n}\n",
      ),
      (
        ModuleDefFormat::Cjs,
        true,
        "var exports = exports || {}; var { exports } = obj;",
        false,
        "var exports = exports || {};\nvar { exports } = obj;\n",
      ),
      // Nested function-scoped `var exports` is untouched
      (
        ModuleDefFormat::Cjs,
        true,
        "var exports = exports || {}; function f() { var exports = {}; return exports; }",
        true,
        "exports = exports || {};\nfunction f() {\n\tvar exports = {};\n\treturn exports;\n}\n",
      ),
    ];

    for (format, has_runtime_require, source, expected_changed, expected_output) in cases {
      let source_type = match format {
        ModuleDefFormat::Cjs | ModuleDefFormat::Cts => SourceType::cjs(),
        _ => SourceType::mjs(),
      };
      let mut ast = EcmaCompiler::parse("test.js", source, source_type).unwrap();
      // SAFETY: `lower_cjs_wrapper_param_var_declarations` builds nodes in the program's arena.
      let changed = unsafe { ast.program_cell_mut() }.with_mut(
        |WithMutFields { program, allocator, .. }| {
          let scoping = semantic_builder_for_transform().build(program).semantic.into_scoping();
          lower_cjs_wrapper_param_var_declarations(
            allocator,
            program,
            &scoping,
            format,
            has_runtime_require,
          )
        },
      );
      assert_eq!(changed, expected_changed, "{source}");
      assert_eq!(ast.program().to_source_string(), expected_output, "{source}");
    }
  }
}
