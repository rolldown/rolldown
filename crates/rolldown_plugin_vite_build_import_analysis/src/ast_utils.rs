use oxc::allocator::GetAllocator;
use oxc::ast::builder::AstBuilder;
use oxc::{
  allocator::{CloneIn as _, TakeIn as _},
  ast::ast::{
    Argument, ArrowFunctionBody, BindingPattern, BindingProperty, Expression, FormalParameterKind,
    FormalParameters, FunctionBody, IdentifierName, ImportPhase, ObjectPattern, PropertyKey,
    Statement, StaticMemberExpression, VariableDeclarationKind, VariableDeclarator,
  },
  ast_visit::walk_js_mut::walk_arguments,
  semantic::ScopeFlags,
  span::SPAN,
};
use rolldown_ecmascript_utils::{BindingPatternExt as _, ExpressionFactoryExt as _};
use rolldown_utils::xxhash::xxhash_with_base;

use super::ast_visit::BuildImportAnalysisVisitor;

impl<'a> BuildImportAnalysisVisitor<'a> {
  #[expect(clippy::fn_params_excessive_bools, clippy::too_many_arguments)]
  pub fn new(
    ast_builder: AstBuilder<'a>,
    insert_preload: bool,
    render_built_url: bool,
    is_relative_base: bool,
    is_modern: bool,
    keep_import_attributes: bool,
    import_defer_enabled: bool,
    preload_marker_module_id: String,
  ) -> Self {
    Self {
      ast_builder,
      is_modern,
      insert_preload,
      render_built_url,
      is_relative_base,
      keep_import_attributes,
      import_defer_enabled,
      scope_stack: vec![],
      need_prepend_helper: false,
      has_inserted_helper: false,
      preload_marker_module_id,
      preload_marker_index: 0,
    }
  }

  #[inline]
  pub fn is_top_level(&self) -> bool {
    self.scope_stack.last().is_some_and(|flags| flags.contains(ScopeFlags::Top))
  }

  /// Only preload static urls: `import('foo')` or `` import(`foo`) ``.
  #[inline]
  pub fn is_import_with_static_specifier(expr: &Expression<'a>) -> bool {
    matches!(
      expr,
      Expression::ImportExpression(import_expr)
        if matches!(import_expr.source, Expression::StringLiteral(_) | Expression::TemplateLiteral(_))
    )
  }

  /// Evaluation-phase `import('foo')` / `` import(`foo`) `` (and `import.defer('foo')` when
  /// `experimental.importDefer` is disabled, since Rolldown lowers it to `import()`) eligible for
  /// destructuring, member-access, and `.then(...)` preload rewrites.
  ///
  /// Those rewrites lift property reads into `__vitePreload`'s callback so Rolldown can
  /// tree-shake unused exports. When `experimental.importDefer` is enabled, lifting property
  /// access inside `__vitePreload` for `import.defer()` would route evaluation errors into preload
  /// error handlers or `.then(_, onRejected)` and break `this` binding on
  /// `(await import.defer(...)).fn()`, while Rolldown already keeps all exports on deferred
  /// namespaces.
  #[inline]
  pub fn is_evaluation_import_with_static_specifier(&self, expr: &Expression<'a>) -> bool {
    matches!(
      expr,
      Expression::ImportExpression(import_expr)
        if matches!(import_expr.source, Expression::StringLiteral(_) | Expression::TemplateLiteral(_))
          && match import_expr.phase {
            None => true,
            Some(ImportPhase::Defer) => !self.import_defer_enabled,
            Some(ImportPhase::Source) => false,
          }
    )
  }

  /// transform `(await import('foo')).foo`
  /// to `(await __vitePreload(async () => { let foo; return {foo} = await import('foo'); },...))).foo`
  pub fn rewrite_member_expr(&mut self, member_expr: &mut StaticMemberExpression<'a>) -> bool {
    let mut await_expr = &mut member_expr.object;
    while let Expression::ParenthesizedExpression(member_expr) = await_expr {
      await_expr = &mut member_expr.expression;
    }
    if matches!(await_expr, Expression::AwaitExpression(expr) if self.is_evaluation_import_with_static_specifier(&expr.argument))
    {
      let (key, value) = match member_expr.property.name.as_str() {
        // avoid `default` keyword error
        key @ "default" => (key, "__vite_default__"),
        _ => (member_expr.property.name.as_str(), member_expr.property.name.as_str()),
      };
      *await_expr = Expression::new_await_expression(
        SPAN,
        self.construct_vite_preload_call(
          ObjectPattern::boxed(
            SPAN,
            [BindingProperty::new(
              SPAN,
              PropertyKey::new_static_identifier(SPAN, key, self),
              BindingPattern::new_binding_identifier(SPAN, value, self),
              true,
              self,
            )],
            None,
            self,
          ),
          await_expr.take_in(self),
        ),
        self,
      );
      return true;
    }
    false
  }

  /// transform `import('foo').then(({foo})=>{})`
  /// to `__vitePreload(async () => { let foo; return {foo} = await import('foo'); },...).then(({foo})=>{})`
  ///
  /// transform `import('foo').then((m) => m.prop)`
  /// to `__vitePreload(() => import('foo').then((m) => m.prop), ...)`
  pub fn rewrite_call_expr(&mut self, expr: &mut Expression<'a>) -> bool {
    // import(...).then(...)
    let Expression::CallExpression(call_expr) = expr else {
      return false;
    };
    let Expression::StaticMemberExpression(ref callee) = call_expr.callee else {
      return false;
    };
    if callee.property.name != "then"
      || !self.is_evaluation_import_with_static_specifier(&callee.object)
    {
      return false;
    }

    // Check if the .then() callback has a destructuring (ObjectPattern) parameter
    let destructuring_pat = call_expr.arguments.first().and_then(|arg| {
      let params = match arg {
        Argument::ArrowFunctionExpression(func) => &func.params,
        Argument::FunctionExpression(func) => &func.params,
        _ => return None,
      };
      match &params.items.first()?.pattern {
        BindingPattern::ObjectPattern(object_pat) => {
          Some(object_pat.clone_in(self.ast_builder.allocator()))
        }
        _ => None,
      }
    });
    if let Some(object_pat) = destructuring_pat {
      // For destructuring: replace only the import() in the callee with __vitePreload(...)
      // keeping the .then() call on the outside
      let Expression::StaticMemberExpression(callee) = &mut call_expr.callee else {
        unreachable!();
      };
      callee.object = self.construct_vite_preload_call(
        object_pat,
        Expression::new_await_expression(SPAN, callee.object.take_in(self), self),
      );
      walk_arguments(self, &mut call_expr.arguments);
      return true;
    }

    // For non-destructuring: wrap the entire import().then() expression
    walk_arguments(self, &mut call_expr.arguments);
    let import_then_expr = expr.take_in(self);
    *expr = self
      .vite_preload_call(Argument::from(Expression::new_arrow_returning(import_then_expr, self)));
    true
  }

  /// transform `import('foo')`
  /// to `__vitePreload(() => import('foo'),...)`
  pub fn rewrite_import_expr(&mut self, expr: &mut Expression<'a>) -> bool {
    if !Self::is_import_with_static_specifier(expr) {
      return false;
    }
    *expr = self
      .vite_preload_call(Argument::from(Expression::new_arrow_returning(expr.take_in(self), self)));
    true
  }

  pub fn construct_vite_preload_call(
    &mut self,
    object_pat: oxc::allocator::Box<'a, ObjectPattern<'a>>,
    await_expr: Expression<'a>,
  ) -> Expression<'a> {
    self.vite_preload_call(Argument::new_arrow_function_expression(
      SPAN,
      true,
      None,
      FormalParameters::boxed(SPAN, FormalParameterKind::Signature, [], None, self),
      None,
      ArrowFunctionBody::FunctionBody(FunctionBody::boxed(
        SPAN,
        [],
        {
          let mut statements = oxc::allocator::Vec::with_capacity_in(2, self);
          statements.push(Statement::new_variable_declaration(
            SPAN,
            VariableDeclarationKind::Const,
            [VariableDeclarator::new(
              SPAN,
              BindingPattern::ObjectPattern(object_pat.clone_in(self.ast_builder.allocator())),
              None,
              Some(await_expr),
              false,
              self,
            )],
            false,
            self,
          ));
          statements.push(Statement::new_return_statement(
            SPAN,
            Some(BindingPattern::ObjectPattern(object_pat).into_expression(self)),
            self,
          ));
          statements
        },
        self,
      )),
      self,
    ))
  }

  pub fn vite_preload_call(&mut self, argument: Argument<'a>) -> Expression<'a> {
    Expression::new_call_expression(
      SPAN,
      Expression::new_identifier(SPAN, "__vitePreload", self),
      None,
      {
        let append_import_meta_url = self.render_built_url || self.is_relative_base;
        let capacity = if append_import_meta_url { 3 } else { 2 };
        let mut items = oxc::allocator::Vec::with_capacity_in(capacity, self);

        items.push(argument);
        items.push(Argument::from(if self.is_modern {
          // Vite replaces markers after minification, so every preload call
          // needs a distinct identifier so that the markers are not merged by the minifier.
          let preload_marker_index = self.preload_marker_index;
          self.preload_marker_index += 1;
          let preload_marker_seed =
            format!("{}_{preload_marker_index:08x}", self.preload_marker_module_id);
          let preload_marker_hash =
            format!("{:0>32}", xxhash_with_base(preload_marker_seed.as_bytes(), 16));
          let preload_marker = format!("__VITE_PRELOAD__{preload_marker_hash}");
          Expression::new_id_ref_expr(SPAN, &preload_marker, self)
        } else {
          Expression::new_void_0(SPAN, self)
        }));
        if append_import_meta_url {
          items.push(Argument::new_static_member_expression(
            SPAN,
            Expression::new_import_meta(SPAN, self),
            IdentifierName::new(SPAN, "url", self),
            false,
            self,
          ));
        }
        items
      },
      false,
      self,
    )
  }
}
