//! Rendering of `import.source()`. See internal-docs/source-phase-imports/implementation.md.

use oxc::ast::ast::{self, Expression};
use oxc::span::{GetSpan, SPAN};
use oxc_str::Str;
use rolldown_common::{ImportRecordMeta, Module, NormalModule, WrapKind, is_lazy_proxy};
use rolldown_ecmascript_utils::{ExpressionExt, ExpressionFactoryExt as _};
use rolldown_utils::concat_string;

use super::ScopeHoistingFinalizer;
use crate::types::linking_metadata::LinkingMetadata;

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
  /// - A module: the module whose default export is the source. When the module is in the chunk of
  ///   the call, the call reads the `default` export directly (`try_rewrite_same_chunk_source_import`).
  ///   Otherwise it becomes a dynamic import of that module, followed by `.then((m) => m.default)`.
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
        if !rec.meta.contains(ImportRecordMeta::DeadDynamicImport)
          && let Some(new_expr) = self.try_rewrite_same_chunk_source_import(importee)
        {
          *node = new_expr;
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

  /// `Promise.resolve().then(() => foo_default)` for `import.source()` of the source module
  /// `importee` in the chunk of the call. The call needs no namespace object and no
  /// `.then((m) => m.default)`. `None` when the call reads the namespace object or loads a chunk:
  /// the module is in another chunk, its dynamic entry chunk stays, or it has no `default` export
  /// that the call can read (`LinkingMetadata::source_phase_default_export`).
  ///
  /// The read of `foo_default` waits for a promise job, as `import()` of a module in the same chunk
  /// does. A module that runs before the source module in the chunk can call `import.source()` at
  /// the top level, and then `foo_default` has no value yet.
  ///
  /// A wrapped module runs its wrapper first: `(init_foo(), foo_default)`. With top-level await,
  /// the wrapper gives a promise: `Promise.resolve().then(() => init_foo()).then(() => foo_default)`.
  fn try_rewrite_same_chunk_source_import(
    &self,
    importee: &NormalModule,
  ) -> Option<Expression<'ast>> {
    let importee_idx = importee.idx;
    // `try_rewrite_import_expression` emits the `requestLazy` call of a lazy boundary.
    if self.ctx.options.is_dev_mode_enabled() && is_lazy_proxy(&importee.id) {
      return None;
    }
    let meta = &self.ctx.linking_infos[importee_idx];
    let default_ref = meta.source_phase_default_export(importee)?;
    if self.ctx.options.code_splitting.is_disabled() {
      // The chunk holds every module, and `import()` wraps the module, as in
      // `try_rewrite_inline_dynamic_import_expr`. `reference_needed_symbols` references the
      // wrapper and the `default` export for this call.
      let wrapper_ref = meta.wrapper_ref.filter(|_| matches!(meta.wrap_kind(), WrapKind::Esm))?;
      let (source, _) = self.finalized_expr_for_symbol_ref(default_ref, false, false);
      let callee = Expression::new_id_ref_expr(SPAN, self.canonical_name_for(wrapper_ref), self);
      return Some(self.new_source_after_init(callee, meta, source));
    }
    // Only where `import()` of the module already gives `Promise.resolve().then(...)`: the optimizer
    // removed the dynamic entry chunk of the module and moved the module into this chunk
    // (`rewrite_dynamic_import_for_merged_entry`). The module can also be in this chunk while its
    // entry chunk stays, for example with a manual group. Then `import()` of the entry chunk waits
    // until this chunk ran, also through a top-level `await` of the chunk, and the call keeps it:
    // a direct read can come before the module ran.
    let chunk_graph = self.ctx.chunk_graph;
    if chunk_graph.entry_module_to_entry_chunk.get(&importee_idx) != Some(&self.ctx.chunk_idx)
      || chunk_graph.module_to_chunk[importee_idx] != Some(self.ctx.chunk_idx)
      || !chunk_graph
        .common_chunk_exported_facade_chunk_namespace
        .get(&self.ctx.chunk_idx)
        .is_some_and(|modules| modules.contains(&importee_idx))
    {
      return None;
    }
    let (source, _) = self.finalized_expr_for_symbol_ref(default_ref, false, false);
    // The same init calls as `rewrite_dynamic_import_for_merged_entry` gives in the same chunk.
    let value = if let Some(targets) =
      self.ctx.order_wrap_state.consumer_local_namespace_targets(importee_idx)
    {
      self.wrapped_esm_init_targets_with_namespace_expr(targets, source)
    } else if let Some(target) = self.ctx.order_wrap_state.esm_init_target(importee_idx, meta) {
      if target.tla_tainted {
        let (callee, _) = self.finalized_expr_for_symbol_ref(target.wrapper_ref, false, false);
        return Some(self.new_source_after_init(callee, meta, source));
      }
      let init_call = self.wrapped_esm_init_call_expr(importee_idx, SPAN, true, false);
      Expression::new_seq_in_parens(init_call, source, self)
    } else {
      source
    };
    Some(Expression::new_promise_resolve_then(value, self))
  }

  /// A promise for `source` after the wrapper `callee` of the source module ran. The init call
  /// is the one that `try_rewrite_inline_dynamic_import_expr` gives for `import()`:
  ///
  /// - No top-level await: `Promise.resolve().then(() => (init_foo(), source))`
  /// - Top-level await: `<init>.then(() => source)`, where `<init>` is `init_foo(true)` for a module
  ///   of an `import defer` cycle, `init_foo()` for another tracked module, and
  ///   `Promise.resolve().then(() => init_foo())` otherwise.
  fn new_source_after_init(
    &self,
    callee: Expression<'ast>,
    meta: &LinkingMetadata,
    source: Expression<'ast>,
  ) -> Expression<'ast> {
    if !meta.is_tla_or_contains_tla_dependency {
      let init_call = Expression::new_call_expression(SPAN, callee, None, [], false, self);
      return Expression::new_promise_resolve_then(
        Expression::new_seq_in_parens(init_call, source, self),
        self,
      );
    }
    let init = if meta.uses_esm_async {
      Expression::new_call_with_arg(
        callee,
        Expression::new_boolean_literal(SPAN, true, self),
        false,
        self,
      )
    } else if meta.import_defer_tracked_deps.is_none() {
      Expression::new_promise_resolve_then(
        Expression::new_call_expression(SPAN, callee, None, [], false, self),
        self,
      )
    } else {
      Expression::new_call_expression(SPAN, callee, None, [], false, self)
    };
    Expression::new_callee_then_call(init, source, self)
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
