//! Rendering of `import.source()`. See internal-docs/source-phase-imports/implementation.md.

use oxc::ast::ast::{self, Expression};
use oxc::span::{GetSpan, SPAN};
use oxc_str::Str;
use rolldown_common::{
  ExportsKind, ImportRecordMeta, Module, NormalModule, ResolvedImportRecord, is_lazy_proxy,
};
use rolldown_ecmascript_utils::{ExpressionExt, ExpressionFactoryExt as _};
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
  /// - A module: when the source module is an unwrapped ESM module merged into the same chunk with
  ///   a local `default` export, renders `Promise.resolve().then(() => source)`. Otherwise becomes
  ///   a dynamic import of that module, followed by `.then((m) => m.default)`.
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
        if let Some(rewritten) = self.try_rewrite_same_chunk_source_phase_import(rec, importee) {
          *node = rewritten;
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

  /// Rewrites `import.source('./mod')` to `Promise.resolve().then(() => source)` when `mod` is an
  /// unwrapped ESM source module merged into this chunk with a local `default` export. Deferring
  /// the read through `.then(...)` avoids creating a namespace object (`var x_exports =
  /// __exportAll(...)`) while preserving async fulfillment timing, deferred `source.then` lookup,
  /// and safe initialization order across cycles and earlier modules.
  fn try_rewrite_same_chunk_source_phase_import(
    &self,
    rec: &ResolvedImportRecord,
    importee: &NormalModule,
  ) -> Option<Expression<'ast>> {
    if rec.meta.contains(ImportRecordMeta::DeadDynamicImport)
      || self.ctx.options.code_splitting.is_disabled()
      || (self.ctx.options.is_dev_mode_enabled() && is_lazy_proxy(&importee.id))
      || !importee.id.is_source_phase()
      || importee.exports_kind != ExportsKind::Esm
    {
      return None;
    }
    let importee_idx = importee.idx;
    let importee_meta = &self.ctx.linking_infos[importee_idx];
    if !importee_meta.wrap_kind().is_none()
      || self.ctx.chunk_graph.dynamic_import_reads_defer_bindings(
        importee_idx,
        importee_meta,
        false,
      )
      || self.ctx.order_wrap_state.consumer_local_namespace_targets(importee_idx).is_some()
      || self.ctx.order_wrap_state.esm_init_target(importee_idx, importee_meta).is_some()
    {
      return None;
    }
    let &importee_chunk_idx =
      self.ctx.chunk_graph.entry_module_to_entry_chunk.get(&importee_idx)?;
    if importee_chunk_idx != self.ctx.chunk_idx
      || !self
        .ctx
        .chunk_graph
        .common_chunk_exported_facade_chunk_namespace
        .get(&importee_chunk_idx)
        .is_some_and(|set| set.contains(&importee_idx))
      || self.ctx.chunk_graph.module_to_chunk[importee_idx] != Some(self.ctx.chunk_idx)
    {
      return None;
    }
    let default_export = importee_meta.resolved_exports.get("default")?;
    if default_export.potentially_ambiguous_symbol_refs.is_some() {
      return None;
    }
    let canonical_ref = self.ctx.symbol_db.canonical_ref_for(default_export.symbol_ref);
    let resolved_ref =
      self.ctx.symbol_db.canonical_ref_resolving_namespace(default_export.symbol_ref);
    if resolved_ref.owner != importee_idx
      || importee_meta.is_inlined_json_key(importee, self.ctx.symbol_db, canonical_ref)
    {
      return None;
    }

    let (source_expr, _) =
      self.finalized_expr_for_symbol_ref(default_export.symbol_ref, false, false);
    Some(Expression::new_promise_resolve_then(source_expr, self))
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
