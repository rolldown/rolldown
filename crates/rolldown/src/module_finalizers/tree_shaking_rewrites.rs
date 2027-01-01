use oxc::{
  allocator::{self, TakeIn},
  ast::ast::{self, Expression, Statement},
  semantic::NodeId,
  span::SPAN,
};

use crate::types::tree_shaking_rewrites::{FoldedExpr, TreeShakingRewrites};

use super::ScopeHoistingFinalizer;

/// Apply the edits of advanced tree shaking. Each edit happens before the finalizer visits the
/// children of the node, so the finalizer never visits a removed subtree. Synthetic nodes have
/// `NodeId::DUMMY` and never get an edit.
///
/// See internal-docs/advanced-tree-shaking/implementation.md.
impl<'ast> ScopeHoistingFinalizer<'_, 'ast> {
  pub(super) fn remove_tree_shaken_statements(
    &self,
    stmts: &mut allocator::Vec<'ast, Statement<'ast>>,
    rewrites: &TreeShakingRewrites,
  ) {
    if rewrites.removed_stmts.is_empty() && rewrites.folded_ifs.is_empty() {
      return;
    }
    stmts.retain_mut(|stmt| {
      let node_id = stmt.node_id();
      if node_id != NodeId::DUMMY && rewrites.removed_stmts.contains(&node_id) {
        return match self.hoisted_var_declaration(node_id, rewrites) {
          Some(declaration) => {
            *stmt = declaration;
            true
          }
          None => false,
        };
      }
      !self.fold_if_statement(stmt, rewrites)
    });
  }

  /// Replace a folded `if` statement with its live branch. Returns `true` when nothing is left,
  /// and then `stmt` is an empty statement. The `var` bindings of the dead branch in
  /// `TreeShakingRewrites::hoisted_vars` stay as a declaration in the place of the dead branch.
  pub(super) fn fold_if_statement(
    &self,
    stmt: &mut Statement<'ast>,
    rewrites: &TreeShakingRewrites,
  ) -> bool {
    loop {
      let Statement::IfStatement(if_stmt) = stmt else {
        return false;
      };
      let node_id = if_stmt.node_id();
      if node_id == NodeId::DUMMY {
        return false;
      }
      let Some(folded) = rewrites.folded_ifs.get(&node_id).copied() else {
        return false;
      };
      let dead =
        if folded.keep_consequent { if_stmt.alternate.as_ref() } else { Some(&if_stmt.consequent) };
      // With `keep_test`, the `if` statement stays, and the finalizer can fold it again. Then the
      // dead branch is the statement that the first fold put in its place, which has no node id.
      if folded.keep_test && dead.is_some_and(|dead| dead.node_id() == NodeId::DUMMY) {
        return false;
      }
      let declaration =
        dead.and_then(|dead| self.hoisted_var_declaration(dead.node_id(), rewrites));
      if folded.keep_test {
        if folded.keep_consequent {
          if_stmt.alternate = declaration;
        } else {
          if_stmt.consequent =
            declaration.unwrap_or_else(|| Statement::new_empty_statement(SPAN, self));
        }
        return false;
      }
      let live = if folded.keep_consequent {
        Some(if_stmt.consequent.take_in(self))
      } else {
        if_stmt.alternate.take()
      };
      match (live, declaration) {
        (Some(live), None) => *stmt = live,
        (None, None) => {
          *stmt = Statement::new_empty_statement(SPAN, self);
          return true;
        }
        (None, Some(declaration)) => {
          *stmt = declaration;
          return false;
        }
        (Some(live), Some(declaration)) => {
          // The live branch stays a statement of its own, so a `let` in it cannot clash with
          // the `var`. A function declaration in a branch is in a block of its own (Annex B).
          let live = if matches!(live, Statement::FunctionDeclaration(_)) {
            Statement::new_block_statement(SPAN, allocator::Vec::from_array_in([live], self), self)
          } else {
            live
          };
          *stmt = Statement::new_block_statement(
            SPAN,
            allocator::Vec::from_array_in([declaration, live], self),
            self,
          );
          return false;
        }
      }
    }
  }

  /// `var a, b;` for the bindings in `TreeShakingRewrites::hoisted_vars` of the removed
  /// statement `node_id`. The bindings keep their symbols, so the finalizer renames them.
  fn hoisted_var_declaration(
    &self,
    node_id: NodeId,
    rewrites: &TreeShakingRewrites,
  ) -> Option<Statement<'ast>> {
    if node_id == NodeId::DUMMY {
      return None;
    }
    let symbols = rewrites.hoisted_vars.get(&node_id)?;
    let scoping = self.scope.scoping();
    let declarators = symbols.iter().map(|&symbol_id| {
      ast::VariableDeclarator::new(
        SPAN,
        ast::BindingPattern::new_binding_identifier_with_symbol_id(
          SPAN,
          ast::Str::from_str_in(scoping.symbol_name(symbol_id), self),
          symbol_id,
          self,
        ),
        None,
        None,
        false,
        self,
      )
    });
    Some(Statement::new_variable_declaration(
      SPAN,
      ast::VariableDeclarationKind::Var,
      allocator::Vec::from_iter_in(declarators, self),
      false,
      self,
    ))
  }

  pub(super) fn apply_tree_shaking_expr_rewrites(
    &self,
    expr: &mut Expression<'ast>,
    rewrites: &TreeShakingRewrites,
  ) {
    loop {
      let node_id = expr.node_id();
      if node_id == NodeId::DUMMY {
        break;
      }
      let Some(folded) = rewrites.folded_exprs.get(&node_id).copied() else {
        break;
      };
      match (folded, &mut *expr) {
        (FoldedExpr::Conditional(keep_consequent), Expression::ConditionalExpression(cond)) => {
          *expr = if keep_consequent {
            cond.consequent.take_in(self)
          } else {
            cond.alternate.take_in(self)
          };
        }
        (FoldedExpr::ConditionalTest, Expression::ConditionalExpression(cond)) => {
          *expr = cond.test.take_in(self);
        }
        (FoldedExpr::ConditionalBranch(then), Expression::ConditionalExpression(cond)) => {
          let (op, right) = if then {
            (ast::LogicalOperator::And, cond.consequent.take_in(self))
          } else {
            (ast::LogicalOperator::Or, cond.alternate.take_in(self))
          };
          *expr =
            Expression::new_logical_expression(cond.span, cond.test.take_in(self), op, right, self);
        }
        (FoldedExpr::EmptyClass, Expression::ClassExpression(class)) => {
          class.body.body.clear();
          break;
        }
        (FoldedExpr::Logical(keep_left), Expression::LogicalExpression(logical)) => {
          *expr = if keep_left { logical.left.take_in(self) } else { logical.right.take_in(self) };
        }
        (FoldedExpr::AssignmentValue, Expression::AssignmentExpression(assign)) => {
          *expr = assign.right.take_in(self);
        }
        (FoldedExpr::NewArguments, Expression::NewExpression(new)) => {
          let mut effects = allocator::Vec::new_in(self);
          for arg in &mut new.arguments {
            if !is_removed(&rewrites.removed_args, arg.node_id()) {
              effects.push(arg.as_expression_mut().expect("no spread arguments").take_in(self));
            }
          }
          *expr = match effects.len() {
            0 => Expression::new_numeric_literal(SPAN, 0.0, None, self),
            1 => effects.pop().unwrap(),
            _ => Expression::new_sequence_expression(new.span, effects, self),
          };
        }
        (FoldedExpr::Bool(value), _) => {
          *expr = Expression::new_boolean_literal(SPAN, value, self);
          break;
        }
        _ => break,
      }
    }
    match expr {
      Expression::ObjectExpression(obj) if !rewrites.removed_props.is_empty() => {
        obj.properties.retain(|prop| !is_removed(&rewrites.removed_props, prop.node_id()));
      }
      Expression::CallExpression(call) if !rewrites.removed_args.is_empty() => {
        self.remove_call_arguments(&mut call.arguments, rewrites);
      }
      _ => {}
    }
  }

  fn remove_call_arguments(
    &self,
    arguments: &mut allocator::Vec<'ast, ast::Argument<'ast>>,
    rewrites: &TreeShakingRewrites,
  ) {
    while arguments.last().is_some_and(|arg| is_removed(&rewrites.removed_args, arg.node_id())) {
      arguments.pop();
    }
    for arg in arguments.iter_mut() {
      if is_removed(&rewrites.removed_args, arg.node_id()) {
        // The callee observes neither this parameter nor `arguments`. Only the
        // positions of the following arguments matter.
        *arg = ast::Argument::new_numeric_literal(SPAN, 0.0, None, self);
      }
    }
  }
}

fn is_removed(set: &rustc_hash::FxHashSet<NodeId>, node_id: NodeId) -> bool {
  node_id != NodeId::DUMMY && set.contains(&node_id)
}
