use std::cell::Cell;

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
/// `while (false)`, `for (; false; )`, nonmatching constant `switch` cases, statements after
/// unconditional control-flow exits including labeled `return`/`throw` while preserving hoisted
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

  let candidate_eval_names: FxHashSet<&str> =
    candidate_eval_symbols.iter().map(|&sym| scoping.symbol_name(sym)).collect();
  let remaining_eval_candidates: Vec<SymbolId> = candidate_eval_symbols.iter().copied().collect();

  let mut analyzer = ReachableExposureAnalyzer {
    allocator,
    scoping,
    candidate_read_symbols,
    candidate_eval_names,
    remaining_eval_candidates,
    canonical_eval_scope_cache: FxHashMap::default(),
    checked_candidate_eval_scopes: FxHashSet::default(),
    exported_root_symbols,
    namespace_import_symbols,
    local_constants,
    override_constant_value,
    scope_stack: vec![Some(scoping.root_scope_id())],
    param_scopes: Vec::new(),
    activated_symbols: FxHashSet::default(),
    deferred_sym_scope: FxHashMap::default(),
    deferred_syms_by_scope: FxHashMap::default(),
    deferred_scope_version: FxHashMap::default(),
    canonical_ancestor_shadow_cache: FxHashMap::default(),
    checked_deferred_eval_scopes: FxHashMap::default(),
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

#[derive(Clone)]
struct ParamScope {
  scope_id: ScopeId,
  /// Bindings declared in the parameter list (and a named function expression's own id),
  /// which shadow outer bindings inside parameter initializers; body `var`/`let`/`const`
  /// declarations share `scope_id` in oxc's scope tree but are not visible during parameter
  /// initialization per ECMA-262.
  param_symbols: SmallVec<[SymbolId; 4]>,
}

enum DeferredDecl<'b, 'ast> {
  Function(&'b ast::Function<'ast>),
  Class(&'b ast::Class<'ast>),
  Expr(&'b ast::Expression<'ast>),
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
  /// Binding names of `candidate_eval_symbols`, used to collapse equivalent eval scopes in O(1).
  candidate_eval_names: FxHashSet<&'a str>,
  /// Candidate eval symbols not yet proven visible; shrunk as symbols become exposed so repeated
  /// eval calls never re-check already-exposed symbols.
  remaining_eval_candidates: Vec<SymbolId>,
  /// Memoized nearest ancestor scope that actually shadows at least one candidate eval name (or
  /// root scope when none do), sharing visibility checks across equivalent lexical scopes.
  canonical_eval_scope_cache: FxHashMap<ScopeId, ScopeId>,
  checked_candidate_eval_scopes: FxHashSet<ScopeId>,
  exported_root_symbols: FxHashSet<SymbolId>,
  /// Root `SymbolId`s bound by `import * as ns` (always objects, never strings).
  namespace_import_symbols: FxHashSet<SymbolId>,
  local_constants: FxHashMap<SymbolId, ConstExportMeta>,
  override_constant_value: Option<&'c dyn Fn(ReferenceId) -> Option<&'c ConstantValue>>,
  scope_stack: Vec<Option<ScopeId>>,
  param_scopes: Vec<ParamScope>,
  activated_symbols: FxHashSet<SymbolId>,
  /// Maps each currently deferred symbol to the `ScopeId` whose stack frame owns its AST nodes.
  deferred_sym_scope: FxHashMap<SymbolId, ScopeId>,
  /// Currently deferred symbols indexed by declaring `ScopeId`, so direct `eval` only inspects
  /// ancestor scopes instead of scanning every deferred declaration in the module.
  deferred_syms_by_scope: FxHashMap<ScopeId, Vec<SymbolId>>,
  /// Per-scope monotonic counter incremented whenever a new deferred declaration is registered in
  /// that scope, used to invalidate cached deferred-eval scans when the deferred set grows.
  deferred_scope_version: FxHashMap<ScopeId, u64>,
  /// Memoized nearest scope between `eval_scope` and `ancestor_scope` (inclusive of `ancestor_scope`)
  /// that binds any name declared in `ancestor_scope`. Depends only on immutable `scoping`.
  canonical_ancestor_shadow_cache: FxHashMap<(ScopeId, ScopeId), ScopeId>,
  /// Last `deferred_scope_version[ancestor]` checked for `(canonical_shadow_scope, ancestor)` so
  /// repeated evals in equivalent lexical environments skip re-scanning shadowed deferred helpers.
  checked_deferred_eval_scopes: FxHashMap<(ScopeId, ScopeId), u64>,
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

  fn canonical_eval_scope(&mut self, scope_id: ScopeId) -> ScopeId {
    if let Some(&cached) = self.canonical_eval_scope_cache.get(&scope_id) {
      return cached;
    }
    let mut chain: SmallVec<[ScopeId; 8]> = SmallVec::new();
    let mut cur = scope_id;
    let resolved = loop {
      if let Some(&cached) = self.canonical_eval_scope_cache.get(&cur) {
        break cached;
      }
      let Some(parent) = self.scoping.scope_parent_id(cur) else {
        break cur;
      };
      let shadows_candidate = self
        .scoping
        .get_bindings(cur)
        .keys()
        .any(|name| self.candidate_eval_names.contains(name.as_str()));
      if shadows_candidate {
        break cur;
      }
      chain.push(cur);
      cur = parent;
    };
    self.canonical_eval_scope_cache.insert(cur, resolved);
    for id in chain {
      self.canonical_eval_scope_cache.insert(id, resolved);
    }
    resolved
  }

  fn activate_symbol(&mut self, sym: SymbolId) {
    if self.activated_symbols.insert(sym)
      && let Some(owner_scope) = self.deferred_sym_scope.remove(&sym)
    {
      self.pending_activations_by_scope.entry(owner_scope).or_default().push(sym);
    }
  }

  fn canonical_shadow_scope_for_ancestor(
    &mut self,
    scope_id: ScopeId,
    ancestor: ScopeId,
  ) -> ScopeId {
    if scope_id == ancestor {
      return ancestor;
    }
    if let Some(&cached) = self.canonical_ancestor_shadow_cache.get(&(scope_id, ancestor)) {
      return cached;
    }
    let mut chain: SmallVec<[ScopeId; 8]> = SmallVec::new();
    let mut cur = scope_id;
    let resolved = loop {
      if cur == ancestor {
        break ancestor;
      }
      if let Some(&cached) = self.canonical_ancestor_shadow_cache.get(&(cur, ancestor)) {
        break cached;
      }
      let shadows_ancestor = self
        .scoping
        .get_bindings(cur)
        .keys()
        .any(|name| self.scoping.get_binding(ancestor, *name).is_some());
      if shadows_ancestor {
        break cur;
      }
      let Some(parent) = self.scoping.scope_parent_id(cur) else {
        break ancestor;
      };
      chain.push(cur);
      cur = parent;
    };
    self.canonical_ancestor_shadow_cache.insert((cur, ancestor), resolved);
    for id in chain {
      self.canonical_ancestor_shadow_cache.insert((id, ancestor), resolved);
    }
    resolved
  }

  fn record_reachable_eval(&mut self) {
    let scope_id = self.current_scope_id();
    if !self.remaining_eval_candidates.is_empty() {
      if self.param_scopes.is_empty() {
        let canon = self.canonical_eval_scope(scope_id);
        if self.checked_candidate_eval_scopes.insert(canon) {
          let scoping = self.scoping;
          let result = &mut self.result.reachable_eval_visible;
          self.remaining_eval_candidates.retain(|&sym| {
            if is_binding_visible_at_scope(scoping, canon, &[], sym) {
              result.insert(sym);
              false
            } else {
              true
            }
          });
        }
      } else {
        let scoping = self.scoping;
        let param_scopes = &self.param_scopes;
        let result = &mut self.result.reachable_eval_visible;
        self.remaining_eval_candidates.retain(|&sym| {
          if is_binding_visible_at_scope(scoping, scope_id, param_scopes, sym) {
            result.insert(sym);
            false
          } else {
            true
          }
        });
      }
    }

    // Activate deferred declarations in ancestor scopes of `scope_id`, reusing prior scans for
    // equivalent lexical environments while the ancestor's deferred set is unchanged.
    let mut to_activate: SmallVec<[SymbolId; 4]> = SmallVec::new();
    let mut cur = Some(scope_id);
    while let Some(s) = cur {
      let has_deferred = self.deferred_syms_by_scope.get(&s).is_some_and(|syms| !syms.is_empty());
      if has_deferred {
        if self.param_scopes.is_empty() {
          let eff = self.canonical_shadow_scope_for_ancestor(scope_id, s);
          let version = self.deferred_scope_version.get(&s).copied().unwrap_or(0);
          if self.checked_deferred_eval_scopes.get(&(eff, s)).copied() != Some(version) {
            if let Some(syms) = self.deferred_syms_by_scope.get_mut(&s) {
              if eff == s {
                to_activate.extend(syms.drain(..));
              } else {
                let scoping = self.scoping;
                syms.retain(|&sym| {
                  if is_binding_visible_at_scope(scoping, eff, &[], sym) {
                    to_activate.push(sym);
                    false
                  } else {
                    true
                  }
                });
              }
            }
            self.checked_deferred_eval_scopes.insert((eff, s), version);
          }
        } else if let Some(syms) = self.deferred_syms_by_scope.get_mut(&s) {
          let scoping = self.scoping;
          let param_scopes = &self.param_scopes;
          syms.retain(|&sym| {
            if is_binding_visible_at_scope(scoping, scope_id, param_scopes, sym) {
              to_activate.push(sym);
              false
            } else {
              true
            }
          });
        }
      }
      cur = self.scoping.scope_parent_id(s);
    }
    for sym in to_activate {
      self.activate_symbol(sym);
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
      self.deferred_syms_by_scope.entry(scope).or_default().push(sym);
      *self.deferred_scope_version.entry(scope).or_insert(0) += 1;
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
    }
    self.deferred_syms_by_scope.remove(&scope);
    self.deferred_scope_version.remove(&scope);
    self.pending_activations_by_scope.remove(&scope);
  }

  fn can_defer_in_scope(&self, sym: SymbolId, scope: ScopeId, is_program_body: bool) -> bool {
    self.param_scopes.is_empty()
      && self.scoping.symbol_scope_id(sym) == scope
      && !(is_program_body && self.exported_root_symbols.contains(&sym))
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
              self.visit_declaration(&export_decl.declaration);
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
      Statement::IfStatement(if_stmt) => {
        self.visit_expression(&if_stmt.test);
        match self.const_truthiness(&if_stmt.test) {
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
      Statement::TryStatement(try_stmt) => {
        self.enter_scope(ScopeFlags::empty(), &try_stmt.block.scope_id);
        let block_out = self.visit_statement_list(&try_stmt.block.body, false);
        self.leave_scope();

        let try_or_catch = if let Some(handler) = &try_stmt.handler {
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
        self.visit_var_decl_with_defer(var_decl, scope, is_program_body, local_deferred);
        FlowOutcome::normal()
      }
      _ => {
        self.visit_statement(stmt);
        FlowOutcome::normal()
      }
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
    self.visit_expression(&while_stmt.test);
    match self.const_truthiness(&while_stmt.test) {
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
      self.visit_expression(&do_while.test);
      if self.const_truthiness(&do_while.test) == Some(true) {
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
      self.visit_for_statement_init(init);
    }
    if let Some(test) = &for_stmt.test {
      self.visit_expression(test);
    }
    let test_truth = for_stmt.test.as_ref().map(|t| self.const_truthiness(t));
    let out = match test_truth {
      Some(Some(false)) => FlowOutcome::normal(),
      _ => {
        let mut body_out = self.visit_stmt_for_flow(&for_stmt.body);
        let reaches_update = body_out.consume_loop_continues(loop_labels);
        if reaches_update && let Some(update) = &for_stmt.update {
          self.visit_expression(update);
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
    self.visit_for_statement_left(&for_in.left);
    self.visit_expression(&for_in.right);
    let mut body_out = self.visit_stmt_for_flow(&for_in.body);
    body_out.consume_loop_continues(loop_labels);
    self.leave_scope();
    FlowOutcome {
      falls_through: true,
      breaks_unlabeled: false,
      continues_unlabeled: false,
      breaks_labels: body_out.breaks_labels,
      continues_labels: body_out.continues_labels,
    }
  }

  fn visit_for_of_for_flow(
    &mut self,
    for_of: &ast::ForOfStatement<'ast>,
    loop_labels: &[Ident<'ast>],
  ) -> FlowOutcome<'ast> {
    self.enter_scope(ScopeFlags::empty(), &for_of.scope_id);
    self.visit_for_statement_left(&for_of.left);
    self.visit_expression(&for_of.right);
    let mut body_out = self.visit_stmt_for_flow(&for_of.body);
    body_out.consume_loop_continues(loop_labels);
    self.leave_scope();
    FlowOutcome {
      falls_through: true,
      breaks_unlabeled: false,
      continues_unlabeled: false,
      breaks_labels: body_out.breaks_labels,
      continues_labels: body_out.continues_labels,
    }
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
      Statement::VariableDeclaration(var_decl) => {
        let is_const = var_decl.kind == ast::VariableDeclarationKind::Const;
        for declarator in &var_decl.declarations {
          self.visit_variable_declarator(declarator);
          if is_const
            && let ast::BindingPattern::BindingIdentifier(ident) = &declarator.id
            && let Some(sym) = ident.symbol_id.get()
            && let Some(init) = &declarator.init
          {
            self.try_record_local_const(sym, init);
          }
        }
        FlowOutcome::normal()
      }
      _ => self.visit_reachable_stmt(stmt, scope, false, &mut empty),
    }
  }

  fn visit_switch_for_flow(
    &mut self,
    switch_stmt: &ast::SwitchStatement<'ast>,
  ) -> FlowOutcome<'ast> {
    self.visit_expression(&switch_stmt.discriminant);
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
      self.visit_expression(test);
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
  ) {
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
      self.visit_variable_declarator(declarator);
      if !is_program_body
        && is_const
        && let ast::BindingPattern::BindingIdentifier(ident) = &declarator.id
        && let Some(sym) = ident.symbol_id.get()
        && let Some(init) = &declarator.init
      {
        self.try_record_local_const(sym, init);
      }
    }
  }
}

impl<'ast> VisitJs<'ast> for ReachableExposureAnalyzer<'_, '_, 'ast> {
  fn enter_scope(&mut self, _flags: ScopeFlags, scope_id: &Cell<Option<ScopeId>>) {
    self.scope_stack.push(scope_id.get());
  }

  fn leave_scope(&mut self) {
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

  fn visit_call_expression(&mut self, it: &ast::CallExpression<'ast>) {
    if is_direct_eval_call(it, self.scoping) && self.can_eval_args_supply_code(&it.arguments) {
      self.record_reachable_eval();
    }
    walk_js::walk_call_expression(self, it);
  }

  fn visit_function(&mut self, it: &ast::Function<'ast>, flags: ScopeFlags) {
    self.enter_scope(flags, &it.scope_id);
    if let Some(id) = &it.id {
      self.visit_binding_identifier(id);
    }
    if let Some(scope_id) = it.scope_id.get() {
      let mut param_symbols = collect_param_symbols(&it.params);
      if it.is_expression()
        && let Some(id) = &it.id
        && let Some(sym) = id.symbol_id.get()
      {
        param_symbols.push(sym);
      }
      self.param_scopes.push(ParamScope { scope_id, param_symbols });
      self.visit_formal_parameters(&it.params);
      self.param_scopes.pop();
    } else {
      self.visit_formal_parameters(&it.params);
    }
    if let Some(body) = &it.body {
      self.visit_function_body(body);
    }
    self.leave_scope();
  }

  fn visit_arrow_function_expression(&mut self, it: &ast::ArrowFunctionExpression<'ast>) {
    self.enter_scope(ScopeFlags::Function | ScopeFlags::Arrow, &it.scope_id);
    if let Some(scope_id) = it.scope_id.get() {
      let param_symbols = collect_param_symbols(&it.params);
      self.param_scopes.push(ParamScope { scope_id, param_symbols });
      self.visit_formal_parameters(&it.params);
      self.param_scopes.pop();
    } else {
      self.visit_formal_parameters(&it.params);
    }
    self.visit_arrow_function_body(&it.body);
    self.leave_scope();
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

/// Returns whether `target_sym` is lexically visible (not shadowed by any closer binding of the
/// same name) from `scope_id`, accounting for `param_scopes` whose body declarations share
/// `ScopeId` with formal parameters in oxc's scope tree.
fn is_binding_visible_at_scope(
  scoping: &Scoping,
  mut scope_id: ScopeId,
  param_scopes: &[ParamScope],
  target_sym: SymbolId,
) -> bool {
  let name = scoping.symbol_name(target_sym);
  loop {
    if let Some(bound_sym) = scoping.get_binding(scope_id, name.into()) {
      let hidden_body_binding = param_scopes
        .iter()
        .find(|ps| ps.scope_id == scope_id)
        .is_some_and(|ps| !ps.param_symbols.contains(&bound_sym));
      if !hidden_body_binding {
        return bound_sym == target_sym;
      }
    }
    let Some(parent) = scoping.scope_parent_id(scope_id) else {
      return false;
    };
    scope_id = parent;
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
      export function b() { try {} catch (ns) { eval('2'); } }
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
    ];
    for code in cases {
      let (reads, _) = analyze(code, &["ns"], &["ns"]);
      assert_eq!(reads, vec!["ns"], "expected ns reachable in: {code}");
    }
  }
}
