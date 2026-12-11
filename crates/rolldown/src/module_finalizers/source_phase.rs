//! Rendering of `import.source()`. See internal-docs/source-phase-imports/implementation.md.

use oxc::ast::ast::{self, Expression};
use oxc::span::{GetSpan, SPAN};
use oxc_str::Str;
use rolldown_common::Module;
use rolldown_ecmascript_utils::ExpressionExt;
use rolldown_utils::concat_string;

use super::ScopeHoistingFinalizer;

impl<'ast> ScopeHoistingFinalizer<'_, 'ast> {
  /// Rewrites `import.source('mod')` by what `mod` resolves to. Returns `true` when `node` is
  /// final and must not be walked again.
  ///
  /// - No record (a computed specifier, or `/* @vite-ignore */`): `import.source(expr)` stays as
  ///   written. It is never lowered to `require()`, which has no source phase. A legacy `assert`
  ///   key in the options becomes `with`.
  /// - An external: `import.source('ext')` stays, with the rendered import path. The options
  ///   carry the final attributes of the external, as for `import('ext')`.
  /// - No module: the importee has no source representation (a JavaScript module), and the module
  ///   loader did not load it. The spec rejects the promise with a `SyntaxError`, so the call
  ///   becomes `Promise.reject(new SyntaxError(...))`. `fixed_names_in_module_body` keeps local
  ///   bindings off the name `SyntaxError`.
  /// - A module: the module whose default export is the source. The call becomes a dynamic import
  ///   of that module, followed by `.then((m) => m.default)`.
  pub(super) fn try_rewrite_source_phase_import_expression(
    &mut self,
    node: &mut Expression<'ast>,
  ) -> bool {
    let Expression::ImportExpression(expr) = node else {
      return false;
    };
    let Some(&rec_idx) = self.ctx.module.imports.get(&expr.node_id()) else {
      self.rename_import_options_assert_key(expr);
      return false;
    };
    let rec = &self.ctx.module.import_records[rec_idx];
    match rec.resolved_module.map(|module_idx| &self.ctx.modules[module_idx]) {
      None => {
        let message = concat_string!("\"", rec.module_request, "\" has no source representation");
        *node = self.new_promise_reject_syntax_error(&message, expr.span);
        true
      }
      Some(Module::External(importee)) => {
        self.rewrite_external_import_options(expr, &rec.attributes, &importee.attributes);
        let import_path = importee.get_import_path(self.ctx.chunk, self.ctx.resolved_paths);
        if expr.source.as_static_module_request().is_none_or(|request| request != import_path) {
          expr.source = Expression::new_string_literal(
            expr.source.span(),
            Str::from_str_in(&import_path, self),
            None,
            self,
          );
        }
        false
      }
      Some(Module::Normal(_)) => {
        // From here on it is an evaluation phase import of the module that holds the source.
        expr.phase = None;
        if let Some(new_expr) = self.try_rewrite_inline_dynamic_import_expr(expr) {
          *node = new_expr;
        }
        if !self.try_rewrite_import_expression(node) {
          oxc::ast_visit::walk_js_mut::walk_expression(self, node);
        }
        let namespace = std::mem::replace(node, Expression::new_null_literal(SPAN, self));
        *node = self.new_then_pick_default(namespace);
        true
      }
    }
  }

  /// `Promise.reject(new SyntaxError(message))`
  fn new_promise_reject_syntax_error(
    &self,
    message: &str,
    span: oxc::span::Span,
  ) -> Expression<'ast> {
    let error = Expression::new_new_expression(
      SPAN,
      Expression::new_identifier(SPAN, "SyntaxError", self),
      None,
      [ast::Argument::new_string_literal(SPAN, Str::from_str_in(message, self), None, self)],
      self,
    );
    Expression::new_call_expression(
      span,
      Expression::new_static_member_expression(
        SPAN,
        Expression::new_identifier(SPAN, "Promise", self),
        ast::IdentifierName::new(SPAN, "reject", self),
        false,
        self,
      ),
      None,
      [ast::Argument::from(error)],
      false,
      self,
    )
  }

  /// `namespace.then((m) => m.default)`
  fn new_then_pick_default(&self, namespace: Expression<'ast>) -> Expression<'ast> {
    let m_default = Expression::new_static_member_expression(
      SPAN,
      Expression::new_identifier(SPAN, "m", self),
      ast::IdentifierName::new(SPAN, "default", self),
      false,
      self,
    );
    let arrow_fn = ast::Argument::new_arrow_function_expression(
      SPAN,
      false,
      None,
      ast::FormalParameters::boxed(
        SPAN,
        ast::FormalParameterKind::ArrowFormalParameters,
        [ast::FormalParameter::new(
          SPAN,
          [],
          ast::BindingPattern::new_binding_identifier(SPAN, "m", self),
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
      ast::ArrowFunctionBody::from(m_default),
      self,
    );
    Expression::new_call_expression(
      SPAN,
      Expression::new_static_member_expression(
        SPAN,
        namespace,
        ast::IdentifierName::new(SPAN, "then", self),
        false,
        self,
      ),
      None,
      [arrow_fn],
      false,
      self,
    )
  }
}
