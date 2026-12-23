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
  /// one reachable direct `eval(...)` call in the module body.
  pub reachable_eval_visible: FxHashSet<SymbolId>,
}

/// Analyze which `candidate_read_symbols` are reachably read and which `candidate_eval_symbols`
/// are lexically visible at a reachable direct `eval(...)` site in `program`.
///
/// Ignores statically unreachable branches (`if (false)`, `false && ...`, `false ? ... : ...`,
/// `while (false)`, `for (; false; )`, statements after unconditional control-flow exits except
/// hoisted function declarations) and unexported, unreferenced pure local declarations
/// (`function`, pure `class`, pure function/arrow/class/namespace-alias declarators).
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
  let mut local_constants: FxHashMap<SymbolId, ConstExportMeta> = FxHashMap::default();
  for stmt in &program.body {
    match stmt {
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

  let mut analyzer = ReachableExposureAnalyzer {
    allocator,
    scoping,
    candidate_read_symbols,
    candidate_eval_symbols,
    exported_root_symbols,
    local_constants,
    override_constant_value,
    scope_stack: vec![Some(scoping.root_scope_id())],
    param_scopes: Vec::new(),
    deferred_decls: FxHashMap::default(),
    activated_symbols: FxHashSet::default(),
    worklist: Vec::new(),
    reachable_eval_sites: Vec::new(),
    result: ModuleReachableExposure::default(),
  };

  analyzer.visit_statement_list(&program.body, true);
  analyzer.drain_worklist();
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

#[derive(Clone)]
struct EvalSite {
  scope_id: ScopeId,
  param_scopes: SmallVec<[ParamScope; 2]>,
}

enum DeferredDecl<'a, 'ast> {
  Function(&'a ast::Function<'ast>),
  Class(&'a ast::Class<'ast>),
  Expr(&'a ast::Expression<'ast>),
}

struct ReachableExposureAnalyzer<'a, 'c, 'ast> {
  allocator: &'ast Allocator,
  scoping: &'a Scoping,
  candidate_read_symbols: &'a FxHashSet<SymbolId>,
  candidate_eval_symbols: &'a FxHashSet<SymbolId>,
  exported_root_symbols: FxHashSet<SymbolId>,
  local_constants: FxHashMap<SymbolId, ConstExportMeta>,
  override_constant_value: Option<&'c dyn Fn(ReferenceId) -> Option<&'c ConstantValue>>,
  scope_stack: Vec<Option<ScopeId>>,
  param_scopes: Vec<ParamScope>,
  deferred_decls: FxHashMap<SymbolId, SmallVec<[DeferredDecl<'a, 'ast>; 1]>>,
  activated_symbols: FxHashSet<SymbolId>,
  worklist: Vec<DeferredDecl<'a, 'ast>>,
  reachable_eval_sites: Vec<EvalSite>,
  result: ModuleReachableExposure,
}

impl<'a, 'ast> ReachableExposureAnalyzer<'a, '_, 'ast> {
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

  fn activate_symbol(&mut self, sym: SymbolId) {
    if self.activated_symbols.insert(sym)
      && let Some(decls) = self.deferred_decls.remove(&sym)
    {
      self.worklist.extend(decls);
    }
  }

  fn is_visible_at_any_eval_site(&self, sym: SymbolId) -> bool {
    self
      .reachable_eval_sites
      .iter()
      .any(|site| is_binding_visible_at_scope(self.scoping, site.scope_id, &site.param_scopes, sym))
  }

  fn register_or_queue_deferred(&mut self, sym: SymbolId, decl: DeferredDecl<'a, 'ast>) {
    if self.activated_symbols.contains(&sym) || self.is_visible_at_any_eval_site(sym) {
      self.activated_symbols.insert(sym);
      self.worklist.push(decl);
    } else {
      self.deferred_decls.entry(sym).or_default().push(decl);
    }
  }

  fn record_reachable_eval(&mut self) {
    let scope_id = self.current_scope_id();
    let param_scopes: SmallVec<[ParamScope; 2]> = self.param_scopes.iter().cloned().collect();
    for &sym in self.candidate_eval_symbols {
      if !self.result.reachable_eval_visible.contains(&sym)
        && is_binding_visible_at_scope(self.scoping, scope_id, &param_scopes, sym)
      {
        self.result.reachable_eval_visible.insert(sym);
      }
    }
    let newly_activated: Vec<SymbolId> = self
      .deferred_decls
      .keys()
      .copied()
      .filter(|&sym| is_binding_visible_at_scope(self.scoping, scope_id, &param_scopes, sym))
      .collect();
    for sym in newly_activated {
      self.activate_symbol(sym);
    }
    self.reachable_eval_sites.push(EvalSite { scope_id, param_scopes });
  }

  fn drain_worklist(&mut self) {
    while let Some(decl) = self.worklist.pop() {
      match decl {
        DeferredDecl::Function(func) => self.visit_function(func, ScopeFlags::Function),
        DeferredDecl::Class(cls) => self.visit_class(cls),
        DeferredDecl::Expr(expr) => self.visit_expression(expr),
      }
    }
  }

  /// Visit a sequential list of statements, returning `true` if control flow unconditionally
  /// exits the list (`return`, `throw`, `break`, `continue`, or a nested compound statement that
  /// exits on every path). Hoisted `FunctionDeclaration`s after an exit remain reachable if
  /// referenced earlier in the same scope.
  fn visit_statement_list(&mut self, stmts: &'a [Statement<'ast>], is_program_body: bool) -> bool {
    let mut terminated = false;
    for stmt in stmts {
      if is_program_body {
        match stmt {
          Statement::ImportDeclaration(_)
          | Statement::ExportFromDeclaration(_)
          | Statement::ExportAllDeclaration(_)
          | Statement::ExportNamedDeclaration(_) => continue,
          Statement::ExportDeclaration(export_decl) => {
            if !terminated {
              self.visit_declaration(&export_decl.declaration);
            } else if let ast::Declaration::FunctionDeclaration(func) = &export_decl.declaration {
              self.visit_function(func, ScopeFlags::Function);
            }
            continue;
          }
          Statement::ExportDefaultDeclaration(export_default) => {
            if !terminated {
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
        if self.param_scopes.is_empty()
          && let Some(id) = &func.id
          && let Some(sym) = id.symbol_id.get()
        {
          if is_program_body && self.exported_root_symbols.contains(&sym) {
            self.activate_symbol(sym);
            self.worklist.push(DeferredDecl::Function(func));
          } else {
            self.register_or_queue_deferred(sym, DeferredDecl::Function(func));
          }
        } else {
          self.visit_function(func, ScopeFlags::Function);
        }
        continue;
      }

      if terminated {
        continue;
      }

      if self.visit_reachable_stmt(stmt, is_program_body) {
        terminated = true;
      }
    }
    terminated
  }

  fn visit_reachable_stmt(&mut self, stmt: &'a Statement<'ast>, is_program_body: bool) -> bool {
    match stmt {
      Statement::ReturnStatement(ret) => {
        if let Some(arg) = &ret.argument {
          self.visit_expression(arg);
        }
        true
      }
      Statement::ThrowStatement(throw_stmt) => {
        self.visit_expression(&throw_stmt.argument);
        true
      }
      Statement::BreakStatement(_) | Statement::ContinueStatement(_) => true,
      Statement::BlockStatement(block) => {
        self.enter_scope(ScopeFlags::empty(), &block.scope_id);
        let terminates = self.visit_statement_list(&block.body, false);
        self.leave_scope();
        terminates
      }
      Statement::IfStatement(if_stmt) => {
        self.visit_expression(&if_stmt.test);
        match self.const_truthiness(&if_stmt.test) {
          Some(true) => self.visit_reachable_stmt(&if_stmt.consequent, false),
          Some(false) => {
            if_stmt.alternate.as_ref().is_some_and(|alt| self.visit_reachable_stmt(alt, false))
          }
          None => {
            let cons_term = self.visit_reachable_stmt(&if_stmt.consequent, false);
            let alt_term =
              if_stmt.alternate.as_ref().is_some_and(|alt| self.visit_reachable_stmt(alt, false));
            cons_term && alt_term
          }
        }
      }
      Statement::TryStatement(try_stmt) => {
        self.enter_scope(ScopeFlags::empty(), &try_stmt.block.scope_id);
        let block_term = self.visit_statement_list(&try_stmt.block.body, false);
        self.leave_scope();

        let handler_term = try_stmt.handler.as_ref().map(|handler| {
          self.enter_scope(ScopeFlags::CatchClause, &handler.scope_id);
          if let Some(param) = &handler.param {
            self.visit_catch_parameter(param);
          }
          self.enter_scope(ScopeFlags::empty(), &handler.body.scope_id);
          let term = self.visit_statement_list(&handler.body.body, false);
          self.leave_scope();
          self.leave_scope();
          term
        });

        let finalizer_term = try_stmt.finalizer.as_ref().is_some_and(|finalizer| {
          self.enter_scope(ScopeFlags::empty(), &finalizer.scope_id);
          let term = self.visit_statement_list(&finalizer.body, false);
          self.leave_scope();
          term
        });

        finalizer_term || handler_term.map_or(block_term, |h_term| block_term && h_term)
      }
      Statement::LabeledStatement(labeled) => {
        self.visit_reachable_stmt(&labeled.body, false);
        // `break label;` exits to the statement immediately after `labeled`.
        false
      }
      Statement::ClassDeclaration(cls) => {
        if self.param_scopes.is_empty()
          && is_pure_class(cls)
          && let Some(id) = &cls.id
          && let Some(sym) = id.symbol_id.get()
        {
          if is_program_body && self.exported_root_symbols.contains(&sym) {
            self.activate_symbol(sym);
            self.worklist.push(DeferredDecl::Class(cls));
          } else {
            self.register_or_queue_deferred(sym, DeferredDecl::Class(cls));
          }
        } else {
          self.visit_class(cls);
        }
        false
      }
      Statement::VariableDeclaration(var_decl) => {
        self.visit_var_decl_with_defer(var_decl, is_program_body);
        false
      }
      Statement::WhileStatement(while_stmt) => {
        self.visit_expression(&while_stmt.test);
        if self.const_truthiness(&while_stmt.test) != Some(false) {
          self.visit_reachable_stmt(&while_stmt.body, false);
        }
        false
      }
      Statement::ForStatement(for_stmt) => {
        self.enter_scope(ScopeFlags::empty(), &for_stmt.scope_id);
        if let Some(init) = &for_stmt.init {
          self.visit_for_statement_init(init);
        }
        if let Some(test) = &for_stmt.test {
          self.visit_expression(test);
        }
        let enters_loop =
          for_stmt.test.as_ref().and_then(|t| self.const_truthiness(t)) != Some(false);
        if enters_loop {
          if let Some(update) = &for_stmt.update {
            self.visit_expression(update);
          }
          self.visit_reachable_stmt(&for_stmt.body, false);
        }
        self.leave_scope();
        false
      }
      Statement::SwitchStatement(switch_stmt) => {
        self.visit_expression(&switch_stmt.discriminant);
        self.enter_scope(ScopeFlags::empty(), &switch_stmt.scope_id);
        for case in &switch_stmt.cases {
          if let Some(test) = &case.test {
            self.visit_expression(test);
          }
          self.visit_statement_list(&case.consequent, false);
        }
        self.leave_scope();
        false
      }
      _ => {
        self.visit_statement(stmt);
        false
      }
    }
  }

  fn try_record_local_const(&mut self, sym: SymbolId, init: &Expression<'ast>) {
    let value = {
      let get_constant = |ref_id: ReferenceId| -> Option<&ConstantValue> {
        if let Some(s) = self.scoping.get_reference(ref_id).symbol_id()
          && let Some(meta) = self.local_constants.get(&s)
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
      try_extract_const_literal(&eval_ctx, init)
    };
    if let Some(value) = value {
      self.local_constants.insert(sym, ConstExportMeta::new(value, false));
    }
  }

  fn visit_var_decl_with_defer(
    &mut self,
    var_decl: &'a ast::VariableDeclaration<'ast>,
    is_program_body: bool,
  ) {
    let is_const = var_decl.kind == ast::VariableDeclarationKind::Const;
    for declarator in &var_decl.declarations {
      if self.param_scopes.is_empty()
        && let ast::BindingPattern::BindingIdentifier(ident) = &declarator.id
        && let Some(sym) = ident.symbol_id.get()
        && !(is_program_body && self.exported_root_symbols.contains(&sym))
      {
        match &declarator.init {
          None => continue,
          Some(init)
            if is_pure_deferrable_init(init, self.scoping, self.candidate_read_symbols) =>
          {
            self.register_or_queue_deferred(sym, DeferredDecl::Expr(init));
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
    if is_direct_eval_call(it, self.scoping) {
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
    // SAFETY/lifetime note: `visit_function_body` may be invoked via `VisitJs` with a shorter
    // lifetime `'b` inside `walk_js`; use the non-deferring reachable statement walker here when
    // lifetimes do not match `'a`, or wait — `FunctionBody` statements cannot borrow `'a` through
    // the trait method signature. Handle unreachable branches & exits inline without deferring
    // across trait lifetime boundaries.
    visit_stmts_non_deferring(self, &it.statements);
  }

  fn visit_block_statement(&mut self, it: &ast::BlockStatement<'ast>) {
    self.enter_scope(ScopeFlags::empty(), &it.scope_id);
    visit_stmts_non_deferring(self, &it.body);
    self.leave_scope();
  }

  fn visit_static_block(&mut self, it: &ast::StaticBlock<'ast>) {
    self.enter_scope(ScopeFlags::ClassStaticBlock, &it.scope_id);
    visit_stmts_non_deferring(self, &it.body);
    self.leave_scope();
  }

  fn visit_switch_statement(&mut self, it: &ast::SwitchStatement<'ast>) {
    self.visit_expression(&it.discriminant);
    self.enter_scope(ScopeFlags::empty(), &it.scope_id);
    for case in &it.cases {
      if let Some(test) = &case.test {
        self.visit_expression(test);
      }
      visit_stmts_non_deferring(self, &case.consequent);
    }
    self.leave_scope();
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

  fn visit_while_statement(&mut self, it: &ast::WhileStatement<'ast>) {
    self.visit_expression(&it.test);
    if self.const_truthiness(&it.test) != Some(false) {
      self.visit_statement(&it.body);
    }
  }

  fn visit_for_statement(&mut self, it: &ast::ForStatement<'ast>) {
    self.enter_scope(ScopeFlags::empty(), &it.scope_id);
    if let Some(init) = &it.init {
      self.visit_for_statement_init(init);
    }
    if let Some(test) = &it.test {
      self.visit_expression(test);
    }
    let enters_loop = it.test.as_ref().and_then(|t| self.const_truthiness(t)) != Some(false);
    if enters_loop {
      if let Some(update) = &it.update {
        self.visit_expression(update);
      }
      self.visit_statement(&it.body);
    }
    self.leave_scope();
  }
}

/// Reachability-aware statement-list walker used inside nested bodies (functions, blocks,
/// static blocks, switch cases) where `VisitJs` does not expose the `'a` AST borrow lifetime.
/// Handles local `const` folding, dead branches, and post-exit unreachability (preserving hoisted
/// `FunctionDeclaration`s).
fn visit_stmts_non_deferring<'ast>(
  analyzer: &mut ReachableExposureAnalyzer<'_, '_, 'ast>,
  stmts: &[Statement<'ast>],
) -> bool {
  let mut terminated = false;
  for stmt in stmts {
    if let Statement::FunctionDeclaration(func) = stmt {
      analyzer.visit_function(func, ScopeFlags::Function);
      continue;
    }
    if terminated {
      continue;
    }
    if visit_nested_stmt(analyzer, stmt) {
      terminated = true;
    }
  }
  terminated
}

fn visit_nested_stmt<'ast>(
  analyzer: &mut ReachableExposureAnalyzer<'_, '_, 'ast>,
  stmt: &Statement<'ast>,
) -> bool {
  match stmt {
    Statement::ReturnStatement(ret) => {
      if let Some(arg) = &ret.argument {
        analyzer.visit_expression(arg);
      }
      true
    }
    Statement::ThrowStatement(throw_stmt) => {
      analyzer.visit_expression(&throw_stmt.argument);
      true
    }
    Statement::BreakStatement(_) | Statement::ContinueStatement(_) => true,
    Statement::BlockStatement(block) => {
      analyzer.enter_scope(ScopeFlags::empty(), &block.scope_id);
      let term = visit_stmts_non_deferring(analyzer, &block.body);
      analyzer.leave_scope();
      term
    }
    Statement::IfStatement(if_stmt) => {
      analyzer.visit_expression(&if_stmt.test);
      match analyzer.const_truthiness(&if_stmt.test) {
        Some(true) => visit_nested_stmt(analyzer, &if_stmt.consequent),
        Some(false) => {
          if_stmt.alternate.as_ref().is_some_and(|alt| visit_nested_stmt(analyzer, alt))
        }
        None => {
          let c = visit_nested_stmt(analyzer, &if_stmt.consequent);
          let a = if_stmt.alternate.as_ref().is_some_and(|alt| visit_nested_stmt(analyzer, alt));
          c && a
        }
      }
    }
    Statement::TryStatement(try_stmt) => {
      analyzer.enter_scope(ScopeFlags::empty(), &try_stmt.block.scope_id);
      let block_term = visit_stmts_non_deferring(analyzer, &try_stmt.block.body);
      analyzer.leave_scope();

      let handler_term = try_stmt.handler.as_ref().map(|handler| {
        analyzer.enter_scope(ScopeFlags::CatchClause, &handler.scope_id);
        if let Some(param) = &handler.param {
          analyzer.visit_catch_parameter(param);
        }
        analyzer.enter_scope(ScopeFlags::empty(), &handler.body.scope_id);
        let term = visit_stmts_non_deferring(analyzer, &handler.body.body);
        analyzer.leave_scope();
        analyzer.leave_scope();
        term
      });

      let finalizer_term = try_stmt.finalizer.as_ref().is_some_and(|finalizer| {
        analyzer.enter_scope(ScopeFlags::empty(), &finalizer.scope_id);
        let term = visit_stmts_non_deferring(analyzer, &finalizer.body);
        analyzer.leave_scope();
        term
      });

      finalizer_term || handler_term.map_or(block_term, |h_term| block_term && h_term)
    }
    Statement::LabeledStatement(labeled) => {
      visit_nested_stmt(analyzer, &labeled.body);
      false
    }
    Statement::VariableDeclaration(var_decl) => {
      let is_const = var_decl.kind == ast::VariableDeclarationKind::Const;
      for declarator in &var_decl.declarations {
        analyzer.visit_variable_declarator(declarator);
        if is_const
          && let ast::BindingPattern::BindingIdentifier(ident) = &declarator.id
          && let Some(sym) = ident.symbol_id.get()
          && let Some(init) = &declarator.init
        {
          analyzer.try_record_local_const(sym, init);
        }
      }
      false
    }
    _ => {
      analyzer.visit_statement(stmt);
      false
    }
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
  fn ignores_unreachable_branches_and_dead_locals() {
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
      function unused() { return ns.value; }
      const unusedArrow = () => ns.value;
      const unusedAlias = ns;
      class Unused { m() { return ns.value; } }
      export function readDefault() {
        return x;
        return ns.value;
      }
    ";
    let (reads, evals) = analyze(code, &["ns"], &["ns"]);
    assert_eq!(reads, Vec::<String>::new());
    assert_eq!(evals, Vec::<String>::new());
  }

  #[test]
  fn preserves_reachable_branches_finally_labels_and_hoisted_fns() {
    let cases = [
      "import d, * as ns from './dep.cjs'; if (false) {} else console.log(ns.value);",
      "import d, * as ns from './dep.cjs'; export function f() { return h(); function h() { return ns; } }",
      "import d, * as ns from './dep.cjs'; export function f() { try { return d; } finally { console.log(ns); } }",
      "import d, * as ns from './dep.cjs'; export function f() { lbl: { break lbl; } console.log(ns); }",
      "import d, * as ns from './dep.cjs'; function h() { return ns; } export { h };",
      "import d, * as ns from './dep.cjs'; const alias = ns; export function f() { return alias; }",
    ];
    for code in cases {
      let (reads, _) = analyze(code, &["ns"], &["ns"]);
      assert_eq!(reads, vec!["ns"], "expected ns reachable in: {code}");
    }
  }
}
