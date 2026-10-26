//! Renders a hoisted CommonJS module. See internal-docs/commonjs-hoisting/implementation.md.

use oxc::{
  allocator::TakeIn,
  ast::ast::{self, Expression, Statement},
  span::SPAN,
};
use rolldown_common::SymbolRef;
use rolldown_ecmascript_utils::{ExpressionFactoryExt as _, StatementFactoryExt as _};
use rustc_hash::FxHashSet;

use super::ScopeHoistingFinalizer;

impl<'ast> ScopeHoistingFinalizer<'_, 'ast> {
  /// Returns the binding of `exports.<name>` or `module.exports.<name>` in a hoisted module.
  pub(super) fn hoisted_commonjs_export_binding(
    &self,
    member_expr: &ast::MemberExpression<'ast>,
  ) -> Option<SymbolRef> {
    let hoisted = self.ctx.linking_info.hoisted_commonjs.as_ref()?;
    if member_expr.optional() || !self.is_commonjs_exports_object(member_expr.object()) {
      return None;
    }
    let name = member_expr.static_property_name()?;
    hoisted.exports.get(name.as_str()?).copied()
  }

  /// Whether `expr` is the global `exports` or `module.exports`.
  fn is_commonjs_exports_object(&self, expr: &Expression<'ast>) -> bool {
    match expr {
      Expression::Identifier(id) => id.name == "exports" && self.is_global_identifier_reference(id),
      _ => expr.as_member_expression().is_some_and(|member_expr| {
        !member_expr.optional()
          && member_expr.static_property_name().is_some_and(|name| name == "exports")
          && matches!(
            member_expr.object(),
            Expression::Identifier(id)
              if id.name == "module" && self.is_global_identifier_reference(id)
          )
      }),
    }
  }

  /// Rewrites a read of `exports.<name>` to the binding of the export.
  pub(super) fn try_rewrite_hoisted_commonjs_export_read(
    &self,
    expr: &Expression<'ast>,
  ) -> Option<Expression<'ast>> {
    let binding = self.hoisted_commonjs_export_binding(expr.as_member_expression()?)?;
    Some(Expression::new_id_ref_expr(SPAN, self.canonical_name_for(binding), self))
  }

  /// Rewrites a write of `exports.<name>` to the binding of the export.
  pub(super) fn try_rewrite_hoisted_commonjs_export_write(
    &self,
    target: &mut ast::SimpleAssignmentTarget<'ast>,
  ) -> bool {
    let Some(binding) =
      target.as_member_expression().and_then(|it| self.hoisted_commonjs_export_binding(it))
    else {
      return false;
    };
    *target = ast::SimpleAssignmentTarget::new_assignment_target_identifier(
      SPAN,
      ast::Str::from_str_in(self.canonical_name_for(binding), self),
      self,
    );
    true
  }

  /// Changes the first top-level `exports.<name> = <value>;` of each export to
  /// `var <binding> = <value>;`, and returns `var <binding>, ...;` for each other included binding.
  ///
  /// `var` is hoisted to the top of the chunk scope, so a write in a branch or in a function needs
  /// no special case, and a repeated write is a reassignment.
  pub(super) fn generate_hoisted_commonjs_declarations(
    &self,
    program: &mut ast::Program<'ast>,
  ) -> Vec<Statement<'ast>> {
    let Some(hoisted) = self.ctx.linking_info.hoisted_commonjs.as_ref() else {
      return vec![];
    };

    let mut declared = FxHashSet::default();
    for stmt in &mut program.body {
      let Statement::ExpressionStatement(expr_stmt) = stmt else { continue };
      let Expression::AssignmentExpression(assign_expr) = &mut expr_stmt.expression else {
        continue;
      };
      if assign_expr.operator != ast::AssignmentOperator::Assign {
        continue;
      }
      let Some(binding) = assign_expr
        .left
        .as_member_expression()
        .and_then(|member_expr| self.hoisted_commonjs_export_binding(member_expr))
      else {
        continue;
      };
      if !declared.insert(binding) {
        continue;
      }
      let init = assign_expr.right.take_in(self);
      *stmt = Statement::new_var_decl(self.canonical_name_for(binding), init, self);
    }

    let is_included = |symbol_ref: &SymbolRef| {
      self
        .ctx
        .stmt_infos
        .declared_stmts_by_symbol(symbol_ref)
        .iter()
        .any(|stmt_idx| self.ctx.linking_info.stmt_info_included.has_bit(*stmt_idx))
    };
    let declarators = hoisted
      .exports
      .values()
      .filter(|binding| !declared.contains(*binding) && is_included(binding))
      .map(|binding| {
        ast::VariableDeclarator::new(
          SPAN,
          ast::BindingPattern::new_binding_identifier(
            SPAN,
            ast::Str::from_str_in(self.canonical_name_for(*binding), self),
            self,
          ),
          None,
          None,
          false,
          self,
        )
      })
      .collect::<Vec<_>>();
    if declarators.is_empty() {
      return vec![];
    }
    vec![Statement::new_variable_declaration(
      SPAN,
      ast::VariableDeclarationKind::Var,
      oxc::allocator::Vec::from_iter_in(declarators, self),
      false,
      self,
    )]
  }
}
