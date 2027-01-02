use oxc::{
  ast::ast::{self, Expression, Str},
  span::SPAN,
};
use rolldown_ecmascript_utils::{ExpressionExt, ExpressionFactoryExt as _};

use crate::hmr::utils::HmrAstBuilder;

use super::ScopeHoistingFinalizer;

impl<'ast> ScopeHoistingFinalizer<'_, 'ast> {
  pub fn generate_hmr_header(&self) -> Vec<ast::Statement<'ast>> {
    let mut ret = vec![];
    if !self.ctx.options.is_dev_mode_enabled() {
      return ret;
    }

    // `var $hot = __rolldown_runtime__.createModuleHotContext(moduleId);`
    ret.push(self.create_module_hot_context_initializer_stmt());

    ret.push(self.create_register_module_stmt());

    ret
  }

  /// Turns `var require_x = __commonJSMin(body)` into
  /// `var require_x = __rolldown_runtime__.wrapCommonJs("x", body)`, and `var init_x = __esmMin(body)`
  /// into `var init_x = __rolldown_runtime__.wrapEsm("x", (ns) => ns ? x_exports = ns : x_exports, body)`.
  /// The runtime then runs the newest code it holds when the module first runs. See
  /// internal-docs/hmr/design.md ("Wrapped modules that did not run").
  ///
  /// Only the plain form changes: a wrapper with a second argument, an object argument (profiler
  /// names) or an async body keeps its helper.
  pub fn use_dev_runtime_wrapper(
    &self,
    stmt: &mut ast::Statement<'ast>,
    method: &str,
    exports_var: Option<Expression<'ast>>,
  ) {
    let ast::Statement::VariableDeclaration(decl) = stmt else { return };
    let [declarator] = decl.declarations.as_mut_slice() else { return };
    let Some(ast::Expression::CallExpression(call)) = &mut declarator.init else { return };
    let [ast::Argument::ArrowFunctionExpression(body)] = call.arguments.as_slice() else { return };
    if body.r#async {
      return;
    }
    call.callee = Expression::new_member_access_expr("__rolldown_runtime__", method, self);
    let id = ast::Argument::new_string_literal(
      SPAN,
      Str::from_str_in(&self.ctx.module.stable_id, self),
      None,
      self,
    );
    call.arguments.insert(0, id);
    if let Some(exports_var) = exports_var {
      call.arguments.insert(1, ast::Argument::from(exports_var));
    }
  }

  /// `(ns) => ns ? <namespace_name> = ns : <namespace_name>`
  pub fn namespace_accessor(&self, namespace_name: &str) -> Expression<'ast> {
    let param = if namespace_name == "ns" { "ns$" } else { "ns" };
    let assignment = Expression::new_assignment_expression(
      SPAN,
      ast::AssignmentOperator::Assign,
      ast::AssignmentTarget::new_assignment_target_identifier(
        SPAN,
        Str::from_str_in(namespace_name, self),
        self,
      ),
      Expression::new_id_ref_expr(SPAN, param, self),
      self,
    );
    let body = Expression::new_conditional_expression(
      SPAN,
      Expression::new_id_ref_expr(SPAN, param, self),
      assignment,
      Expression::new_id_ref_expr(SPAN, namespace_name, self),
      self,
    );
    Expression::new_arrow_function_expression(
      SPAN,
      false,
      None,
      ast::FormalParameters::boxed(
        SPAN,
        ast::FormalParameterKind::ArrowFormalParameters,
        [ast::FormalParameter::new(
          SPAN,
          [],
          ast::BindingPattern::new_binding_identifier(SPAN, param, self),
          None,
          None,
          false,
          None,
          false,
          false,
          self,
        )],
        None,
        self,
      ),
      None,
      ast::ArrowFunctionBody::from(body),
      self,
    )
  }

  pub fn rewrite_import_meta_hot(&self, expr: &mut ast::Expression<'ast>) {
    if expr.is_import_meta_hot() {
      if let Some(hmr_hot_ref) = self.ctx.module.ecma_view.hmr_hot_ref {
        let hot_name = self.canonical_name_for(hmr_hot_ref);
        *expr = Expression::new_id_ref_expr(SPAN, hot_name, self);
      }
    }
  }

  pub fn rewrite_hot_accept_call_deps(&self, call_expr: &mut ast::CallExpression<'ast>) {
    if !self.ctx.options.is_dev_mode_enabled() {
      return;
    }
    crate::hmr::utils::rewrite_hot_accept_deps(
      call_expr,
      self.ctx.module,
      self.ctx.modules,
      &self.ast_builder,
    );
  }
}
