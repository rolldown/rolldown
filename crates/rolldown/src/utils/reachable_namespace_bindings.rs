use std::{borrow::Cow, cell::Cell};

use oxc::{
  allocator::Allocator,
  ast::{
    ast::{self, Expression, Statement},
    builder::DummyAstBuilder,
  },
  ast_visit::{VisitJs, walk_js},
  semantic::{IsGlobalReference, ReferenceId, ScopeFlags, ScopeId, Scoping, SymbolId},
};
use oxc_ecmascript::constant_evaluation::{ConstantEvaluation, ConstantValue as OxcConstantValue};
use oxc_str::Ident;
use rolldown_common::{ConstExportMeta, ConstantValue};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::ast_scanner::const_eval::{
  ConstEvalCtx, contains_object_literal, try_extract_const_literal,
};

/// Reachable body reads and lexically unshadowed direct `eval` visibility for a module's
/// candidate root bindings (typically its `import` bindings).
#[derive(Default)]
pub struct ModuleReachableExposure {
  /// Root-level candidate `SymbolId`s with at least one reachable reference in the module body
  /// (excluding `import` / `export { ... }` / `export *` declarations).
  pub reachable_reads: FxHashSet<SymbolId>,
  /// Specific `ReferenceId`s of reachable references to candidate read symbols, allowing callers
  /// with per-reference `MemberExprRef`s to distinguish live vs dead reads of the same root
  /// import binding (for example, `if (false) barrel.depNs; return barrel.d;`).
  pub reachable_references: FxHashSet<ReferenceId>,
  /// Root-level candidate `eval` `SymbolId`s that are lexically visible (not shadowed) at least
  /// one reachable direct `eval(...)` call whose first argument can supply code.
  pub reachable_eval_visible: FxHashSet<SymbolId>,
}

/// Analyze which `candidate_read_symbols` are reachably read and which `candidate_eval_symbols`
/// are lexically visible at a reachable, code-executing direct `eval(...)` site in `program`.
///
/// Ignores statically unreachable branches (`if (false)`, `false && ...`, `false ? ... : ...`,
/// `while (false)`, `for (; false; )`, loop updates/tests unreachable after abrupt loop-body
/// completion, bypassed optional-chaining steps on statically nullish bases, expressions/statements
/// after guaranteed runtime throws in exact ECMA-262 evaluation order, `catch` handlers of proven
/// non-throwing `try` blocks, nonmatching constant `switch` cases, statements after unconditional
/// control-flow exits including labeled `return`/`throw` while preserving hoisted
/// `FunctionDeclaration`s) and unexported, unreferenced pure local declarations (`function`, pure
/// `class`, pure function/arrow/class/namespace-alias declarators) both at top level and inside
/// nested scopes.
pub fn analyze_module_reachable_exposure<'a, 'c, 'ast>(
  allocator: &'ast Allocator,
  program: &'a ast::Program<'ast>,
  scoping: &'a Scoping,
  candidate_read_symbols: &'a FxHashSet<SymbolId>,
  candidate_eval_symbols: &'a FxHashSet<SymbolId>,
  override_constant_value: Option<&'c dyn Fn(ReferenceId) -> Option<&'c ConstantValue>>,
) -> ModuleReachableExposure {
  if candidate_read_symbols.is_empty() && candidate_eval_symbols.is_empty() {
    return ModuleReachableExposure::default();
  }

  let mut exported_root_symbols = FxHashSet::default();
  let mut namespace_import_symbols = FxHashSet::default();
  let mut local_constants: FxHashMap<SymbolId, ConstExportMeta> = FxHashMap::default();
  for stmt in &program.body {
    match stmt {
      Statement::ImportDeclaration(decl) => {
        if let Some(specifiers) = &decl.specifiers {
          for spec in specifiers {
            if let ast::ImportDeclarationSpecifier::ImportNamespaceSpecifier(ns) = spec
              && let Some(sym) = ns.local.symbol_id.get()
            {
              namespace_import_symbols.insert(sym);
            }
          }
        }
      }
      Statement::ExportNamedDeclaration(decl) => {
        for specifier in &decl.specifiers {
          if let Some(sym) = scoping.get_root_binding(specifier.local.name().into()) {
            exported_root_symbols.insert(sym);
          }
        }
      }
      Statement::VariableDeclaration(var_decl)
        if var_decl.kind == ast::VariableDeclarationKind::Const =>
      {
        collect_const_literals(
          allocator,
          scoping,
          var_decl,
          &mut local_constants,
          override_constant_value,
        );
      }
      Statement::ExportDeclaration(export_decl) => {
        if let ast::Declaration::VariableDeclaration(var_decl) = &export_decl.declaration
          && var_decl.kind == ast::VariableDeclarationKind::Const
        {
          collect_const_literals(
            allocator,
            scoping,
            var_decl,
            &mut local_constants,
            override_constant_value,
          );
        }
      }
      _ => {}
    }
  }

  let visible_eval_candidates_by_name: FxHashMap<&str, SymbolId> =
    candidate_eval_symbols.iter().map(|&sym| (scoping.symbol_name(sym), sym)).collect();

  let mut analyzer = ReachableExposureAnalyzer {
    allocator,
    scoping,
    candidate_read_symbols,
    visible_eval_candidates_by_name,
    visible_deferred_by_name: FxHashMap::default(),
    shadow_frames: Vec::new(),
    exported_root_symbols,
    namespace_import_symbols,
    local_constants,
    override_constant_value,
    scope_stack: vec![Some(scoping.root_scope_id())],
    activated_symbols: FxHashSet::default(),
    deferred_sym_scope: FxHashMap::default(),
    pending_activations_by_scope: FxHashMap::default(),
    result: ModuleReachableExposure::default(),
  };

  analyzer.visit_statement_list(&program.body, true);
  analyzer.result
}

fn collect_const_literals<'a, 'ast>(
  allocator: &'ast Allocator,
  scoping: &Scoping,
  var_decl: &ast::VariableDeclaration<'ast>,
  local_constants: &mut FxHashMap<SymbolId, ConstExportMeta>,
  override_constant_value: Option<&'a dyn Fn(ReferenceId) -> Option<&'a ConstantValue>>,
) {
  for declarator in &var_decl.declarations {
    let ast::BindingPattern::BindingIdentifier(ident) = &declarator.id else {
      continue;
    };
    let Some(init) = &declarator.init else {
      continue;
    };
    let Some(sym) = ident.symbol_id.get() else {
      continue;
    };
    let value = {
      let get_constant = |ref_id: ReferenceId| -> Option<&ConstantValue> {
        if let Some(s) = scoping.get_reference(ref_id).symbol_id()
          && let Some(meta) = local_constants.get(&s)
        {
          return Some(&meta.value);
        }
        override_constant_value.and_then(|f| f(ref_id))
      };
      let eval_ctx = ConstEvalCtx {
        ast: DummyAstBuilder::new(allocator),
        scope: scoping,
        constant_map: local_constants,
        overrode_get_constant_value_from_reference_id: Some(&get_constant),
      };
      try_extract_const_literal(&eval_ctx, init)
    };
    if let Some(value) = value {
      local_constants.insert(sym, ConstExportMeta::new(value, false));
    }
  }
}

#[derive(Default)]
struct ScopeShadowFrame<'a> {
  /// Root candidate eval bindings hidden when entering this scope (restored on exit if still
  /// unexposed).
  eval_candidates: SmallVec<[(&'a str, SymbolId); 2]>,
  /// Currently-deferred outer bindings hidden when entering this scope (restored on exit if still
  /// deferred).
  deferred_symbols: SmallVec<[(&'a str, SymbolId); 2]>,
}

enum DeferredDecl<'b, 'ast> {
  Function(&'b ast::Function<'ast>),
  Class(&'b ast::Class<'ast>),
  Expr(&'b ast::Expression<'ast>),
}

/// Outcome of visiting an expression in exact ECMA-262 evaluation order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExprOutcome {
  /// May complete normally with an unknown value.
  Normal,
  /// Completes normally with `null` or `undefined`.
  Nullish,
  /// Completes normally with a guaranteed non-callable non-nullish value (primitive, object/array/
  /// regexp literal, or module namespace object).
  NonCallable,
  /// Guaranteed to throw before producing a value (all pre-throw effects already visited).
  Throws,
}

impl ExprOutcome {
  fn join(self, other: Self) -> Self {
    if self == other { self } else { Self::Normal }
  }
}

/// Known value flowing into a destructuring assignment target or binding pattern.
#[derive(Clone, Copy)]
enum KnownInput<'b, 'ast> {
  /// Value is unknown or may be `undefined`.
  Unknown,
  /// Value is provably defined (`!== undefined`), with no further literal structure.
  Defined,
  /// Value comes from a fresh, unescaped expression `expr` (already visited when RHS ran).
  Expr(&'b Expression<'ast>),
}

/// Outcome of visiting an element inside an optional `ChainExpression`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChainOutcome {
  /// Completed normally with an `ExprOutcome` (`Normal`, `Nullish`, or `NonCallable`).
  Value(ExprOutcome),
  /// Short-circuited to `undefined` on a nullish `?.` base: bypass remaining steps in this chain,
  /// and evaluate the whole `ChainExpression` to `ExprOutcome::Nullish`.
  ShortCircuited,
  /// Guaranteed to throw (all pre-throw effects already visited): bypass remaining steps in this
  /// chain and propagate `ExprOutcome::Throws` out of the `ChainExpression`.
  Throws,
}

/// Control-flow completion summary for a statement or statement list.
struct FlowOutcome<'ast> {
  /// Whether control can fall through normally to the following statement.
  falls_through: bool,
  /// Whether an unlabeled `break` can exit an enclosing loop or `switch`.
  breaks_unlabeled: bool,
  /// Whether an unlabeled `continue` can re-enter the nearest enclosing loop's update/test.
  continues_unlabeled: bool,
  /// Target label names of any `break <label>` exiting this statement.
  breaks_labels: SmallVec<[Ident<'ast>; 1]>,
  /// Target label names of any `continue <label>` targeting an enclosing labeled loop.
  continues_labels: SmallVec<[Ident<'ast>; 1]>,
}

impl<'ast> FlowOutcome<'ast> {
  fn normal() -> Self {
    Self {
      falls_through: true,
      breaks_unlabeled: false,
      continues_unlabeled: false,
      breaks_labels: SmallVec::new(),
      continues_labels: SmallVec::new(),
    }
  }

  fn abrupt() -> Self {
    Self {
      falls_through: false,
      breaks_unlabeled: false,
      continues_unlabeled: false,
      breaks_labels: SmallVec::new(),
      continues_labels: SmallVec::new(),
    }
  }

  fn merge_labels(dst: &mut SmallVec<[Ident<'ast>; 1]>, labels: SmallVec<[Ident<'ast>; 1]>) {
    for label in labels {
      if !dst.contains(&label) {
        dst.push(label);
      }
    }
  }

  fn merge_abrupt_exits(&mut self, other: Self) {
    self.breaks_unlabeled |= other.breaks_unlabeled;
    self.continues_unlabeled |= other.continues_unlabeled;
    Self::merge_labels(&mut self.breaks_labels, other.breaks_labels);
    Self::merge_labels(&mut self.continues_labels, other.continues_labels);
  }

  fn join(mut self, other: Self) -> Self {
    self.falls_through |= other.falls_through;
    self.merge_abrupt_exits(other);
    self
  }

  /// Consume unlabeled `continue` and any `continue <label>` targeting `loop_labels`, returning
  /// whether the loop body can reach the loop's update/test expression.
  fn consume_loop_continues(&mut self, loop_labels: &[Ident<'ast>]) -> bool {
    let mut continues_this_loop = self.continues_unlabeled;
    self.continues_unlabeled = false;
    if !loop_labels.is_empty() && !self.continues_labels.is_empty() {
      let before = self.continues_labels.len();
      self.continues_labels.retain(|lbl| !loop_labels.contains(lbl));
      if self.continues_labels.len() != before {
        continues_this_loop = true;
      }
    }
    self.falls_through || continues_this_loop
  }
}

struct ReachableExposureAnalyzer<'a, 'c, 'ast> {
  allocator: &'ast Allocator,
  scoping: &'a Scoping,
  candidate_read_symbols: &'a FxHashSet<SymbolId>,
  /// Root candidate eval symbols not yet exposed and not shadowed in the current lexical scope,
  /// keyed by identifier name. Maintained incrementally on scope enter/leave so `eval(...)`
  /// drains visible symbols in O(|visible|) and skips shadowed ones in O(1).
  visible_eval_candidates_by_name: FxHashMap<&'a str, SymbolId>,
  /// Currently-deferred symbols not yet activated and not shadowed in the current lexical scope,
  /// keyed by identifier name. Maintained incrementally on scope enter/leave so `eval(...)`
  /// drains visible deferred helpers in O(|visible|) and skips shadowed ones in O(1).
  visible_deferred_by_name: FxHashMap<&'a str, SymbolId>,
  /// Per-scope undo frames recording outer symbols hidden upon entering each scope or parameter
  /// list so leaving restores visibility in O(|hidden|).
  shadow_frames: Vec<ScopeShadowFrame<'a>>,
  exported_root_symbols: FxHashSet<SymbolId>,
  /// Root `SymbolId`s bound by `import * as ns` (always objects, never strings).
  namespace_import_symbols: FxHashSet<SymbolId>,
  local_constants: FxHashMap<SymbolId, ConstExportMeta>,
  override_constant_value: Option<&'c dyn Fn(ReferenceId) -> Option<&'c ConstantValue>>,
  scope_stack: Vec<Option<ScopeId>>,
  activated_symbols: FxHashSet<SymbolId>,
  /// Maps each currently deferred symbol to the `ScopeId` whose stack frame owns its AST nodes.
  deferred_sym_scope: FxHashMap<SymbolId, ScopeId>,
  /// Activated deferred symbols waiting to be drained by their owning `visit_statement_list` frame.
  pending_activations_by_scope: FxHashMap<ScopeId, Vec<SymbolId>>,
  result: ModuleReachableExposure,
}

impl<'ast> ReachableExposureAnalyzer<'_, '_, 'ast> {
  fn current_scope_id(&self) -> ScopeId {
    self.scope_stack.iter().rev().find_map(|id| *id).unwrap_or_else(|| self.scoping.root_scope_id())
  }

  fn const_truthiness(&self, expr: &Expression<'ast>) -> Option<bool> {
    if contains_object_literal(expr) {
      return None;
    }
    let get_constant = |ref_id: ReferenceId| -> Option<&ConstantValue> {
      if let Some(sym) = self.scoping.get_reference(ref_id).symbol_id()
        && let Some(meta) = self.local_constants.get(&sym)
      {
        return Some(&meta.value);
      }
      self.override_constant_value.and_then(|f| f(ref_id))
    };
    let eval_ctx = ConstEvalCtx {
      ast: DummyAstBuilder::new(self.allocator),
      scope: self.scoping,
      constant_map: &self.local_constants,
      overrode_get_constant_value_from_reference_id: Some(&get_constant),
    };
    expr.evaluate_value_to_boolean(&eval_ctx)
  }

  fn eval_constant_value(&self, expr: &Expression<'ast>) -> Option<ConstantValue> {
    if contains_object_literal(expr) {
      return None;
    }
    let get_constant = |ref_id: ReferenceId| -> Option<&ConstantValue> {
      if let Some(sym) = self.scoping.get_reference(ref_id).symbol_id()
        && let Some(meta) = self.local_constants.get(&sym)
      {
        return Some(&meta.value);
      }
      self.override_constant_value.and_then(|f| f(ref_id))
    };
    let eval_ctx = ConstEvalCtx {
      ast: DummyAstBuilder::new(self.allocator),
      scope: self.scoping,
      constant_map: &self.local_constants,
      overrode_get_constant_value_from_reference_id: Some(&get_constant),
    };
    try_extract_const_literal(&eval_ctx, expr)
  }

  fn logical_executes_rhs(&self, expr: &ast::LogicalExpression<'ast>) -> Option<bool> {
    if contains_object_literal(&expr.left) {
      return None;
    }
    match expr.operator {
      ast::LogicalOperator::And => self.const_truthiness(&expr.left),
      ast::LogicalOperator::Or => self.const_truthiness(&expr.left).map(|v| !v),
      ast::LogicalOperator::Coalesce => {
        let get_constant = |ref_id: ReferenceId| -> Option<&ConstantValue> {
          if let Some(sym) = self.scoping.get_reference(ref_id).symbol_id()
            && let Some(meta) = self.local_constants.get(&sym)
          {
            return Some(&meta.value);
          }
          self.override_constant_value.and_then(|f| f(ref_id))
        };
        let eval_ctx = ConstEvalCtx {
          ast: DummyAstBuilder::new(self.allocator),
          scope: self.scoping,
          constant_map: &self.local_constants,
          overrode_get_constant_value_from_reference_id: Some(&get_constant),
        };
        expr
          .left
          .evaluate_value(&eval_ctx)
          .map(|v| matches!(v, OxcConstantValue::Null | OxcConstantValue::Undefined))
      }
    }
  }

  /// Returns whether `eval(...)`'s argument list can pass a string primitive as its first
  /// argument. Per ECMA-262 `PerformEval`, non-string values (including missing arguments,
  /// numbers, booleans, null, undefined, objects, arrays, regexps, and functions) are returned
  /// unchanged without evaluating any code.
  fn can_eval_args_supply_code(&self, args: &[ast::Argument<'ast>]) -> bool {
    let Some(first) = args.first() else {
      return false;
    };
    let Some(expr) = first.as_expression() else {
      // Spread argument (`eval(...args)`): first element could be a string.
      return true;
    };
    self.expr_can_be_string(expr)
  }

  fn expr_can_be_string(&self, expr: &Expression<'ast>) -> bool {
    match expr.without_parentheses() {
      Expression::NumericLiteral(_)
      | Expression::BooleanLiteral(_)
      | Expression::NullLiteral(_)
      | Expression::BigIntLiteral(_)
      | Expression::RegExpLiteral(_)
      | Expression::ObjectExpression(_)
      | Expression::ArrayExpression(_)
      | Expression::FunctionExpression(_)
      | Expression::ArrowFunctionExpression(_)
      | Expression::ClassExpression(_)
      | Expression::UpdateExpression(_) => false,
      Expression::StringLiteral(_) | Expression::TemplateLiteral(_) => true,
      Expression::UnaryExpression(unary) => matches!(unary.operator, ast::UnaryOperator::Typeof),
      Expression::BinaryExpression(bin) => {
        if bin.operator != ast::BinaryOperator::Addition {
          return false;
        }
        !self.eval_constant_value(expr).is_some_and(|v| !matches!(v, ConstantValue::String(_)))
      }
      Expression::SequenceExpression(seq) => {
        seq.expressions.last().is_some_and(|last| self.expr_can_be_string(last))
      }
      Expression::ConditionalExpression(cond) => match self.const_truthiness(&cond.test) {
        Some(true) => self.expr_can_be_string(&cond.consequent),
        Some(false) => self.expr_can_be_string(&cond.alternate),
        None => {
          self.expr_can_be_string(&cond.consequent) || self.expr_can_be_string(&cond.alternate)
        }
      },
      Expression::Identifier(ident) => {
        if let Some(ref_id) = ident.reference_id.get()
          && let Some(sym) = self.scoping.get_reference(ref_id).symbol_id()
          && self.namespace_import_symbols.contains(&sym)
        {
          return false;
        }
        !self.eval_constant_value(expr).is_some_and(|v| !matches!(v, ConstantValue::String(_)))
      }
      _ => !self.eval_constant_value(expr).is_some_and(|v| !matches!(v, ConstantValue::String(_))),
    }
  }

  fn push_shadow_frame_for_scope(&mut self, scope_id: Option<ScopeId>) {
    let mut frame = ScopeShadowFrame::default();
    if let Some(sid) = scope_id
      && (!self.visible_eval_candidates_by_name.is_empty()
        || !self.visible_deferred_by_name.is_empty())
    {
      let bindings = self.scoping.get_bindings(sid);
      if !bindings.is_empty() {
        let visible_eval_len = self.visible_eval_candidates_by_name.len();
        if visible_eval_len > 0 {
          if bindings.len() <= visible_eval_len {
            for name in bindings.keys() {
              if let Some((k, sym)) =
                self.visible_eval_candidates_by_name.remove_entry(name.as_str())
              {
                frame.eval_candidates.push((k, sym));
              }
            }
          } else {
            let scoping = self.scoping;
            self.visible_eval_candidates_by_name.retain(|&name, &mut sym| {
              if scoping.get_binding(sid, name.into()).is_some() {
                frame.eval_candidates.push((name, sym));
                false
              } else {
                true
              }
            });
          }
        }
        let visible_def_len = self.visible_deferred_by_name.len();
        if visible_def_len > 0 {
          if bindings.len() <= visible_def_len {
            for name in bindings.keys() {
              if let Some((k, sym)) = self.visible_deferred_by_name.remove_entry(name.as_str()) {
                frame.deferred_symbols.push((k, sym));
              }
            }
          } else {
            let scoping = self.scoping;
            self.visible_deferred_by_name.retain(|&name, &mut sym| {
              if scoping.get_binding(sid, name.into()).is_some() {
                frame.deferred_symbols.push((name, sym));
                false
              } else {
                true
              }
            });
          }
        }
      }
    }
    self.shadow_frames.push(frame);
  }

  fn push_shadow_frame_for_symbols(&mut self, symbols: &[SymbolId]) {
    let mut frame = ScopeShadowFrame::default();
    if !symbols.is_empty()
      && (!self.visible_eval_candidates_by_name.is_empty()
        || !self.visible_deferred_by_name.is_empty())
    {
      for &sym in symbols {
        let name = self.scoping.symbol_name(sym);
        if let Some((k, hidden)) = self.visible_eval_candidates_by_name.remove_entry(name) {
          frame.eval_candidates.push((k, hidden));
        }
        if let Some((k, hidden)) = self.visible_deferred_by_name.remove_entry(name) {
          frame.deferred_symbols.push((k, hidden));
        }
      }
    }
    self.shadow_frames.push(frame);
  }

  fn pop_shadow_frame(&mut self) {
    if let Some(frame) = self.shadow_frames.pop() {
      for (name, sym) in frame.eval_candidates {
        if !self.result.reachable_eval_visible.contains(&sym) {
          self.visible_eval_candidates_by_name.insert(name, sym);
        }
      }
      for (name, sym) in frame.deferred_symbols {
        if self.deferred_sym_scope.contains_key(&sym) {
          self.visible_deferred_by_name.insert(name, sym);
        }
      }
    }
  }

  fn activate_symbol(&mut self, sym: SymbolId) {
    if self.activated_symbols.insert(sym)
      && let Some(owner_scope) = self.deferred_sym_scope.remove(&sym)
    {
      let name = self.scoping.symbol_name(sym);
      if self.visible_deferred_by_name.get(name) == Some(&sym) {
        self.visible_deferred_by_name.remove(name);
      }
      self.pending_activations_by_scope.entry(owner_scope).or_default().push(sym);
    }
  }

  fn record_reachable_eval(&mut self) {
    if !self.visible_eval_candidates_by_name.is_empty() {
      for (_, sym) in self.visible_eval_candidates_by_name.drain() {
        self.result.reachable_eval_visible.insert(sym);
      }
    }
    if !self.visible_deferred_by_name.is_empty() {
      let to_activate: SmallVec<[SymbolId; 4]> =
        self.visible_deferred_by_name.drain().map(|(_, sym)| sym).collect();
      for sym in to_activate {
        self.activate_symbol(sym);
      }
    }
  }

  fn register_deferred<'b>(
    &mut self,
    scope: ScopeId,
    sym: SymbolId,
    decl: DeferredDecl<'b, 'ast>,
    local_deferred: &mut FxHashMap<SymbolId, SmallVec<[DeferredDecl<'b, 'ast>; 1]>>,
  ) {
    let first_for_sym = !local_deferred.contains_key(&sym);
    local_deferred.entry(sym).or_default().push(decl);
    if self.activated_symbols.contains(&sym) {
      if first_for_sym {
        self.pending_activations_by_scope.entry(scope).or_default().push(sym);
      }
    } else if first_for_sym {
      self.deferred_sym_scope.insert(sym, scope);
      let name = self.scoping.symbol_name(sym);
      self.visible_deferred_by_name.insert(name, sym);
    }
  }

  fn drain_local_deferred<'b>(
    &mut self,
    scope: ScopeId,
    local_deferred: &mut FxHashMap<SymbolId, SmallVec<[DeferredDecl<'b, 'ast>; 1]>>,
  ) {
    while let Some(sym) = self.pending_activations_by_scope.get_mut(&scope).and_then(Vec::pop) {
      if let Some(decls) = local_deferred.remove(&sym) {
        for decl in decls {
          match decl {
            DeferredDecl::Function(func) => self.visit_function(func, ScopeFlags::Function),
            DeferredDecl::Class(cls) => self.visit_class(cls),
            DeferredDecl::Expr(expr) => self.visit_expression(expr),
          }
        }
      }
    }
    for &sym in local_deferred.keys() {
      self.deferred_sym_scope.remove(&sym);
      let name = self.scoping.symbol_name(sym);
      if self.visible_deferred_by_name.get(name) == Some(&sym) {
        self.visible_deferred_by_name.remove(name);
      }
    }
    self.pending_activations_by_scope.remove(&scope);
  }

  fn can_defer_in_scope(&self, sym: SymbolId, scope: ScopeId, is_program_body: bool) -> bool {
    self.scoping.symbol_scope_id(sym) == scope
      && !(is_program_body && self.exported_root_symbols.contains(&sym))
  }

  /// Returns whether `expr` is statically guaranteed to evaluate to `null` or `undefined`.
  fn expr_is_const_nullish(&self, expr: &Expression<'ast>) -> bool {
    match expr.without_parentheses() {
      Expression::UnaryExpression(u) if u.operator == ast::UnaryOperator::Void => true,
      Expression::SequenceExpression(seq) => {
        seq.expressions.last().is_some_and(|last| self.expr_is_const_nullish(last))
      }
      Expression::ConditionalExpression(cond) => match self.const_truthiness(&cond.test) {
        Some(true) => self.expr_is_const_nullish(&cond.consequent),
        Some(false) => self.expr_is_const_nullish(&cond.alternate),
        None => {
          self.expr_is_const_nullish(&cond.consequent)
            && self.expr_is_const_nullish(&cond.alternate)
        }
      },
      _ => matches!(
        self.eval_constant_value(expr),
        Some(ConstantValue::Null | ConstantValue::Undefined)
      ),
    }
  }

  /// Visit call/new arguments left-to-right. Returns `true` if evaluation is guaranteed to throw
  /// before invoking the callee, stopping before subsequent arguments.
  fn visit_arguments_for_throw(&mut self, args: &[ast::Argument<'ast>]) -> bool {
    for arg in args {
      match arg {
        ast::Argument::SpreadElement(spread) => {
          let out = self.visit_expr_for_outcome(&spread.argument);
          if matches!(out, ExprOutcome::Throws | ExprOutcome::Nullish) {
            return true;
          }
        }
        _ => {
          if let Some(expr) = arg.as_expression()
            && self.visit_expr_for_outcome(expr) == ExprOutcome::Throws
          {
            return true;
          }
        }
      }
    }
    false
  }

  /// Visit a `SimpleAssignmentTarget` in evaluation order. When `is_read_before_rhs` is `true`
  /// (compound/logical assignment or update expression), dereferencing a nullish member base throws
  /// immediately; for plain `=`, a nullish member base throws only after the RHS evaluates.
  /// Returns `(throws_immediately, throws_on_write)`.
  fn visit_simple_assignment_target_for_outcome(
    &mut self,
    target: &ast::SimpleAssignmentTarget<'ast>,
    is_read_before_rhs: bool,
  ) -> (bool, bool) {
    match target {
      ast::SimpleAssignmentTarget::StaticMemberExpression(mem) => {
        match self.visit_expr_for_outcome(&mem.object) {
          ExprOutcome::Throws => (true, true),
          ExprOutcome::Nullish => (is_read_before_rhs, true),
          ExprOutcome::Normal | ExprOutcome::NonCallable => (false, false),
        }
      }
      ast::SimpleAssignmentTarget::PrivateFieldExpression(mem) => {
        match self.visit_expr_for_outcome(&mem.object) {
          ExprOutcome::Throws => (true, true),
          ExprOutcome::Nullish => (is_read_before_rhs, true),
          ExprOutcome::Normal | ExprOutcome::NonCallable => (false, false),
        }
      }
      ast::SimpleAssignmentTarget::ComputedMemberExpression(mem) => {
        let obj_out = self.visit_expr_for_outcome(&mem.object);
        if obj_out == ExprOutcome::Throws {
          return (true, true);
        }
        if self.visit_expr_for_outcome(&mem.expression) == ExprOutcome::Throws {
          return (true, true);
        }
        if obj_out == ExprOutcome::Nullish {
          return (is_read_before_rhs, true);
        }
        (false, false)
      }
      _ => {
        self.visit_simple_assignment_target(target);
        (false, false)
      }
    }
  }

  /// Visit an expression in exact ECMA-262 evaluation order, stopping after guaranteed throws and
  /// short-circuited branches while preserving all effects evaluated prior to a throw.
  #[expect(clippy::too_many_lines)]
  fn visit_expr_for_outcome(&mut self, expr: &Expression<'ast>) -> ExprOutcome {
    match expr {
      Expression::ParenthesizedExpression(p) => self.visit_expr_for_outcome(&p.expression),
      Expression::ChainExpression(chain) => match self.visit_chain_element(&chain.expression) {
        ChainOutcome::Value(out) => out,
        ChainOutcome::ShortCircuited => ExprOutcome::Nullish,
        ChainOutcome::Throws => ExprOutcome::Throws,
      },
      Expression::CallExpression(call) => {
        let callee_out = self.visit_expr_for_outcome(&call.callee);
        if callee_out == ExprOutcome::Throws {
          return ExprOutcome::Throws;
        }
        if self.visit_arguments_for_throw(&call.arguments) {
          return ExprOutcome::Throws;
        }
        if is_direct_eval_call(call, self.scoping)
          && self.can_eval_args_supply_code(&call.arguments)
        {
          self.record_reachable_eval();
        }
        if matches!(callee_out, ExprOutcome::Nullish | ExprOutcome::NonCallable) {
          ExprOutcome::Throws
        } else {
          ExprOutcome::Normal
        }
      }
      Expression::NewExpression(new_expr) => {
        let callee_out = self.visit_expr_for_outcome(&new_expr.callee);
        if callee_out == ExprOutcome::Throws {
          return ExprOutcome::Throws;
        }
        if self.visit_arguments_for_throw(&new_expr.arguments) {
          return ExprOutcome::Throws;
        }
        if matches!(callee_out, ExprOutcome::Nullish | ExprOutcome::NonCallable) {
          ExprOutcome::Throws
        } else {
          ExprOutcome::Normal
        }
      }
      Expression::StaticMemberExpression(mem) => match self.visit_expr_for_outcome(&mem.object) {
        ExprOutcome::Throws | ExprOutcome::Nullish => ExprOutcome::Throws,
        ExprOutcome::Normal | ExprOutcome::NonCallable => ExprOutcome::Normal,
      },
      Expression::PrivateFieldExpression(mem) => match self.visit_expr_for_outcome(&mem.object) {
        ExprOutcome::Throws | ExprOutcome::Nullish => ExprOutcome::Throws,
        ExprOutcome::Normal | ExprOutcome::NonCallable => ExprOutcome::Normal,
      },
      Expression::ComputedMemberExpression(mem) => {
        let obj_out = self.visit_expr_for_outcome(&mem.object);
        if obj_out == ExprOutcome::Throws {
          return ExprOutcome::Throws;
        }
        if self.visit_expr_for_outcome(&mem.expression) == ExprOutcome::Throws {
          return ExprOutcome::Throws;
        }
        if obj_out == ExprOutcome::Nullish { ExprOutcome::Throws } else { ExprOutcome::Normal }
      }
      Expression::SequenceExpression(seq) => {
        let mut last = ExprOutcome::Normal;
        for elem in &seq.expressions {
          last = self.visit_expr_for_outcome(elem);
          if last == ExprOutcome::Throws {
            return ExprOutcome::Throws;
          }
        }
        last
      }
      Expression::ConditionalExpression(cond) => {
        let test_out = self.visit_expr_for_outcome(&cond.test);
        if test_out == ExprOutcome::Throws {
          return ExprOutcome::Throws;
        }
        let truth = if test_out == ExprOutcome::Nullish {
          Some(false)
        } else {
          self.const_truthiness(&cond.test)
        };
        match truth {
          Some(true) => self.visit_expr_for_outcome(&cond.consequent),
          Some(false) => self.visit_expr_for_outcome(&cond.alternate),
          None => {
            let cons = self.visit_expr_for_outcome(&cond.consequent);
            let alt = self.visit_expr_for_outcome(&cond.alternate);
            cons.join(alt)
          }
        }
      }
      Expression::LogicalExpression(logical) => {
        let left_out = self.visit_expr_for_outcome(&logical.left);
        if left_out == ExprOutcome::Throws {
          return ExprOutcome::Throws;
        }
        let executes_rhs = if left_out == ExprOutcome::Nullish {
          match logical.operator {
            ast::LogicalOperator::And => Some(false),
            ast::LogicalOperator::Or | ast::LogicalOperator::Coalesce => Some(true),
          }
        } else {
          self.logical_executes_rhs(logical)
        };
        match executes_rhs {
          Some(false) => left_out,
          Some(true) => self.visit_expr_for_outcome(&logical.right),
          None => {
            self.visit_expr_for_outcome(&logical.right);
            ExprOutcome::Normal
          }
        }
      }
      Expression::BinaryExpression(bin) => {
        if self.visit_expr_for_outcome(&bin.left) == ExprOutcome::Throws
          || self.visit_expr_for_outcome(&bin.right) == ExprOutcome::Throws
        {
          return ExprOutcome::Throws;
        }
        ExprOutcome::NonCallable
      }
      Expression::UnaryExpression(unary) => {
        if self.visit_expr_for_outcome(&unary.argument) == ExprOutcome::Throws {
          return ExprOutcome::Throws;
        }
        if unary.operator == ast::UnaryOperator::Void {
          ExprOutcome::Nullish
        } else {
          ExprOutcome::NonCallable
        }
      }
      Expression::ArrayExpression(arr) => {
        for elem in &arr.elements {
          match elem {
            ast::ArrayExpressionElement::SpreadElement(spread) => {
              let out = self.visit_expr_for_outcome(&spread.argument);
              if matches!(out, ExprOutcome::Throws | ExprOutcome::Nullish) {
                return ExprOutcome::Throws;
              }
            }
            ast::ArrayExpressionElement::Elision(_) => {}
            _ => {
              if let Some(expr) = elem.as_expression()
                && self.visit_expr_for_outcome(expr) == ExprOutcome::Throws
              {
                return ExprOutcome::Throws;
              }
            }
          }
        }
        ExprOutcome::NonCallable
      }
      Expression::ObjectExpression(obj) => {
        for prop in &obj.properties {
          match prop {
            ast::ObjectPropertyKind::ObjectProperty(p) => {
              if let Some(key_expr) = p.key.as_expression()
                && self.visit_expr_for_outcome(key_expr) == ExprOutcome::Throws
              {
                return ExprOutcome::Throws;
              }
              if self.visit_expr_for_outcome(&p.value) == ExprOutcome::Throws {
                return ExprOutcome::Throws;
              }
            }
            ast::ObjectPropertyKind::MethodProperty(m) => {
              if let Some(key_expr) = m.key.as_expression()
                && self.visit_expr_for_outcome(key_expr) == ExprOutcome::Throws
              {
                return ExprOutcome::Throws;
              }
              self.visit_function(&m.value, ScopeFlags::Function);
            }
            ast::ObjectPropertyKind::SpreadProperty(spread) => {
              // `{ ...null }` / `{ ...undefined }` does not throw in JS.
              if self.visit_expr_for_outcome(&spread.argument) == ExprOutcome::Throws {
                return ExprOutcome::Throws;
              }
            }
          }
        }
        ExprOutcome::NonCallable
      }
      Expression::TemplateLiteral(template) => {
        for sub in &template.expressions {
          if self.visit_expr_for_outcome(sub) == ExprOutcome::Throws {
            return ExprOutcome::Throws;
          }
        }
        ExprOutcome::NonCallable
      }
      Expression::TaggedTemplateExpression(tagged) => {
        let tag_out = self.visit_expr_for_outcome(&tagged.tag);
        if tag_out == ExprOutcome::Throws {
          return ExprOutcome::Throws;
        }
        for sub in &tagged.quasi.expressions {
          if self.visit_expr_for_outcome(sub) == ExprOutcome::Throws {
            return ExprOutcome::Throws;
          }
        }
        if matches!(tag_out, ExprOutcome::Nullish | ExprOutcome::NonCallable) {
          ExprOutcome::Throws
        } else {
          ExprOutcome::Normal
        }
      }
      Expression::AssignmentExpression(assign) => {
        let is_plain = assign.operator == ast::AssignmentOperator::Assign;
        let is_logical = assign.operator.is_logical();
        if let Some(simple) = assign.left.as_simple_assignment_target() {
          let (throws_now, throws_write) =
            self.visit_simple_assignment_target_for_outcome(simple, !is_plain);
          if throws_now {
            return ExprOutcome::Throws;
          }
          let rhs_out = self.visit_expr_for_outcome(&assign.right);
          if (!is_logical && rhs_out == ExprOutcome::Throws) || throws_write {
            ExprOutcome::Throws
          } else if is_plain {
            rhs_out
          } else if is_logical {
            ExprOutcome::Normal
          } else {
            ExprOutcome::NonCallable
          }
        } else {
          // Destructuring assignment evaluates RHS before any target or computed key in LHS,
          // and throws immediately before the pattern on a throwing or nullish RHS.
          let rhs_out = self.visit_expr_for_outcome(&assign.right);
          if matches!(rhs_out, ExprOutcome::Throws | ExprOutcome::Nullish) {
            return ExprOutcome::Throws;
          }
          if self.visit_assignment_target_for_throw(&assign.left, KnownInput::Expr(&assign.right)) {
            ExprOutcome::Throws
          } else {
            rhs_out
          }
        }
      }
      Expression::UpdateExpression(update) => {
        let (throws_now, _) =
          self.visit_simple_assignment_target_for_outcome(&update.argument, true);
        if throws_now { ExprOutcome::Throws } else { ExprOutcome::NonCallable }
      }
      Expression::AwaitExpression(await_expr) => {
        if self.visit_expr_for_outcome(&await_expr.argument) == ExprOutcome::Throws {
          ExprOutcome::Throws
        } else {
          ExprOutcome::Normal
        }
      }
      Expression::YieldExpression(yield_expr) => {
        if let Some(arg) = &yield_expr.argument
          && self.visit_expr_for_outcome(arg) == ExprOutcome::Throws
        {
          return ExprOutcome::Throws;
        }
        ExprOutcome::Normal
      }
      Expression::NullLiteral(_) => ExprOutcome::Nullish,
      Expression::NumericLiteral(_)
      | Expression::StringLiteral(_)
      | Expression::BooleanLiteral(_)
      | Expression::BigIntLiteral(_)
      | Expression::RegExpLiteral(_) => ExprOutcome::NonCallable,
      Expression::Identifier(ident) => {
        self.visit_identifier_reference(ident);
        if let Some(ref_id) = ident.reference_id.get()
          && let Some(sym) = self.scoping.get_reference(ref_id).symbol_id()
          && self.namespace_import_symbols.contains(&sym)
        {
          return ExprOutcome::NonCallable;
        }
        match self.eval_constant_value(expr) {
          Some(ConstantValue::Null | ConstantValue::Undefined) => ExprOutcome::Nullish,
          Some(
            ConstantValue::Number(_)
            | ConstantValue::String(_)
            | ConstantValue::Boolean(_)
            | ConstantValue::BigInt(_),
          ) => ExprOutcome::NonCallable,
          None => ExprOutcome::Normal,
        }
      }
      _ => {
        walk_js::walk_expression(self, expr);
        ExprOutcome::Normal
      }
    }
  }

  /// Returns whether `expr` is provably defined (guaranteed not to evaluate to `undefined`,
  /// including `null` since destructuring defaults only trigger on `=== undefined`).
  fn expr_is_provably_defined(&self, expr: &Expression<'ast>) -> bool {
    match expr.without_parentheses() {
      Expression::NumericLiteral(_)
      | Expression::StringLiteral(_)
      | Expression::BooleanLiteral(_)
      | Expression::NullLiteral(_)
      | Expression::BigIntLiteral(_)
      | Expression::RegExpLiteral(_)
      | Expression::TemplateLiteral(_)
      | Expression::ObjectExpression(_)
      | Expression::ArrayExpression(_)
      | Expression::FunctionExpression(_)
      | Expression::ArrowFunctionExpression(_)
      | Expression::ClassExpression(_)
      | Expression::BinaryExpression(_)
      | Expression::UpdateExpression(_) => true,
      Expression::UnaryExpression(unary) => unary.operator != ast::UnaryOperator::Void,
      Expression::SequenceExpression(seq) => {
        seq.expressions.last().is_some_and(|last| self.expr_is_provably_defined(last))
      }
      Expression::ConditionalExpression(cond) => match self.const_truthiness(&cond.test) {
        Some(true) => self.expr_is_provably_defined(&cond.consequent),
        Some(false) => self.expr_is_provably_defined(&cond.alternate),
        None => {
          self.expr_is_provably_defined(&cond.consequent)
            && self.expr_is_provably_defined(&cond.alternate)
        }
      },
      Expression::Identifier(ident) => {
        if let Some(ref_id) = ident.reference_id.get()
          && let Some(sym) = self.scoping.get_reference(ref_id).symbol_id()
          && self.namespace_import_symbols.contains(&sym)
        {
          return true;
        }
        self.eval_constant_value(expr).is_some_and(|v| !matches!(v, ConstantValue::Undefined))
      }
      _ => self.eval_constant_value(expr).is_some_and(|v| !matches!(v, ConstantValue::Undefined)),
    }
  }

  fn known_input_is_provably_defined(&self, input: KnownInput<'_, 'ast>) -> bool {
    match input {
      KnownInput::Unknown => false,
      KnownInput::Defined => true,
      KnownInput::Expr(expr) => self.expr_is_provably_defined(expr),
    }
  }

  fn known_input_is_const_nullish(&self, input: KnownInput<'_, 'ast>) -> bool {
    match input {
      KnownInput::Expr(expr) => self.expr_is_const_nullish(expr),
      KnownInput::Unknown | KnownInput::Defined => false,
    }
  }

  /// Look up own property `target_name` on a fresh, unescaped object literal in `input`.
  /// Returns `KnownInput::Unknown` when `input` is not a fresh object literal, defines any own
  /// getter (which could mutate properties during earlier destructuring reads), or when a later
  /// spread or dynamic computed key may overwrite `target_name`.
  fn lookup_known_object_prop_by_name<'b>(
    input: KnownInput<'b, 'ast>,
    target_name: &str,
  ) -> KnownInput<'b, 'ast> {
    if target_name == "__proto__" {
      return KnownInput::Unknown;
    }
    let KnownInput::Expr(expr) = input else {
      return KnownInput::Unknown;
    };
    let Some(Expression::ObjectExpression(obj)) = unwrap_fresh_literal(expr) else {
      return KnownInput::Unknown;
    };
    if obj.properties.iter().any(|prop| {
      matches!(
        prop,
        ast::ObjectPropertyKind::MethodProperty(m) if m.kind == ast::ObjectMethodKind::Get
      )
    }) {
      return KnownInput::Unknown;
    }
    let mut found: Option<KnownInput<'b, 'ast>> = None;
    for prop in &obj.properties {
      match prop {
        ast::ObjectPropertyKind::ObjectProperty(p) => {
          if let Some(name) = static_property_name(&p.key) {
            if name == target_name {
              found = Some(KnownInput::Expr(&p.value));
            }
          } else {
            // Dynamic computed key could overwrite `target_name` with `undefined`.
            found = None;
          }
        }
        ast::ObjectPropertyKind::MethodProperty(m) => {
          if let Some(name) = static_property_name(&m.key) {
            if name == target_name {
              found = if m.kind == ast::ObjectMethodKind::Method {
                Some(KnownInput::Defined)
              } else {
                None
              };
            }
          } else {
            found = None;
          }
        }
        ast::ObjectPropertyKind::SpreadProperty(_) => {
          found = None;
        }
      }
    }
    found.unwrap_or(KnownInput::Unknown)
  }

  fn lookup_known_object_prop<'b>(
    input: KnownInput<'b, 'ast>,
    key: &ast::PropertyKey<'ast>,
  ) -> KnownInput<'b, 'ast> {
    let Some(name) = static_property_name(key) else {
      return KnownInput::Unknown;
    };
    Self::lookup_known_object_prop_by_name(input, &name)
  }

  /// Look up element `index` on a fresh, unescaped array literal in `input`.
  fn lookup_known_array_elem<'b>(
    input: KnownInput<'b, 'ast>,
    index: usize,
  ) -> KnownInput<'b, 'ast> {
    let KnownInput::Expr(expr) = input else {
      return KnownInput::Unknown;
    };
    let Some(Expression::ArrayExpression(arr)) = unwrap_fresh_literal(expr) else {
      return KnownInput::Unknown;
    };
    if index >= arr.elements.len() {
      return KnownInput::Unknown;
    }
    for (i, elem) in arr.elements.iter().enumerate() {
      if matches!(elem, ast::ArrayExpressionElement::SpreadElement(_)) {
        return KnownInput::Unknown;
      }
      if i == index {
        return elem.as_expression().map_or(KnownInput::Unknown, KnownInput::Expr);
      }
    }
    KnownInput::Unknown
  }

  /// Visit an `AssignmentTarget` inside a destructuring assignment. Returns `true` if evaluating
  /// or writing to the target is guaranteed to throw, stopping before subsequent targets.
  fn visit_assignment_target_for_throw(
    &mut self,
    target: &ast::AssignmentTarget<'ast>,
    input: KnownInput<'_, 'ast>,
  ) -> bool {
    if let Some(simple) = target.as_simple_assignment_target() {
      let (throws_now, throws_write) =
        self.visit_simple_assignment_target_for_outcome(simple, false);
      return throws_now || throws_write;
    }
    match target {
      ast::AssignmentTarget::ObjectAssignmentTarget(obj) => {
        if self.known_input_is_const_nullish(input) {
          return true;
        }
        for prop in &obj.properties {
          match prop {
            ast::AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p) => {
              let prop_input =
                Self::lookup_known_object_prop_by_name(input, p.binding.name.as_str());
              self.visit_identifier_reference(&p.binding);
              if let Some(init) = &p.init
                && !self.known_input_is_provably_defined(prop_input)
              {
                self.visit_expression(init);
              }
            }
            ast::AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => {
              if let Some(key_expr) = p.name.as_expression()
                && self.visit_expr_for_outcome(key_expr) == ExprOutcome::Throws
              {
                return true;
              }
              let prop_input = Self::lookup_known_object_prop(input, &p.name);
              if self.visit_assignment_target_maybe_default_for_throw(&p.binding, prop_input) {
                return true;
              }
            }
          }
        }
        obj.rest.as_ref().is_some_and(|rest| {
          self.visit_assignment_target_for_throw(&rest.target, KnownInput::Unknown)
        })
      }
      ast::AssignmentTarget::ArrayAssignmentTarget(arr) => {
        if self.known_input_is_const_nullish(input) {
          return true;
        }
        for (idx, elem) in arr.elements.iter().enumerate() {
          if let Some(target_elem) = elem.as_assignment_target_maybe_default() {
            let elem_input = Self::lookup_known_array_elem(input, idx);
            if self.visit_assignment_target_maybe_default_for_throw(target_elem, elem_input) {
              return true;
            }
          }
        }
        arr.rest.as_ref().is_some_and(|rest| {
          self.visit_assignment_target_for_throw(&rest.target, KnownInput::Unknown)
        })
      }
      _ => {
        self.visit_assignment_target(target);
        false
      }
    }
  }

  fn visit_assignment_target_maybe_default_for_throw(
    &mut self,
    target: &ast::AssignmentTargetMaybeDefault<'ast>,
    input: KnownInput<'_, 'ast>,
  ) -> bool {
    match target {
      ast::AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(with_default) => {
        let defined = self.known_input_is_provably_defined(input);
        if let Some(simple) = with_default.binding.as_simple_assignment_target() {
          let (throws_now, throws_write) =
            self.visit_simple_assignment_target_for_outcome(simple, false);
          if throws_now {
            return true;
          }
          // Default runs only when the property/element is `undefined`, so skip it when `input`
          // is provably defined and otherwise visit without propagating throws from `init` alone.
          if !defined {
            self.visit_expression(&with_default.init);
          }
          throws_write
        } else if defined {
          self.visit_assignment_target_for_throw(&with_default.binding, input)
        } else {
          // For nested destructuring with a default, `init` evaluates before destructuring when
          // the slot is `undefined`.
          self.visit_expression(&with_default.init);
          self.visit_assignment_target_for_throw(&with_default.binding, KnownInput::Unknown)
        }
      }
      _ => target
        .as_assignment_target()
        .is_some_and(|t| self.visit_assignment_target_for_throw(t, input)),
    }
  }

  /// Visit a `BindingPattern` in evaluation order, skipping defaults whose input is provably
  /// defined and returning `true` if evaluating a computed key, nested nullish destructuring, or
  /// rest pattern is guaranteed to throw before later pattern elements or declarators.
  fn visit_binding_pattern_for_throw(
    &mut self,
    pattern: &ast::BindingPattern<'ast>,
    input: KnownInput<'_, 'ast>,
  ) -> bool {
    match pattern {
      ast::BindingPattern::BindingIdentifier(id) => {
        self.visit_binding_identifier(id);
        false
      }
      ast::BindingPattern::ObjectPattern(obj) => {
        if self.known_input_is_const_nullish(input) {
          return true;
        }
        for prop in &obj.properties {
          if let Some(key_expr) = prop.key.as_expression()
            && self.visit_expr_for_outcome(key_expr) == ExprOutcome::Throws
          {
            return true;
          }
          let prop_input = Self::lookup_known_object_prop(input, &prop.key);
          if self.visit_binding_pattern_for_throw(&prop.value, prop_input) {
            return true;
          }
        }
        obj.rest.as_ref().is_some_and(|rest| {
          self.visit_binding_pattern_for_throw(&rest.argument, KnownInput::Unknown)
        })
      }
      ast::BindingPattern::ArrayPattern(arr) => {
        if self.known_input_is_const_nullish(input) {
          return true;
        }
        for (idx, elem) in arr.elements.iter().enumerate() {
          if let Some(pat) = elem.as_binding_pattern() {
            let elem_input = Self::lookup_known_array_elem(input, idx);
            if self.visit_binding_pattern_for_throw(pat, elem_input) {
              return true;
            }
          }
        }
        arr.rest.as_ref().is_some_and(|rest| {
          self.visit_binding_pattern_for_throw(&rest.argument, KnownInput::Unknown)
        })
      }
      ast::BindingPattern::AssignmentPattern(assign) => {
        if self.known_input_is_provably_defined(input) {
          self.visit_binding_pattern_for_throw(&assign.left, input)
        } else {
          self.visit_expression(&assign.right);
          self.visit_binding_pattern_for_throw(&assign.left, KnownInput::Unknown)
        }
      }
    }
  }

  /// Visit a `ChainElement` inside a `ChainExpression`, tracking short-circuiting (`?.` on a
  /// nullish base) separately from guaranteed throws (non-optional member access on nullish or
  /// calling a non-callable value).
  fn visit_chain_element(&mut self, elem: &ast::ChainElement<'ast>) -> ChainOutcome {
    match elem {
      ast::ChainElement::CallExpression(call) => self.visit_chain_call(call),
      ast::ChainElement::ComputedMemberExpression(mem) => self.visit_chain_computed_member(mem),
      ast::ChainElement::StaticMemberExpression(mem) => {
        self.visit_chain_non_computed_member(&mem.object, mem.optional)
      }
      ast::ChainElement::PrivateFieldExpression(mem) => {
        self.visit_chain_non_computed_member(&mem.object, mem.optional)
      }
      ast::ChainElement::TSNonNullExpression(non_null) => {
        self.visit_chain_expr_part(&non_null.expression)
      }
    }
  }

  fn visit_chain_call(&mut self, call: &ast::CallExpression<'ast>) -> ChainOutcome {
    let callee_out = self.visit_chain_expr_part(&call.callee);
    match callee_out {
      ChainOutcome::ShortCircuited => return ChainOutcome::ShortCircuited,
      ChainOutcome::Throws => return ChainOutcome::Throws,
      ChainOutcome::Value(ExprOutcome::Nullish) if call.optional => {
        return ChainOutcome::ShortCircuited;
      }
      ChainOutcome::Value(_) => {}
    }
    if self.visit_arguments_for_throw(&call.arguments) {
      return ChainOutcome::Throws;
    }
    if is_direct_eval_call(call, self.scoping) && self.can_eval_args_supply_code(&call.arguments) {
      self.record_reachable_eval();
    }
    if matches!(callee_out, ChainOutcome::Value(ExprOutcome::Nullish | ExprOutcome::NonCallable)) {
      ChainOutcome::Throws
    } else {
      ChainOutcome::Value(ExprOutcome::Normal)
    }
  }

  fn visit_chain_computed_member(
    &mut self,
    mem: &ast::ComputedMemberExpression<'ast>,
  ) -> ChainOutcome {
    let obj_out = self.visit_chain_expr_part(&mem.object);
    match obj_out {
      ChainOutcome::ShortCircuited => return ChainOutcome::ShortCircuited,
      ChainOutcome::Throws => return ChainOutcome::Throws,
      ChainOutcome::Value(ExprOutcome::Nullish) if mem.optional => {
        return ChainOutcome::ShortCircuited;
      }
      ChainOutcome::Value(_) => {}
    }
    if self.visit_expr_for_outcome(&mem.expression) == ExprOutcome::Throws {
      return ChainOutcome::Throws;
    }
    if obj_out == ChainOutcome::Value(ExprOutcome::Nullish) {
      ChainOutcome::Throws
    } else {
      ChainOutcome::Value(ExprOutcome::Normal)
    }
  }

  fn visit_chain_non_computed_member(
    &mut self,
    object: &Expression<'ast>,
    optional: bool,
  ) -> ChainOutcome {
    match self.visit_chain_expr_part(object) {
      ChainOutcome::ShortCircuited => ChainOutcome::ShortCircuited,
      ChainOutcome::Throws => ChainOutcome::Throws,
      ChainOutcome::Value(ExprOutcome::Nullish) => {
        if optional {
          ChainOutcome::ShortCircuited
        } else {
          ChainOutcome::Throws
        }
      }
      ChainOutcome::Value(_) => ChainOutcome::Value(ExprOutcome::Normal),
    }
  }

  fn visit_chain_expr_part(&mut self, expr: &Expression<'ast>) -> ChainOutcome {
    match expr {
      Expression::CallExpression(call) => self.visit_chain_call(call),
      Expression::ComputedMemberExpression(mem) => self.visit_chain_computed_member(mem),
      Expression::StaticMemberExpression(mem) => {
        self.visit_chain_non_computed_member(&mem.object, mem.optional)
      }
      Expression::PrivateFieldExpression(mem) => {
        self.visit_chain_non_computed_member(&mem.object, mem.optional)
      }
      Expression::TSNonNullExpression(non_null) => self.visit_chain_expr_part(&non_null.expression),
      _ => match self.visit_expr_for_outcome(expr) {
        ExprOutcome::Throws => ChainOutcome::Throws,
        other => ChainOutcome::Value(other),
      },
    }
  }

  /// Sound whitelist returning `(may_throw, falls_through)` for a statement list: only explicitly
  /// proven non-throwing constructs return `may_throw == false`.
  fn stmt_list_throw_info(&self, stmts: &[Statement<'ast>]) -> (bool, bool) {
    let mut falls_through = true;
    for stmt in stmts {
      if !falls_through {
        break;
      }
      let (stmt_throws, stmt_falls_through) = self.stmt_throw_info(stmt);
      if stmt_throws {
        return (true, true);
      }
      falls_through = stmt_falls_through;
    }
    (false, falls_through)
  }

  fn stmt_throw_info(&self, stmt: &Statement<'ast>) -> (bool, bool) {
    match stmt {
      Statement::EmptyStatement(_)
      | Statement::DebuggerStatement(_)
      | Statement::FunctionDeclaration(_) => (false, true),
      Statement::BreakStatement(_) | Statement::ContinueStatement(_) => (false, false),
      Statement::ReturnStatement(ret) => {
        (ret.argument.as_ref().is_some_and(|arg| self.expr_may_throw(arg)), false)
      }
      Statement::BlockStatement(block) => self.stmt_list_throw_info(&block.body),
      Statement::LabeledStatement(labeled) => {
        let (throws, _) = self.stmt_throw_info(&labeled.body);
        (throws, true)
      }
      Statement::ExpressionStatement(expr_stmt) => {
        (self.expr_may_throw(&expr_stmt.expression), true)
      }
      Statement::VariableDeclaration(var_decl) => {
        let may_throw = var_decl.declarations.iter().any(|decl| {
          !matches!(decl.id, ast::BindingPattern::BindingIdentifier(_))
            || decl.init.as_ref().is_some_and(|init| self.expr_may_throw(init))
        });
        (may_throw, true)
      }
      Statement::IfStatement(if_stmt) => {
        if self.expr_may_throw(&if_stmt.test) {
          return (true, true);
        }
        match self.const_truthiness(&if_stmt.test) {
          Some(true) => self.stmt_throw_info(&if_stmt.consequent),
          Some(false) => {
            if_stmt.alternate.as_ref().map_or((false, true), |alt| self.stmt_throw_info(alt))
          }
          None => {
            let (c_throws, c_falls) = self.stmt_throw_info(&if_stmt.consequent);
            if c_throws {
              return (true, true);
            }
            let (a_throws, a_falls) =
              if_stmt.alternate.as_ref().map_or((false, true), |alt| self.stmt_throw_info(alt));
            (a_throws, c_falls || a_falls)
          }
        }
      }
      Statement::TryStatement(inner) => {
        if inner.finalizer.as_ref().is_some_and(|fin| self.stmt_list_throw_info(&fin.body).0) {
          return (true, true);
        }
        let (block_throws, block_falls) = self.stmt_list_throw_info(&inner.block.body);
        if !block_throws {
          return (false, block_falls);
        }
        match &inner.handler {
          Some(handler) => {
            let param_throws = handler
              .param
              .as_ref()
              .is_some_and(|p| !matches!(p.pattern, ast::BindingPattern::BindingIdentifier(_)));
            if param_throws {
              return (true, true);
            }
            let (h_throws, h_falls) = self.stmt_list_throw_info(&handler.body.body);
            (h_throws, block_falls || h_falls)
          }
          None => (true, true),
        }
      }
      _ => (true, true),
    }
  }

  /// Sound whitelist returning `false` only for expressions guaranteed not to throw under ECMA-262
  /// (excluding general identifier reads to avoid unsoundly skipping TDZ/undeclared `ReferenceError`).
  fn expr_may_throw(&self, expr: &Expression<'ast>) -> bool {
    match expr.without_parentheses() {
      Expression::NumericLiteral(_)
      | Expression::StringLiteral(_)
      | Expression::BooleanLiteral(_)
      | Expression::NullLiteral(_)
      | Expression::BigIntLiteral(_)
      | Expression::RegExpLiteral(_)
      | Expression::FunctionExpression(_)
      | Expression::ArrowFunctionExpression(_) => false,
      Expression::Identifier(ident) => {
        !(ident.name == "undefined" && ident.is_global_reference(self.scoping))
      }
      Expression::TemplateLiteral(template) => !template.expressions.is_empty(),
      Expression::SequenceExpression(seq) => seq.expressions.iter().any(|e| self.expr_may_throw(e)),
      Expression::UnaryExpression(unary) => {
        !matches!(
          unary.operator,
          ast::UnaryOperator::Void | ast::UnaryOperator::LogicalNot | ast::UnaryOperator::Typeof
        ) || self.expr_may_throw(&unary.argument)
      }
      Expression::BinaryExpression(bin) => {
        !matches!(
          bin.operator,
          ast::BinaryOperator::StrictEquality | ast::BinaryOperator::StrictInequality
        ) || self.expr_may_throw(&bin.left)
          || self.expr_may_throw(&bin.right)
      }
      Expression::LogicalExpression(logical) => {
        self.expr_may_throw(&logical.left)
          || (self.logical_executes_rhs(logical) != Some(false)
            && self.expr_may_throw(&logical.right))
      }
      Expression::ConditionalExpression(cond) => {
        if self.expr_may_throw(&cond.test) {
          return true;
        }
        match self.const_truthiness(&cond.test) {
          Some(true) => self.expr_may_throw(&cond.consequent),
          Some(false) => self.expr_may_throw(&cond.alternate),
          None => self.expr_may_throw(&cond.consequent) || self.expr_may_throw(&cond.alternate),
        }
      }
      Expression::ChainExpression(chain) => {
        !self.chain_element_short_circuits_without_throwing(&chain.expression)
      }
      _ => true,
    }
  }

  fn chain_element_short_circuits_without_throwing(&self, elem: &ast::ChainElement<'ast>) -> bool {
    match elem {
      ast::ChainElement::CallExpression(call) => {
        self.chain_expr_short_circuits_without_throwing(&call.callee, call.optional)
      }
      ast::ChainElement::ComputedMemberExpression(mem) => {
        self.chain_expr_short_circuits_without_throwing(&mem.object, mem.optional)
      }
      ast::ChainElement::StaticMemberExpression(mem) => {
        self.chain_expr_short_circuits_without_throwing(&mem.object, mem.optional)
      }
      ast::ChainElement::PrivateFieldExpression(mem) => {
        self.chain_expr_short_circuits_without_throwing(&mem.object, mem.optional)
      }
      ast::ChainElement::TSNonNullExpression(non_null) => {
        self.chain_expr_short_circuits_without_throwing(&non_null.expression, false)
      }
    }
  }

  fn chain_expr_short_circuits_without_throwing(
    &self,
    expr: &Expression<'ast>,
    parent_optional: bool,
  ) -> bool {
    match expr.without_parentheses() {
      Expression::ChainExpression(inner) => {
        parent_optional && self.chain_element_short_circuits_without_throwing(&inner.expression)
      }
      Expression::CallExpression(call) => {
        self.chain_expr_short_circuits_without_throwing(&call.callee, call.optional)
      }
      Expression::ComputedMemberExpression(mem) => {
        self.chain_expr_short_circuits_without_throwing(&mem.object, mem.optional)
      }
      Expression::StaticMemberExpression(mem) => {
        self.chain_expr_short_circuits_without_throwing(&mem.object, mem.optional)
      }
      Expression::PrivateFieldExpression(mem) => {
        self.chain_expr_short_circuits_without_throwing(&mem.object, mem.optional)
      }
      Expression::TSNonNullExpression(non_null) => {
        self.chain_expr_short_circuits_without_throwing(&non_null.expression, parent_optional)
      }
      other => parent_optional && !self.expr_may_throw(other) && self.expr_is_const_nullish(other),
    }
  }

  /// Visit a statement list owned by `current_scope_id()`, deferring pure local declarations
  /// (`FunctionDeclaration`, pure `ClassDeclaration`, pure `VariableDeclarator`) until a live
  /// reference or reachable direct `eval` activates them.
  fn visit_statement_list<'b>(
    &mut self,
    stmts: &'b [Statement<'ast>],
    is_program_body: bool,
  ) -> FlowOutcome<'ast> {
    let scope = self.current_scope_id();
    let mut local_deferred: FxHashMap<SymbolId, SmallVec<[DeferredDecl<'b, 'ast>; 1]>> =
      FxHashMap::default();

    // Pass 1: register hoisted `FunctionDeclaration`s in this scope before executing statements
    // so calls or `eval` earlier in the list (or before `return`) can activate them.
    for stmt in stmts {
      if let Statement::FunctionDeclaration(func) = stmt
        && let Some(id) = &func.id
        && let Some(sym) = id.symbol_id.get()
        && self.can_defer_in_scope(sym, scope, is_program_body)
      {
        self.register_deferred(scope, sym, DeferredDecl::Function(func), &mut local_deferred);
      }
    }

    // Pass 2: execute statements in order while control can fall through.
    let outcome =
      self.visit_statement_list_pass2(stmts, scope, is_program_body, &mut local_deferred);

    // Pass 3: drain all deferred declarations activated during this scope's execution.
    self.drain_local_deferred(scope, &mut local_deferred);
    outcome
  }

  fn visit_statement_list_pass2<'b>(
    &mut self,
    stmts: &'b [Statement<'ast>],
    scope: ScopeId,
    is_program_body: bool,
    local_deferred: &mut FxHashMap<SymbolId, SmallVec<[DeferredDecl<'b, 'ast>; 1]>>,
  ) -> FlowOutcome<'ast> {
    let mut outcome = FlowOutcome::normal();
    for stmt in stmts {
      if is_program_body {
        match stmt {
          Statement::ImportDeclaration(_)
          | Statement::ExportFromDeclaration(_)
          | Statement::ExportAllDeclaration(_)
          | Statement::ExportNamedDeclaration(_) => continue,
          Statement::ExportDeclaration(export_decl) => {
            if outcome.falls_through {
              if let ast::Declaration::VariableDeclaration(var_decl) = &export_decl.declaration {
                let decl_out = self.visit_non_deferred_var_decl(var_decl, false);
                outcome.falls_through = decl_out.falls_through;
              } else {
                self.visit_declaration(&export_decl.declaration);
              }
            } else if let ast::Declaration::FunctionDeclaration(func) = &export_decl.declaration {
              self.visit_function(func, ScopeFlags::Function);
            }
            continue;
          }
          Statement::ExportDefaultDeclaration(export_default) => {
            if outcome.falls_through {
              self.visit_export_default_declaration(export_default);
            } else if let ast::ExportDefaultDeclarationKind::FunctionDeclaration(func) =
              &export_default.declaration
            {
              self.visit_function(func, ScopeFlags::Function);
            }
            continue;
          }
          _ => {}
        }
      }

      if let Statement::FunctionDeclaration(func) = stmt {
        let was_deferred = func
          .id
          .as_ref()
          .and_then(|id| id.symbol_id.get())
          .is_some_and(|sym| self.can_defer_in_scope(sym, scope, is_program_body));
        if !was_deferred {
          self.visit_function(func, ScopeFlags::Function);
        }
        continue;
      }

      if !outcome.falls_through {
        continue;
      }

      let stmt_out = self.visit_reachable_stmt(stmt, scope, is_program_body, local_deferred);
      outcome.falls_through = stmt_out.falls_through;
      outcome.merge_abrupt_exits(stmt_out);
    }
    outcome
  }

  fn visit_reachable_stmt<'b>(
    &mut self,
    stmt: &'b Statement<'ast>,
    scope: ScopeId,
    is_program_body: bool,
    local_deferred: &mut FxHashMap<SymbolId, SmallVec<[DeferredDecl<'b, 'ast>; 1]>>,
  ) -> FlowOutcome<'ast> {
    match stmt {
      Statement::ReturnStatement(ret) => {
        if let Some(arg) = &ret.argument {
          self.visit_expression(arg);
        }
        FlowOutcome::abrupt()
      }
      Statement::ThrowStatement(throw_stmt) => {
        self.visit_expression(&throw_stmt.argument);
        FlowOutcome::abrupt()
      }
      Statement::BreakStatement(brk) => {
        let mut out = FlowOutcome::abrupt();
        if let Some(label) = &brk.label {
          out.breaks_labels.push(label.name);
        } else {
          out.breaks_unlabeled = true;
        }
        out
      }
      Statement::ContinueStatement(cont) => {
        let mut out = FlowOutcome::abrupt();
        if let Some(label) = &cont.label {
          out.continues_labels.push(label.name);
        } else {
          out.continues_unlabeled = true;
        }
        out
      }
      Statement::BlockStatement(block) => {
        self.enter_scope(ScopeFlags::empty(), &block.scope_id);
        let out = self.visit_statement_list(&block.body, false);
        self.leave_scope();
        out
      }
      Statement::ExpressionStatement(expr_stmt) => {
        if self.visit_expr_for_outcome(&expr_stmt.expression) == ExprOutcome::Throws {
          FlowOutcome::abrupt()
        } else {
          FlowOutcome::normal()
        }
      }
      Statement::IfStatement(if_stmt) => {
        let test_out = self.visit_expr_for_outcome(&if_stmt.test);
        if test_out == ExprOutcome::Throws {
          return FlowOutcome::abrupt();
        }
        let truth = if test_out == ExprOutcome::Nullish {
          Some(false)
        } else {
          self.const_truthiness(&if_stmt.test)
        };
        match truth {
          Some(true) => self.visit_stmt_for_flow(&if_stmt.consequent),
          Some(false) => if_stmt
            .alternate
            .as_ref()
            .map_or_else(FlowOutcome::normal, |alt| self.visit_stmt_for_flow(alt)),
          None => {
            let cons = self.visit_stmt_for_flow(&if_stmt.consequent);
            let alt = if_stmt
              .alternate
              .as_ref()
              .map_or_else(FlowOutcome::normal, |alt| self.visit_stmt_for_flow(alt));
            cons.join(alt)
          }
        }
      }
      Statement::TryStatement(try_stmt) => self.visit_try_for_flow(try_stmt),
      Statement::LabeledStatement(labeled) => self.visit_labeled_for_flow(labeled),
      Statement::WhileStatement(while_stmt) => self.visit_while_for_flow(while_stmt, &[]),
      Statement::DoWhileStatement(do_while) => self.visit_do_while_for_flow(do_while, &[]),
      Statement::ForStatement(for_stmt) => self.visit_for_for_flow(for_stmt, &[]),
      Statement::ForInStatement(for_in) => self.visit_for_in_for_flow(for_in, &[]),
      Statement::ForOfStatement(for_of) => self.visit_for_of_for_flow(for_of, &[]),
      Statement::SwitchStatement(switch_stmt) => self.visit_switch_for_flow(switch_stmt),
      Statement::ClassDeclaration(cls) => {
        if is_pure_class(cls)
          && let Some(id) = &cls.id
          && let Some(sym) = id.symbol_id.get()
          && self.can_defer_in_scope(sym, scope, is_program_body)
        {
          self.register_deferred(scope, sym, DeferredDecl::Class(cls), local_deferred);
        } else {
          self.visit_class(cls);
        }
        FlowOutcome::normal()
      }
      Statement::VariableDeclaration(var_decl) => {
        self.visit_var_decl_with_defer(var_decl, scope, is_program_body, local_deferred)
      }
      _ => {
        self.visit_statement(stmt);
        FlowOutcome::normal()
      }
    }
  }

  fn visit_try_for_flow(&mut self, try_stmt: &ast::TryStatement<'ast>) -> FlowOutcome<'ast> {
    self.enter_scope(ScopeFlags::empty(), &try_stmt.block.scope_id);
    let block_out = self.visit_statement_list(&try_stmt.block.body, false);
    self.leave_scope();

    let try_or_catch = if let Some(handler) = &try_stmt.handler
      && self.stmt_list_throw_info(&try_stmt.block.body).0
    {
      self.enter_scope(ScopeFlags::CatchClause, &handler.scope_id);
      if let Some(param) = &handler.param {
        self.visit_catch_parameter(param);
      }
      self.enter_scope(ScopeFlags::empty(), &handler.body.scope_id);
      let handler_out = self.visit_statement_list(&handler.body.body, false);
      self.leave_scope();
      self.leave_scope();
      block_out.join(handler_out)
    } else {
      block_out
    };

    if let Some(finalizer) = &try_stmt.finalizer {
      self.enter_scope(ScopeFlags::empty(), &finalizer.scope_id);
      let fin_out = self.visit_statement_list(&finalizer.body, false);
      self.leave_scope();
      if fin_out.falls_through {
        let mut combined = try_or_catch;
        combined.merge_abrupt_exits(fin_out);
        combined
      } else {
        fin_out
      }
    } else {
      try_or_catch
    }
  }

  fn visit_labeled_for_flow(&mut self, labeled: &ast::LabeledStatement<'ast>) -> FlowOutcome<'ast> {
    let mut labels: SmallVec<[Ident<'ast>; 2]> = SmallVec::new();
    labels.push(labeled.label.name);
    let mut body = &labeled.body;
    while let Statement::LabeledStatement(nested) = body {
      labels.push(nested.label.name);
      body = &nested.body;
    }
    let mut inner = match body {
      Statement::WhileStatement(while_stmt) => self.visit_while_for_flow(while_stmt, &labels),
      Statement::DoWhileStatement(do_while) => self.visit_do_while_for_flow(do_while, &labels),
      Statement::ForStatement(for_stmt) => self.visit_for_for_flow(for_stmt, &labels),
      Statement::ForInStatement(for_in) => self.visit_for_in_for_flow(for_in, &labels),
      Statement::ForOfStatement(for_of) => self.visit_for_of_for_flow(for_of, &labels),
      _ => self.visit_stmt_for_flow(body),
    };
    let before = inner.breaks_labels.len();
    inner.breaks_labels.retain(|lbl| !labels.contains(lbl));
    if inner.breaks_labels.len() != before {
      inner.falls_through = true;
    }
    inner
  }

  fn visit_while_for_flow(
    &mut self,
    while_stmt: &ast::WhileStatement<'ast>,
    loop_labels: &[Ident<'ast>],
  ) -> FlowOutcome<'ast> {
    let test_out = self.visit_expr_for_outcome(&while_stmt.test);
    if test_out == ExprOutcome::Throws {
      return FlowOutcome::abrupt();
    }
    let test_truth = if test_out == ExprOutcome::Nullish {
      Some(false)
    } else {
      self.const_truthiness(&while_stmt.test)
    };
    match test_truth {
      Some(false) => FlowOutcome::normal(),
      test_truth => {
        let mut body_out = self.visit_stmt_for_flow(&while_stmt.body);
        body_out.consume_loop_continues(loop_labels);
        FlowOutcome {
          falls_through: if test_truth == Some(true) { body_out.breaks_unlabeled } else { true },
          breaks_unlabeled: false,
          continues_unlabeled: false,
          breaks_labels: body_out.breaks_labels,
          continues_labels: body_out.continues_labels,
        }
      }
    }
  }

  fn visit_do_while_for_flow(
    &mut self,
    do_while: &ast::DoWhileStatement<'ast>,
    loop_labels: &[Ident<'ast>],
  ) -> FlowOutcome<'ast> {
    let mut body_out = self.visit_stmt_for_flow(&do_while.body);
    let reaches_test = body_out.consume_loop_continues(loop_labels);
    let falls_through = if reaches_test {
      let test_out = self.visit_expr_for_outcome(&do_while.test);
      if test_out == ExprOutcome::Throws || self.const_truthiness(&do_while.test) == Some(true) {
        body_out.breaks_unlabeled
      } else {
        true
      }
    } else {
      body_out.breaks_unlabeled
    };
    FlowOutcome {
      falls_through,
      breaks_unlabeled: false,
      continues_unlabeled: false,
      breaks_labels: body_out.breaks_labels,
      continues_labels: body_out.continues_labels,
    }
  }

  fn visit_for_for_flow(
    &mut self,
    for_stmt: &ast::ForStatement<'ast>,
    loop_labels: &[Ident<'ast>],
  ) -> FlowOutcome<'ast> {
    self.enter_scope(ScopeFlags::empty(), &for_stmt.scope_id);
    if let Some(init) = &for_stmt.init {
      let init_throws = match init {
        ast::ForStatementInit::VariableDeclaration(var_decl) => {
          !self.visit_non_deferred_var_decl(var_decl, true).falls_through
        }
        _ => init
          .as_expression()
          .is_some_and(|expr| self.visit_expr_for_outcome(expr) == ExprOutcome::Throws),
      };
      if init_throws {
        self.leave_scope();
        return FlowOutcome::abrupt();
      }
    }
    let test_truth = if let Some(test) = &for_stmt.test {
      let test_out = self.visit_expr_for_outcome(test);
      if test_out == ExprOutcome::Throws {
        self.leave_scope();
        return FlowOutcome::abrupt();
      }
      Some(if test_out == ExprOutcome::Nullish { Some(false) } else { self.const_truthiness(test) })
    } else {
      None
    };
    let out = match test_truth {
      Some(Some(false)) => FlowOutcome::normal(),
      _ => {
        let mut body_out = self.visit_stmt_for_flow(&for_stmt.body);
        let reaches_update = body_out.consume_loop_continues(loop_labels);
        if reaches_update && let Some(update) = &for_stmt.update {
          self.visit_expr_for_outcome(update);
        }
        let infinite_test = matches!(test_truth, None | Some(Some(true)));
        FlowOutcome {
          falls_through: if infinite_test { body_out.breaks_unlabeled } else { true },
          breaks_unlabeled: false,
          continues_unlabeled: false,
          breaks_labels: body_out.breaks_labels,
          continues_labels: body_out.continues_labels,
        }
      }
    };
    self.leave_scope();
    out
  }

  fn visit_for_in_for_flow(
    &mut self,
    for_in: &ast::ForInStatement<'ast>,
    loop_labels: &[Ident<'ast>],
  ) -> FlowOutcome<'ast> {
    self.enter_scope(ScopeFlags::empty(), &for_in.scope_id);
    let right_out = self.visit_expr_for_outcome(&for_in.right);
    let out = match right_out {
      ExprOutcome::Throws => FlowOutcome::abrupt(),
      // `for (x in null)` / `for (x in undefined)` executes zero iterations without throwing.
      ExprOutcome::Nullish => FlowOutcome::normal(),
      ExprOutcome::Normal | ExprOutcome::NonCallable => {
        self.visit_for_statement_left(&for_in.left);
        let mut body_out = self.visit_stmt_for_flow(&for_in.body);
        body_out.consume_loop_continues(loop_labels);
        FlowOutcome {
          falls_through: true,
          breaks_unlabeled: false,
          continues_unlabeled: false,
          breaks_labels: body_out.breaks_labels,
          continues_labels: body_out.continues_labels,
        }
      }
    };
    self.leave_scope();
    out
  }

  fn visit_for_of_for_flow(
    &mut self,
    for_of: &ast::ForOfStatement<'ast>,
    loop_labels: &[Ident<'ast>],
  ) -> FlowOutcome<'ast> {
    self.enter_scope(ScopeFlags::empty(), &for_of.scope_id);
    let right_out = self.visit_expr_for_outcome(&for_of.right);
    let out = match right_out {
      ExprOutcome::Throws | ExprOutcome::Nullish => FlowOutcome::abrupt(),
      ExprOutcome::Normal | ExprOutcome::NonCallable => {
        self.visit_for_statement_left(&for_of.left);
        let mut body_out = self.visit_stmt_for_flow(&for_of.body);
        body_out.consume_loop_continues(loop_labels);
        FlowOutcome {
          falls_through: true,
          breaks_unlabeled: false,
          continues_unlabeled: false,
          breaks_labels: body_out.breaks_labels,
          continues_labels: body_out.continues_labels,
        }
      }
    };
    self.leave_scope();
    out
  }

  fn visit_non_deferred_var_decl(
    &mut self,
    var_decl: &ast::VariableDeclaration<'ast>,
    record_const: bool,
  ) -> FlowOutcome<'ast> {
    let is_const = var_decl.kind == ast::VariableDeclarationKind::Const;
    for declarator in &var_decl.declarations {
      if let Some(init) = &declarator.init {
        let init_out = self.visit_expr_for_outcome(init);
        if init_out == ExprOutcome::Throws
          || (init_out == ExprOutcome::Nullish
            && !matches!(declarator.id, ast::BindingPattern::BindingIdentifier(_)))
        {
          return FlowOutcome::abrupt();
        }
      }
      let pattern_input = declarator.init.as_ref().map_or(KnownInput::Unknown, KnownInput::Expr);
      if self.visit_binding_pattern_for_throw(&declarator.id, pattern_input) {
        return FlowOutcome::abrupt();
      }
      if record_const
        && is_const
        && let ast::BindingPattern::BindingIdentifier(ident) = &declarator.id
        && let Some(sym) = ident.symbol_id.get()
        && let Some(init) = &declarator.init
      {
        self.try_record_local_const(sym, init);
      }
    }
    FlowOutcome::normal()
  }

  /// Visit a single substatement (such as an `if` branch, loop body, or labeled body) that does
  /// not own its own deferring frame.
  fn visit_stmt_for_flow(&mut self, stmt: &Statement<'ast>) -> FlowOutcome<'ast> {
    let mut empty = FxHashMap::default();
    let scope = self.current_scope_id();
    // Single substatement cannot declare block-scoped deferred siblings that escape it.
    match stmt {
      Statement::ClassDeclaration(cls) => {
        self.visit_class(cls);
        FlowOutcome::normal()
      }
      Statement::VariableDeclaration(var_decl) => self.visit_non_deferred_var_decl(var_decl, true),
      _ => self.visit_reachable_stmt(stmt, scope, false, &mut empty),
    }
  }

  fn visit_switch_for_flow(
    &mut self,
    switch_stmt: &ast::SwitchStatement<'ast>,
  ) -> FlowOutcome<'ast> {
    if self.visit_expr_for_outcome(&switch_stmt.discriminant) == ExprOutcome::Throws {
      return FlowOutcome::abrupt();
    }
    let disc_val = self.eval_constant_value(&switch_stmt.discriminant);

    self.enter_scope(ScopeFlags::empty(), &switch_stmt.scope_id);
    let scope = self.current_scope_id();
    let mut local_deferred: FxHashMap<SymbolId, SmallVec<[DeferredDecl<'_, 'ast>; 1]>> =
      FxHashMap::default();

    // All `switch` cases share `switch_stmt.scope_id`, so hoist `FunctionDeclaration`s from every
    // case into the switch's deferred map (only visited if activated by reachable code).
    for case in &switch_stmt.cases {
      for stmt in &case.consequent {
        if let Statement::FunctionDeclaration(func) = stmt
          && let Some(id) = &func.id
          && let Some(sym) = id.symbol_id.get()
          && self.can_defer_in_scope(sym, scope, false)
        {
          self.register_deferred(scope, sym, DeferredDecl::Function(func), &mut local_deferred);
        }
      }
    }

    let out = if let Some(disc) = disc_val {
      self.visit_const_switch_cases(switch_stmt, &disc, scope, &mut local_deferred)
    } else {
      self.visit_dynamic_switch_cases(switch_stmt, 0, 0, scope, &mut local_deferred)
    };

    self.drain_local_deferred(scope, &mut local_deferred);
    self.leave_scope();
    out
  }

  fn visit_const_switch_cases<'b>(
    &mut self,
    switch_stmt: &'b ast::SwitchStatement<'ast>,
    disc: &ConstantValue,
    scope: ScopeId,
    local_deferred: &mut FxHashMap<SymbolId, SmallVec<[DeferredDecl<'b, 'ast>; 1]>>,
  ) -> FlowOutcome<'ast> {
    let mut default_idx: Option<usize> = None;
    let mut matched_idx: Option<usize> = None;

    for (idx, case) in switch_stmt.cases.iter().enumerate() {
      let Some(test) = &case.test else {
        default_idx = Some(idx);
        continue;
      };
      if self.visit_expr_for_outcome(test) == ExprOutcome::Throws {
        return FlowOutcome::abrupt();
      }
      let Some(test_val) = self.eval_constant_value(test) else {
        // An unknown `case` test could match `disc`; if `default:` appeared earlier it could also
        // fall through into cases between `default:` and `idx`.
        let first_body_idx = default_idx.map_or(idx, |d| d.min(idx));
        return self.visit_dynamic_switch_cases(
          switch_stmt,
          idx + 1,
          first_body_idx,
          scope,
          local_deferred,
        );
      };
      if constant_strict_eq(disc, &test_val) {
        matched_idx = Some(idx);
        break;
      }
    }

    let Some(start_idx) = matched_idx.or(default_idx) else {
      return FlowOutcome::normal();
    };

    let mut outcome = FlowOutcome::normal();
    for case in &switch_stmt.cases[start_idx..] {
      if !outcome.falls_through {
        break;
      }
      let case_out =
        self.visit_statement_list_pass2(&case.consequent, scope, false, local_deferred);
      outcome.falls_through = case_out.falls_through;
      outcome.merge_abrupt_exits(case_out);
    }

    FlowOutcome {
      falls_through: outcome.falls_through || outcome.breaks_unlabeled,
      breaks_unlabeled: false,
      continues_unlabeled: outcome.continues_unlabeled,
      breaks_labels: outcome.breaks_labels,
      continues_labels: outcome.continues_labels,
    }
  }

  fn visit_dynamic_switch_cases<'b>(
    &mut self,
    switch_stmt: &'b ast::SwitchStatement<'ast>,
    first_unvisited_test_idx: usize,
    first_body_idx: usize,
    scope: ScopeId,
    local_deferred: &mut FxHashMap<SymbolId, SmallVec<[DeferredDecl<'b, 'ast>; 1]>>,
  ) -> FlowOutcome<'ast> {
    let mut has_default = false;
    let mut any_falls_through_or_breaks = false;
    let mut merged = FlowOutcome::abrupt();

    for (idx, case) in switch_stmt.cases.iter().enumerate() {
      if case.test.is_none() {
        has_default = true;
      } else if idx >= first_unvisited_test_idx
        && let Some(test) = &case.test
      {
        self.visit_expression(test);
      }
      if idx >= first_body_idx {
        let case_out =
          self.visit_statement_list_pass2(&case.consequent, scope, false, local_deferred);
        if case_out.breaks_unlabeled
          || (case_out.falls_through && idx + 1 == switch_stmt.cases.len())
        {
          any_falls_through_or_breaks = true;
        }
        merged.merge_abrupt_exits(case_out);
      }
    }

    FlowOutcome {
      falls_through: !has_default || any_falls_through_or_breaks,
      breaks_unlabeled: false,
      continues_unlabeled: merged.continues_unlabeled,
      breaks_labels: merged.breaks_labels,
      continues_labels: merged.continues_labels,
    }
  }

  fn try_record_local_const(&mut self, sym: SymbolId, init: &Expression<'ast>) {
    if let Some(value) = self.eval_constant_value(init) {
      self.local_constants.insert(sym, ConstExportMeta::new(value, false));
    }
  }

  fn visit_var_decl_with_defer<'b>(
    &mut self,
    var_decl: &'b ast::VariableDeclaration<'ast>,
    scope: ScopeId,
    is_program_body: bool,
    local_deferred: &mut FxHashMap<SymbolId, SmallVec<[DeferredDecl<'b, 'ast>; 1]>>,
  ) -> FlowOutcome<'ast> {
    let is_const = var_decl.kind == ast::VariableDeclarationKind::Const;
    for declarator in &var_decl.declarations {
      if let ast::BindingPattern::BindingIdentifier(ident) = &declarator.id
        && let Some(sym) = ident.symbol_id.get()
        && self.can_defer_in_scope(sym, scope, is_program_body)
      {
        match &declarator.init {
          None => continue,
          Some(init)
            if is_pure_deferrable_init(init, self.scoping, self.candidate_read_symbols) =>
          {
            self.register_deferred(scope, sym, DeferredDecl::Expr(init), local_deferred);
            continue;
          }
          _ => {}
        }
      }
      if let Some(init) = &declarator.init {
        let init_out = self.visit_expr_for_outcome(init);
        if init_out == ExprOutcome::Throws
          || (init_out == ExprOutcome::Nullish
            && !matches!(declarator.id, ast::BindingPattern::BindingIdentifier(_)))
        {
          return FlowOutcome::abrupt();
        }
      }
      let pattern_input = declarator.init.as_ref().map_or(KnownInput::Unknown, KnownInput::Expr);
      if self.visit_binding_pattern_for_throw(&declarator.id, pattern_input) {
        return FlowOutcome::abrupt();
      }
      if !is_program_body
        && is_const
        && let ast::BindingPattern::BindingIdentifier(ident) = &declarator.id
        && let Some(sym) = ident.symbol_id.get()
        && let Some(init) = &declarator.init
      {
        self.try_record_local_const(sym, init);
      }
    }
    FlowOutcome::normal()
  }
}

impl<'ast> VisitJs<'ast> for ReachableExposureAnalyzer<'_, '_, 'ast> {
  fn enter_scope(&mut self, _flags: ScopeFlags, scope_id: &Cell<Option<ScopeId>>) {
    let sid = scope_id.get();
    self.scope_stack.push(sid);
    self.push_shadow_frame_for_scope(sid);
  }

  fn leave_scope(&mut self) {
    self.pop_shadow_frame();
    self.scope_stack.pop();
  }

  fn visit_identifier_reference(&mut self, it: &ast::IdentifierReference<'ast>) {
    let Some(ref_id) = it.reference_id.get() else {
      return;
    };
    let Some(sym) = self.scoping.get_reference(ref_id).symbol_id() else {
      return;
    };
    if self.candidate_read_symbols.contains(&sym) {
      self.result.reachable_reads.insert(sym);
      self.result.reachable_references.insert(ref_id);
    }
    self.activate_symbol(sym);
  }

  fn visit_expression(&mut self, it: &Expression<'ast>) {
    let _ = self.visit_expr_for_outcome(it);
  }

  fn visit_chain_expression(&mut self, it: &ast::ChainExpression<'ast>) {
    let _ = self.visit_chain_element(&it.expression);
  }

  fn visit_call_expression(&mut self, it: &ast::CallExpression<'ast>) {
    let callee_out = self.visit_expr_for_outcome(&it.callee);
    if callee_out == ExprOutcome::Throws || self.visit_arguments_for_throw(&it.arguments) {
      return;
    }
    if is_direct_eval_call(it, self.scoping) && self.can_eval_args_supply_code(&it.arguments) {
      self.record_reachable_eval();
    }
  }

  fn visit_function(&mut self, it: &ast::Function<'ast>, _flags: ScopeFlags) {
    let scope_id = it.scope_id.get();
    self.scope_stack.push(scope_id);
    if let Some(id) = &it.id {
      self.visit_binding_identifier(id);
    }
    if let Some(sid) = scope_id {
      let mut param_symbols = collect_param_symbols(&it.params);
      if it.is_expression()
        && let Some(id) = &it.id
        && let Some(sym) = id.symbol_id.get()
      {
        param_symbols.push(sym);
      }
      self.push_shadow_frame_for_symbols(&param_symbols);
      self.visit_formal_parameters(&it.params);
      if let Some(body) = &it.body {
        self.push_shadow_frame_for_scope(Some(sid));
        self.visit_function_body(body);
        self.pop_shadow_frame();
      }
      self.pop_shadow_frame();
    } else {
      self.visit_formal_parameters(&it.params);
      if let Some(body) = &it.body {
        self.visit_function_body(body);
      }
    }
    self.scope_stack.pop();
  }

  fn visit_arrow_function_expression(&mut self, it: &ast::ArrowFunctionExpression<'ast>) {
    let scope_id = it.scope_id.get();
    self.scope_stack.push(scope_id);
    if let Some(sid) = scope_id {
      let param_symbols = collect_param_symbols(&it.params);
      self.push_shadow_frame_for_symbols(&param_symbols);
      self.visit_formal_parameters(&it.params);
      self.push_shadow_frame_for_scope(Some(sid));
      self.visit_arrow_function_body(&it.body);
      self.pop_shadow_frame();
      self.pop_shadow_frame();
    } else {
      self.visit_formal_parameters(&it.params);
      self.visit_arrow_function_body(&it.body);
    }
    self.scope_stack.pop();
  }

  fn visit_function_body(&mut self, it: &ast::FunctionBody<'ast>) {
    self.visit_statement_list(&it.statements, false);
  }

  fn visit_block_statement(&mut self, it: &ast::BlockStatement<'ast>) {
    self.enter_scope(ScopeFlags::empty(), &it.scope_id);
    self.visit_statement_list(&it.body, false);
    self.leave_scope();
  }

  fn visit_static_block(&mut self, it: &ast::StaticBlock<'ast>) {
    self.enter_scope(ScopeFlags::ClassStaticBlock, &it.scope_id);
    self.visit_statement_list(&it.body, false);
    self.leave_scope();
  }

  fn visit_try_statement(&mut self, it: &ast::TryStatement<'ast>) {
    self.visit_try_for_flow(it);
  }

  fn visit_switch_statement(&mut self, it: &ast::SwitchStatement<'ast>) {
    self.visit_switch_for_flow(it);
  }

  fn visit_if_statement(&mut self, it: &ast::IfStatement<'ast>) {
    self.visit_expression(&it.test);
    match self.const_truthiness(&it.test) {
      Some(true) => self.visit_statement(&it.consequent),
      Some(false) => {
        if let Some(alt) = &it.alternate {
          self.visit_statement(alt);
        }
      }
      None => {
        self.visit_statement(&it.consequent);
        if let Some(alt) = &it.alternate {
          self.visit_statement(alt);
        }
      }
    }
  }

  fn visit_conditional_expression(&mut self, it: &ast::ConditionalExpression<'ast>) {
    self.visit_expression(&it.test);
    match self.const_truthiness(&it.test) {
      Some(true) => self.visit_expression(&it.consequent),
      Some(false) => self.visit_expression(&it.alternate),
      None => {
        self.visit_expression(&it.consequent);
        self.visit_expression(&it.alternate);
      }
    }
  }

  fn visit_logical_expression(&mut self, it: &ast::LogicalExpression<'ast>) {
    self.visit_expression(&it.left);
    if self.logical_executes_rhs(it) != Some(false) {
      self.visit_expression(&it.right);
    }
  }

  fn visit_labeled_statement(&mut self, it: &ast::LabeledStatement<'ast>) {
    self.visit_labeled_for_flow(it);
  }

  fn visit_while_statement(&mut self, it: &ast::WhileStatement<'ast>) {
    self.visit_while_for_flow(it, &[]);
  }

  fn visit_do_while_statement(&mut self, it: &ast::DoWhileStatement<'ast>) {
    self.visit_do_while_for_flow(it, &[]);
  }

  fn visit_for_statement(&mut self, it: &ast::ForStatement<'ast>) {
    self.visit_for_for_flow(it, &[]);
  }

  fn visit_for_in_statement(&mut self, it: &ast::ForInStatement<'ast>) {
    self.visit_for_in_for_flow(it, &[]);
  }

  fn visit_for_of_statement(&mut self, it: &ast::ForOfStatement<'ast>) {
    self.visit_for_of_for_flow(it, &[]);
  }
}

/// JavaScript strict equality (`===`) on primitive `ConstantValue`s (IEEE-754 f64 `==` already
/// treats `NaN === NaN` as `false` and `-0 === +0` as `true`).
fn constant_strict_eq(a: &ConstantValue, b: &ConstantValue) -> bool {
  match (a, b) {
    (ConstantValue::Number(x), ConstantValue::Number(y)) => x == y,
    (ConstantValue::String(x), ConstantValue::String(y)) => x == y,
    (ConstantValue::Boolean(x), ConstantValue::Boolean(y)) => x == y,
    (ConstantValue::BigInt(x), ConstantValue::BigInt(y)) => x == y,
    (ConstantValue::Null, ConstantValue::Null)
    | (ConstantValue::Undefined, ConstantValue::Undefined) => true,
    _ => false,
  }
}

fn is_direct_eval_call(call: &ast::CallExpression<'_>, scoping: &Scoping) -> bool {
  if call.optional {
    return false;
  }
  let Expression::Identifier(ident) = call.callee.without_parentheses() else {
    return false;
  };
  ident.name == "eval" && ident.is_global_reference(scoping)
}

fn collect_param_symbols(params: &ast::FormalParameters<'_>) -> SmallVec<[SymbolId; 4]> {
  let mut symbols = SmallVec::new();
  for item in &params.items {
    for ident in item.pattern.get_binding_identifiers() {
      if let Some(sym) = ident.symbol_id.get() {
        symbols.push(sym);
      }
    }
  }
  if let Some(rest) = &params.rest {
    for ident in rest.rest.argument.get_binding_identifiers() {
      if let Some(sym) = ident.symbol_id.get() {
        symbols.push(sym);
      }
    }
  }
  symbols
}

fn unwrap_fresh_literal<'b, 'ast>(mut expr: &'b Expression<'ast>) -> Option<&'b Expression<'ast>> {
  loop {
    match expr {
      Expression::ParenthesizedExpression(p) => expr = &p.expression,
      Expression::SequenceExpression(seq) => expr = seq.expressions.last()?,
      _ => return Some(expr),
    }
  }
}

fn static_property_name<'a>(key: &'a ast::PropertyKey<'_>) -> Option<Cow<'a, str>> {
  match key {
    ast::PropertyKey::StaticIdentifier(id) if id.name != "__proto__" => {
      Some(Cow::Borrowed(id.name.as_str()))
    }
    ast::PropertyKey::StaticStringLiteral(s) | ast::PropertyKey::StringLiteral(s) => {
      s.value.as_str().filter(|&v| v != "__proto__").map(Cow::Borrowed)
    }
    ast::PropertyKey::StaticNumericLiteral(n) | ast::PropertyKey::NumericLiteral(n)
      if n.value.is_finite() && n.value.fract() == 0.0 && n.value.abs() < 1e15 =>
    {
      #[expect(clippy::cast_possible_truncation)]
      let int_val = if n.value == 0.0 { 0_i64 } else { n.value as i64 };
      Some(Cow::Owned(int_val.to_string()))
    }
    ast::PropertyKey::StaticBigIntLiteral(b) | ast::PropertyKey::BigIntLiteral(b) => {
      Some(Cow::Borrowed(b.value.as_str()))
    }
    _ => None,
  }
}

fn is_pure_class(cls: &ast::Class<'_>) -> bool {
  if !cls.decorators.is_empty() || cls.heritage.is_some() {
    return false;
  }
  cls.body.body.iter().all(|elem| match elem {
    ast::ClassElement::MethodDefinition(m) => !m.key.is_computed() && m.decorators.is_empty(),
    ast::ClassElement::PropertyDefinition(p) => {
      !p.r#static && !p.key.is_computed() && p.decorators.is_empty()
    }
    ast::ClassElement::AccessorProperty(p) => {
      !p.r#static && !p.key.is_computed() && p.decorators.is_empty()
    }
    ast::ClassElement::StaticBlock(_) | ast::ClassElement::TSIndexSignature(_) => false,
  })
}

fn is_pure_deferrable_init(
  expr: &Expression<'_>,
  scoping: &Scoping,
  candidate_read_symbols: &FxHashSet<SymbolId>,
) -> bool {
  match expr.without_parentheses() {
    Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => true,
    Expression::ClassExpression(cls) => is_pure_class(cls),
    Expression::Identifier(ident) => ident
      .reference_id
      .get()
      .and_then(|ref_id| scoping.get_reference(ref_id).symbol_id())
      .is_some_and(|sym| candidate_read_symbols.contains(&sym)),
    _ => false,
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use oxc::{parser::Parser, semantic::SemanticBuilder, span::SourceType};

  fn analyze(code: &str, read_names: &[&str], eval_names: &[&str]) -> (Vec<String>, Vec<String>) {
    let allocator = Allocator::default();
    let program = Parser::new(&allocator, code, SourceType::mjs()).parse().program;
    let scoping = SemanticBuilder::new().build(&program).semantic.into_scoping();
    let read_syms: FxHashSet<SymbolId> =
      read_names.iter().filter_map(|name| scoping.get_root_binding((*name).into())).collect();
    let eval_syms: FxHashSet<SymbolId> =
      eval_names.iter().filter_map(|name| scoping.get_root_binding((*name).into())).collect();
    let res = analyze_module_reachable_exposure(
      &allocator, &program, &scoping, &read_syms, &eval_syms, None,
    );
    let mut reads: Vec<String> =
      res.reachable_reads.iter().map(|s| scoping.symbol_name(*s).to_string()).collect();
    let mut evals: Vec<String> =
      res.reachable_eval_visible.iter().map(|s| scoping.symbol_name(*s).to_string()).collect();
    reads.sort();
    evals.sort();
    (reads, evals)
  }

  #[test]
  fn eval_respects_lexical_shadowing() {
    let code = r"
      import d, * as ns from './dep.cjs';
      function check(ns) { return eval('6 * 7'); }
      console.log(check(41));
      export function readDefault() { return d; }
    ";
    let (reads, evals) = analyze(code, &["d", "ns"], &["d", "ns"]);
    assert_eq!(reads, vec!["d"]);
    assert_eq!(evals, vec!["d"]);
  }

  #[test]
  fn eval_respects_block_catch_var_fn_class_shadowing() {
    let code = r"
      import d, * as ns from './dep.cjs';
      export function a() { { const ns = 1; eval('1'); } }
      export function b() { try { globalThis.mayThrow(); } catch (ns) { eval('2'); } }
      export function c() { eval('3'); var ns = 1; }
      export const f = function ns() { return eval('4'); };
      export const C = class ns { m() { return eval('5'); } };
      export function g({ x: ns }) { return eval('6'); }
      export function h(...ns) { return eval('7'); }
      export function readDefault() { return d; }
    ";
    let (reads, evals) = analyze(code, &["ns"], &["ns"]);
    assert_eq!(reads, Vec::<String>::new());
    assert_eq!(evals, Vec::<String>::new());
  }

  #[test]
  fn eval_in_default_param_sees_outer_binding_despite_body_var() {
    let code = r"
      import d, * as ns from './dep.cjs';
      export function f(a = eval('ns')) { var ns = 1; return a; }
      export function readDefault() { return d; }
    ";
    let (_, evals) = analyze(code, &["ns"], &["ns"]);
    assert_eq!(evals, vec!["ns"]);

    let nested_arrow = r"
      import d, * as ns from './dep.cjs';
      export function f(a = () => eval('ns')) { var ns = 1; return a(); }
    ";
    let (_, evals) = analyze(nested_arrow, &["ns"], &["ns"]);
    assert_eq!(evals, vec!["ns"]);

    let shadowed_by_param = r"
      import d, * as ns from './dep.cjs';
      export function f(ns, a = eval('6 * 7')) { return a; }
    ";
    let (_, evals) = analyze(shadowed_by_param, &["ns"], &["ns"]);
    assert_eq!(evals, Vec::<String>::new());
  }

  #[test]
  fn indirect_and_shadowed_eval_do_not_expose() {
    let code = r"
      import d, * as ns from './dep.cjs';
      export function run() {
        (0, eval)('ns');
        eval?.('ns');
        globalThis.eval('ns');
        { const eval = () => 1; eval('ns'); }
        return d;
      }
    ";
    let (reads, evals) = analyze(code, &["ns"], &["ns"]);
    assert_eq!(reads, Vec::<String>::new());
    assert_eq!(evals, Vec::<String>::new());

    let paren_direct = r"
      import d, * as ns from './dep.cjs';
      export function run() { return (eval)('ns'); }
    ";
    let (_, evals) = analyze(paren_direct, &["ns"], &["ns"]);
    assert_eq!(evals, vec!["ns"]);
  }

  #[test]
  fn non_string_eval_args_do_not_expose_but_argument_reads_still_do() {
    let non_string_code = r"
      import d, * as ns from './dep.cjs';
      const NUM = 42;
      export function run() {
        eval();
        eval(42);
        eval(NUM);
        eval(true);
        eval(null);
        eval(undefined);
        eval(1n);
        eval({});
        eval([]);
        eval(/re/);
        eval(1 + 2);
        eval(!'ns');
        eval(void 'ns');
        eval((0, 42));
        return d;
      }
    ";
    let (reads, evals) = analyze(non_string_code, &["ns"], &["ns"]);
    assert_eq!(reads, Vec::<String>::new());
    assert_eq!(evals, Vec::<String>::new());

    // Passing `ns` directly as a non-string arg still exposes `ns` via argument read.
    let direct_arg_read = r"
      import d, * as ns from './dep.cjs';
      export function run() { return eval(ns); }
    ";
    let (reads, evals) = analyze(direct_arg_read, &["ns"], &["ns"]);
    assert_eq!(reads, vec!["ns"]);
    assert_eq!(evals, Vec::<String>::new());

    // Dynamic / string / template / spread args still expose visible bindings.
    for code in [
      "import d, * as ns from './dep.cjs'; export const x = eval('40 + 2');",
      "import d, * as ns from './dep.cjs'; export const x = eval(`40 + 2`);",
      "import d, * as ns from './dep.cjs'; export const f = (s) => eval(s);",
      "import d, * as ns from './dep.cjs'; export const f = (a) => eval(...a);",
      "import d, * as ns from './dep.cjs'; export const f = (s) => eval(typeof s);",
    ] {
      let (_, evals) = analyze(code, &["ns"], &["ns"]);
      assert_eq!(evals, vec!["ns"], "expected eval exposure in: {code}");
    }
  }

  #[test]
  fn eval_activates_unshadowed_helper_that_reads_ns() {
    let code = r"
      import d, * as ns from './dep.cjs';
      outer(1);
      function outer(ns) { return eval('helper()'); }
      function helper() { return ns; }
      export function readDefault() { return d; }
    ";
    let (reads, evals) = analyze(code, &["ns"], &["ns"]);
    assert_eq!(reads, vec!["ns"]);
    assert_eq!(evals, Vec::<String>::new());
  }

  #[test]
  fn ignores_unreachable_branches_nested_dead_fns_labeled_returns_and_const_switch() {
    let code = r"
      import d, * as ns from './dep.cjs';
      const FLAG = false;
      if (false) console.log(ns.value);
      if (true) {} else console.log(ns.value);
      if (FLAG) console.log(ns.value);
      false && console.log(ns.value);
      true || console.log(ns.value);
      1 ?? console.log(ns.value);
      const x = false ? ns.value : d;
      while (false) console.log(ns.value);
      for (; false; ) console.log(ns.value);
      if (false) eval('ns');
      switch (0) { case 1: console.log(ns.value); }
      switch (0) { case 0: break; default: console.log(ns.value); }
      switch (0) { case 0: break; case ns.value: break; }
      function unused() { return ns.value; }
      const unusedArrow = () => ns.value;
      const unusedAlias = ns;
      class Unused { m() { return ns.value; } }
      export function readDefault() {
        function unusedNested() { return ns.value; }
        const unusedNestedArrow = () => ns.value;
        block: {
          return x;
        }
        console.log(ns.value);
      }
      export function switchReturn() {
        switch (0) {
          case 0: return d;
        }
        console.log(ns.value);
      }
      export function loopBreak() {
        for (; true; console.log(ns.value)) { break; }
        do { break; } while (console.log(ns.value));
        outer: while (globalThis.cond) {
          for (; true; console.log(ns.value)) { continue outer; }
          do { continue outer; } while (console.log(ns.value));
        }
        return d;
      }
      export function optionalAndTry() {
        const sink = null;
        sink?.(console.log(ns.value));
        sink?.a.b(console.log(ns.value));
        sink?.[console.log(ns.value)];
        (sink?.a)?.(console.log(ns.value));
        undefined?.(console.log(ns.value));
        (void 0)?.(console.log(ns.value));
        try {} catch { console.log(ns.value); }
        try { const x = 1; } catch { console.log(ns.value); }
        try { if (false) throw 1; } catch { console.log(ns.value); }
        try { return 1; } catch { console.log(ns.value); }
      }
      export function throwingChainsAndExprs() {
        const sink = null;
        try { (sink?.a).b?.(console.log(ns.value)); } catch {}
        try { (sink?.a).b(console.log(ns.value)); } catch {}
        try { 0?.(1)[console.log(ns.value)]; } catch {}
        try { 0(1)[console.log(ns.value)]; } catch {}
        try { null.a[console.log(ns.value)]; } catch {}
        try { (sink?.a).b; console.log(ns.value); } catch {}
        try { globalThis.fn?.(...null, console.log(ns.value)); } catch {}
        for (const k in null) { console.log(ns.value); }
        try { for (const k of null) { console.log(ns.value); } } catch {}
        let targetObj = {};
        let assigned;
        try { [targetObj[console.log(ns.value)]] = null; } catch {}
        try { ({ [console.log(ns.value)]: assigned } = null); } catch {}
        try { ({ [console.log(ns.value)]: assigned } = null.a); } catch {}
        try { ({ [null.a]: assigned, [console.log(ns.value)]: assigned } = {}); } catch {}
        try { const { [null.a]: x, [console.log(ns.value)]: y } = {}; } catch {}
        (assigned = null)?.(console.log(ns.value));
        (assigned = null) && console.log(ns.value);
        if (assigned = null) { console.log(ns.value); }
        try { (assigned = 0)?.(1)[console.log(ns.value)]; } catch {}
        try { const [...{ [null.slot]: first, [console.log(ns.value)]: second }] = []; } catch {}
        try { const [...{ [null.slot]: first }] = [], later = console.log(ns.value); } catch {}
        ({ item: assigned = console.log(ns.value) } = { item: 0 });
        ({ assigned = console.log(ns.value) } = { assigned: null });
        const { item: boundDefined = console.log(ns.value) } = { item: 0 };
        const { a: { b = console.log(ns.value) } = console.log(ns.value) } = { a: { b: 0 } };
        const [arrDefined = console.log(ns.value)] = [0];
        ([assigned = console.log(ns.value)] = [0]);
        try { const { a: { [console.log(ns.value)]: nestedNull } = {} } = { a: null }; } catch {}
        return d;
      }
    ";
    let (reads, evals) = analyze(code, &["ns"], &["ns"]);
    assert_eq!(reads, Vec::<String>::new());
    assert_eq!(evals, Vec::<String>::new());
  }

  #[test]
  fn eval_refreshes_deferred_visibility_when_new_helper_is_registered() {
    let code = r"
      import d, * as ns from './dep.cjs';
      function shadowedTop() { return ns.value; }
      export function run() {
        const early = () => 1;
        {
          let ns, shadowedTop;
          eval('1 + 1');
        }
        const late = () => ns.value;
        {
          let ns, shadowedTop;
          eval('late()');
        }
        return d;
      }
    ";
    let (reads, evals) = analyze(code, &["ns"], &["ns"]);
    assert_eq!(reads, vec!["ns"]);
    assert_eq!(evals, Vec::<String>::new());

    // Control without `late`: `shadowedTop` remains shadowed at both evals so `ns` stays unexposed.
    let control = r"
      import d, * as ns from './dep.cjs';
      function shadowedTop() { return ns.value; }
      export function run() {
        const early = () => 1;
        {
          let ns, shadowedTop;
          eval('1 + 1');
        }
        {
          let ns, shadowedTop;
          eval('2 + 2');
        }
        return d;
      }
    ";
    let (control_reads, control_evals) = analyze(control, &["ns"], &["ns"]);
    assert_eq!(control_reads, Vec::<String>::new());
    assert_eq!(control_evals, Vec::<String>::new());
  }

  #[test]
  fn preserves_reachable_branches_switch_fallthrough_finally_labels_and_hoisted_fns() {
    let cases = [
      "import d, * as ns from './dep.cjs'; if (false) {} else console.log(ns.value);",
      "import d, * as ns from './dep.cjs'; export function f() { return h(); function h() { return ns; } }",
      "import d, * as ns from './dep.cjs'; export function f() { try { return d; } finally { console.log(ns); } }",
      "import d, * as ns from './dep.cjs'; export function f() { lbl: { break lbl; } console.log(ns); }",
      "import d, * as ns from './dep.cjs'; export function f() { outer: { inner: { break outer; } return d; } console.log(ns); }",
      "import d, * as ns from './dep.cjs'; function h() { return ns; } export { h };",
      "import d, * as ns from './dep.cjs'; const alias = ns; export function f() { return alias; }",
      "import d, * as ns from './dep.cjs'; switch (0) { case 0: case 1: console.log(ns.value); }",
      "import d, * as ns from './dep.cjs'; switch (0) { case 1: break; default: console.log(ns.value); }",
      "import d, * as ns from './dep.cjs'; switch (0) { case ns.value: break; }",
      "import d, * as ns from './dep.cjs'; switch (0) { case 0: h(); break; case 1: function h() { return ns; } }",
      "import d, * as ns from './dep.cjs'; export function f() { switch (0) { case 0: break; } console.log(ns); }",
      "import d, * as ns from './dep.cjs'; for (let i = 0; i < 1; console.log(ns.value)) { if (globalThis.c) continue; break; }",
      "import d, * as ns from './dep.cjs'; do { if (globalThis.c) continue; break; } while (console.log(ns.value));",
      "import d, * as ns from './dep.cjs'; outer: for (; true; console.log(ns.value)) { while (true) { continue outer; } }",
      "import d, * as ns from './dep.cjs'; outer: do { if (globalThis.c) continue outer; break; } while (console.log(ns.value));",
      "import d, * as ns from './dep.cjs'; const sink = globalThis.fn; sink?.(console.log(ns.value));",
      "import d, * as ns from './dep.cjs'; const sink = 0; sink?.(console.log(ns.value));",
      "import d, * as ns from './dep.cjs'; const sink = null; (sink?.a)(console.log(ns.value));",
      "import d, * as ns from './dep.cjs'; const sink = null; sink[console.log(ns.value)]?.a;",
      "import d, * as ns from './dep.cjs'; 0?.(console.log(ns.value))[0];",
      "import d, * as ns from './dep.cjs'; const sink = null; sink?.a.b(0); console.log(ns.value);",
      "import d, * as ns from './dep.cjs'; const obj = { a: { b: globalThis.fn } }; (obj?.a).b?.(console.log(ns.value));",
      "import d, * as ns from './dep.cjs'; null.a = console.log(ns.value);",
      "import d, * as ns from './dep.cjs'; const sink = null; try { (sink?.a).b; } catch { console.log(ns.value); }",
      "import d, * as ns from './dep.cjs'; let x; ({ [console.log(ns.value)]: x } = 0);",
      "import d, * as ns from './dep.cjs'; const obj = {}; [obj[console.log(ns.value)]] = [1];",
      "import d, * as ns from './dep.cjs'; const obj = {}; obj[console.log(ns.value)] = null;",
      "import d, * as ns from './dep.cjs'; let s; (s = globalThis.fn)?.(console.log(ns.value));",
      "import d, * as ns from './dep.cjs'; let x; try { ({ [console.log(ns.value)]: x } = {}); } catch {}",
      "import d, * as ns from './dep.cjs'; let t; ({ item: t = console.log(ns.value) } = { item: undefined });",
      "import d, * as ns from './dep.cjs'; const { item: t = console.log(ns.value) } = {};",
      "import d, * as ns from './dep.cjs'; const { item: t = console.log(ns.value) } = { item: 0, ...globalThis.ext };",
      "import d, * as ns from './dep.cjs'; const { a, item: t = console.log(ns.value) } = { get a() { delete this.item; return 1; }, item: 0 };",
      "import d, * as ns from './dep.cjs'; const [a = console.log(ns.value)] = [undefined];",
      "import d, * as ns from './dep.cjs'; const [a = console.log(ns.value)] = [];",
      "import d, * as ns from './dep.cjs'; const [...{ [console.log(ns.value)]: first }] = [];",
      "import d, * as ns from './dep.cjs'; let saved; let a, item; ({ [(delete saved.item, 'a')]: a, item = console.log(ns.value) } = (saved = { a: 1, item: 0 }));",
      "import d, * as ns from './dep.cjs'; try { globalThis.mayThrow(); } catch { console.log(ns.value); }",
      "import d, * as ns from './dep.cjs'; try { return unknownId; } catch { console.log(ns.value); }",
      "import d, * as ns from './dep.cjs'; export function f() { try { return d; } catch { console.log(ns.value); } }",
      "import d, * as ns from './dep.cjs'; try {} catch {} finally { console.log(ns.value); }",
      "import d, * as ns from './dep.cjs'; export function f(a = (() => { function h() { return ns.value; } return eval('h()'); })()) { let h = 1; return a; }",
    ];
    for code in cases {
      let (reads, _) = analyze(code, &["ns"], &["ns"]);
      assert_eq!(reads, vec!["ns"], "expected ns reachable in: {code}");
    }

    let eval_chain = "import d, * as ns from './dep.cjs'; eval('ns')?.foo;";
    let (_, evals) = analyze(eval_chain, &["ns"], &["ns"]);
    assert_eq!(evals, vec!["ns"]);

    let reshadowed = r"
      import d, * as ns from './dep.cjs';
      function h0() { return ns.value; }
      function h1() { return ns.value; }
      export function run() {
        let ns, h0, h1;
        { let h0 = 1; eval('1 + 1'); }
        { let h0 = 2; eval('1 + 1'); }
        return d;
      }
    ";
    let (reads, evals) = analyze(reshadowed, &["ns"], &["ns"]);
    assert_eq!(reads, Vec::<String>::new());
    assert_eq!(evals, Vec::<String>::new());
  }
}
