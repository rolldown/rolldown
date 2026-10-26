use oxc::{
  ast::ast::{
    self, BindingPattern, Expression, ObjectPropertyKind, PropertyKind, Statement, UnaryOperator,
  },
  semantic::NodeId,
};

/// Keeps only the `require` callees of the calls whose result the statement stores in a binding
/// or a property, discards, tests, or reads a property of. The relaxed analysis of the
/// `require()` rule counts only these calls as side-effect free.
///
/// Any other use of the result can run code of the required module: a pattern iterates the result
/// or reads its properties, and an operator or a call can convert it with `valueOf` or `toString`.
/// Oxc counts some of these uses of an unknown value as side-effect free, for example
/// `String(value)`, and so does `const [a] = value`. Thus a call in such a position stays a side
/// effect. See internal-docs/commonjs-require-tracking/implementation.md.
pub fn retain_require_callees_with_unused_result(stmt: &Statement, callees: &mut Vec<NodeId>) {
  let mut collector = UnusedResultCollector { candidates: callees.as_slice(), found: Vec::new() };
  collector.visit_stmt(stmt);
  let found = collector.found;
  callees.retain(|callee| found.contains(callee));
}

struct UnusedResultCollector<'c> {
  candidates: &'c [NodeId],
  found: Vec<NodeId>,
}

impl UnusedResultCollector<'_> {
  /// Each statement kind that this function does not visit keeps the `require()` calls in it a
  /// side effect.
  fn visit_stmt(&mut self, stmt: &Statement) {
    match stmt {
      Statement::ExpressionStatement(stmt) => self.visit_expr(&stmt.expression),
      Statement::VariableDeclaration(decl) => self.visit_var_decl(decl),
      Statement::ExportDeclaration(decl) => {
        if let ast::Declaration::VariableDeclaration(decl) = &decl.declaration {
          self.visit_var_decl(decl);
        }
      }
      Statement::BlockStatement(block) => self.visit_stmts(&block.body),
      Statement::IfStatement(stmt) => {
        self.visit_expr(&stmt.test);
        self.visit_stmt(&stmt.consequent);
        if let Some(alternate) = &stmt.alternate {
          self.visit_stmt(alternate);
        }
      }
      Statement::LabeledStatement(stmt) => self.visit_stmt(&stmt.body),
      // The CommonJS wrapper discards the value of a `return` in the module body. The value of a
      // `return` in an IIFE body goes to the call, and this function enters an IIFE only from a
      // safe position. The analyzer counts a `return` in a nested statement of the module body as
      // a side effect, because it can skip the rest of the module body.
      Statement::ReturnStatement(stmt) => {
        if let Some(argument) = &stmt.argument {
          self.visit_expr(argument);
        }
      }
      Statement::TryStatement(stmt) => {
        self.visit_stmts(&stmt.block.body);
        if let Some(handler) = &stmt.handler {
          self.visit_stmts(&handler.body.body);
        }
        if let Some(finalizer) = &stmt.finalizer {
          self.visit_stmts(&finalizer.body);
        }
      }
      _ => {}
    }
  }

  fn visit_stmts(&mut self, stmts: &[Statement]) {
    for stmt in stmts {
      self.visit_stmt(stmt);
    }
  }

  fn visit_var_decl(&mut self, decl: &ast::VariableDeclaration) {
    // A `using` declaration calls a method of the value at the end of its scope.
    if decl.kind.is_using() {
      return;
    }
    for declarator in &decl.declarations {
      // A pattern iterates the value or reads its properties.
      if let (BindingPattern::BindingIdentifier(_), Some(init)) = (&declarator.id, &declarator.init)
      {
        self.visit_expr(init);
      }
    }
  }

  /// Visits an expression whose value the parent stores, discards, tests, or reads a property of.
  /// Each expression kind that this function does not visit uses the values of its operands.
  fn visit_expr(&mut self, expr: &Expression) {
    match expr.get_inner_expression() {
      Expression::CallExpression(call) => match call.callee.get_inner_expression() {
        Expression::Identifier(ident) => {
          if self.candidates.contains(&ident.node_id()) {
            self.found.push(ident.node_id());
          }
        }
        // The analyzer judges the body of an IIFE, as in `(() => { require('./a'); })()`. The
        // value of the call goes to the parent, so the value of an expression body does too.
        Expression::ArrowFunctionExpression(arrow) => match arrow.body.as_function_body() {
          Some(body) => self.visit_stmts(&body.statements),
          None => {
            if let Some(expr) = arrow.body.as_expression() {
              self.visit_expr(expr);
            }
          }
        },
        Expression::FunctionExpression(function) => {
          if let Some(body) = &function.body {
            self.visit_stmts(&body.statements);
          }
        }
        _ => {}
      },
      Expression::SequenceExpression(seq) => {
        for expr in &seq.expressions {
          self.visit_expr(expr);
        }
      }
      Expression::ConditionalExpression(cond) => {
        self.visit_expr(&cond.test);
        self.visit_expr(&cond.consequent);
        self.visit_expr(&cond.alternate);
      }
      Expression::LogicalExpression(logical) => {
        self.visit_expr(&logical.left);
        self.visit_expr(&logical.right);
      }
      // A compound operator such as `+=` converts the value, and a pattern iterates it or reads
      // its properties. A logical operator converts nothing.
      Expression::AssignmentExpression(assign)
        if (assign.operator.is_assign() || assign.operator.is_logical())
          && assign.left.is_simple_assignment_target() =>
      {
        self.visit_expr(&assign.right);
      }
      Expression::UnaryExpression(unary)
        if matches!(
          unary.operator,
          UnaryOperator::LogicalNot | UnaryOperator::Typeof | UnaryOperator::Void
        ) =>
      {
        self.visit_expr(&unary.argument);
      }
      // The analyzer judges the property read with `propertyReadSideEffects`. A computed key is
      // converted to a property key, so this function does not visit it.
      Expression::StaticMemberExpression(member) => self.visit_expr(&member.object),
      Expression::ComputedMemberExpression(member) => self.visit_expr(&member.object),
      Expression::ChainExpression(chain) => {
        if let Some(member) = chain.expression.as_member_expression() {
          self.visit_expr(member.object());
        }
      }
      Expression::ArrayExpression(array) => {
        for element in &array.elements {
          if let Some(expr) = element.as_expression() {
            self.visit_expr(expr);
          }
        }
      }
      Expression::ObjectExpression(object) => {
        for property in &object.properties {
          if let ObjectPropertyKind::ObjectProperty(property) = property
            && property.kind == PropertyKind::Init
            && !property.computed
            && !property.method
          {
            self.visit_expr(&property.value);
          }
        }
      }
      _ => {}
    }
  }
}
