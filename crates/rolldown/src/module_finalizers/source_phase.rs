//! Rendering of `import.source()`. See internal-docs/source-phase-imports/implementation.md.

use oxc::allocator;
use oxc::ast::ast::{self, Expression};
use oxc::span::{GetSpan, SPAN};
use oxc_str::Str;
use rolldown_common::{Module, NormalModule, ResolvedImportRecord};
use rolldown_ecmascript_utils::{ExpressionExt, ExpressionFactoryExt as _};
use rolldown_utils::concat_string;

use super::ScopeHoistingFinalizer;
use crate::esm_init_obligations::WrappedEsmInitTarget;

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
  /// - An ESM source module in the same chunk: reads its `default` export directly in a second
  ///   promise job (`Promise.resolve().then().then(() => source)` or `Promise.resolve().then(() =>
  ///   init_x()).then(() => source)`), without synthesizing a namespace object.
  /// - Any other module: a dynamic import of that module, followed by `.then((m) => m.default)`.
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
      Some(Module::Normal(importee)) => {
        if let Some(direct) = self.try_rewrite_same_chunk_source_phase_import_expr(rec, importee) {
          *node = direct;
          return true;
        }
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

  /// Rewrites a live `import.source()` whose target ESM module lives in the same chunk as
  /// `self.ctx.idx` to read its `default` export directly without synthesizing a namespace object.
  fn try_rewrite_same_chunk_source_phase_import_expr(
    &self,
    rec: &ResolvedImportRecord,
    importee: &NormalModule,
  ) -> Option<Expression<'ast>> {
    let importee_idx = importee.idx;
    let importee_meta = &self.ctx.linking_infos[importee_idx];
    let default_ref = self.ctx.chunk_graph.same_chunk_source_phase_default_symbol(
      self.ctx.chunk_idx,
      rec,
      importee,
      importee_meta,
      self.ctx.order_wrap_state,
      self.ctx.options,
    )?;
    // Use the source loader's external interop mode so mixed-mode CJS externals match what
    // `importee`'s namespace getter would read.
    let (default_expr, _) = self.finalized_expr_for_symbol_ref_with_external_interop(
      default_ref,
      false,
      false,
      importee.should_consider_node_esm_spec_for_static_import(),
    );

    let first_job = if self.ctx.options.code_splitting.is_disabled() {
      let callee = Expression::new_id_ref_expr(
        SPAN,
        self.canonical_name_for(importee_meta.wrapper_ref.unwrap()),
        self,
      );
      if importee_meta.is_tla_or_contains_tla_dependency {
        let raw_init = if importee_meta.uses_esm_async {
          Expression::new_call_with_arg(
            callee,
            Expression::new_boolean_literal(SPAN, true, self),
            false,
            self,
          )
        } else if importee_meta.import_defer_tracked_deps.is_none() {
          Expression::new_promise_resolve_then(
            Expression::new_call_expression(SPAN, callee, None, [], false, self),
            self,
          )
        } else {
          Expression::new_call_expression(SPAN, callee, None, [], false, self)
        };
        self.new_empty_then_call(raw_init)
      } else {
        Expression::new_promise_resolve_then(
          Expression::new_call_expression(SPAN, callee, None, [], false, self),
          self,
        )
      }
    } else if let Some(targets) =
      self.ctx.order_wrap_state.consumer_local_namespace_targets(importee_idx)
    {
      match self.wrapped_esm_init_targets_expr(targets) {
        Some(init_expr) => Expression::new_promise_resolve_then(init_expr, self),
        None => self.new_empty_then_call(Expression::new_promise_resolve(self)),
      }
    } else if self.ctx.order_wrap_state.esm_init_target(importee_idx, importee_meta).is_some() {
      let wrapper_call = self.wrapped_esm_init_call_expr(importee_idx, SPAN, true, false);
      Expression::new_promise_resolve_then(wrapper_call, self)
    } else {
      // Keep two promise jobs (`Promise.resolve().then().then(() => default)`) so cycle reads,
      // throwing getter re-exports, and `Get(source, "then")` microtask timing match Node.js,
      // webpack, and the unoptimized namespace path while eliding `x_exports` and `__exportAll`.
      self.new_empty_then_call(Expression::new_promise_resolve(self))
    };

    Some(Expression::new_callee_then_call(first_job, default_expr, self))
  }

  /// `init_a()` or `(init_a(), init_b())` for wrapped ESM targets with no trailing expression.
  fn wrapped_esm_init_targets_expr(
    &self,
    targets: &[WrappedEsmInitTarget],
  ) -> Option<Expression<'ast>> {
    match targets {
      [] => None,
      [target] => Some(self.wrapped_esm_init_target_call_expr(*target, SPAN)),
      _ => {
        let mut expressions = allocator::Vec::with_capacity_in(targets.len(), self);
        expressions.extend(
          targets.iter().map(|target| self.wrapped_esm_init_target_call_expr(*target, SPAN)),
        );
        Some(Expression::new_parenthesized_expression(
          SPAN,
          Expression::new_sequence_expression(SPAN, expressions, self),
          self,
        ))
      }
    }
  }

  /// `<callee>.then()`
  fn new_empty_then_call(&self, callee: Expression<'ast>) -> Expression<'ast> {
    Expression::new_call_expression(
      SPAN,
      Expression::new_static_member_expression(
        SPAN,
        callee,
        ast::IdentifierName::new(SPAN, "then", self),
        false,
        self,
      ),
      None,
      [],
      false,
      self,
    )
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
