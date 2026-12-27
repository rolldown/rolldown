use oxc::allocator::GetAllocator;
use oxc::ast::builder::AstBuilder;
use oxc::{
  allocator::{CloneIn as _, TakeIn as _},
  ast::ast::{
    Argument, ArrowFunctionBody, ArrowFunctionExpression, BindingPattern, BindingProperty,
    ChainElement, Expression, FormalParameter, FormalParameterKind, FormalParameters, Function,
    FunctionBody, IdentifierName, ImportPhase, ObjectPattern, PropertyKey, Statement,
    StaticMemberExpression, VariableDeclaration, VariableDeclarationKind, VariableDeclarator,
  },
  ast_visit::{Visit, walk_js_mut::walk_arguments},
  semantic::ScopeFlags,
  span::SPAN,
};
use rolldown_ecmascript_utils::{BindingPatternExt as _, ExpressionFactoryExt as _};
use rolldown_utils::xxhash::xxhash_with_base;

use super::ast_visit::{BuildImportAnalysisVisitor, PRELOAD_METHOD, PRELOAD_THUNK_METHOD};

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
      used_helpers: vec![],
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
  /// to `__vitePreloadThunk(() => import('foo').then((m) => () => m.prop), ...)`
  ///
  /// transform `import('foo').then((m) => m.prop, onRejected)`
  /// to `__vitePreload(() => import('foo').then((m) => () => m.prop), ...).then((f) => f?.(), onRejected)`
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
        BindingPattern::ObjectPattern(object_pat) => self.factory_pattern(object_pat),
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

    // The callbacks must run outside `__vitePreload`: it reports a rejected factory as a preload
    // error, and a failed CSS preload rejects before the factory runs, so `onRejected` must be
    // outside to see it. The factory keeps `(m) => () => body`, so tree shaking still sees what `m`
    // reads. `__vitePreloadThunk` runs the body. With `onRejected`, which must not see an error of
    // the body, `.then((f) => f?.(), onRejected)` runs it instead.
    if !call_expr.arguments.first().is_some_and(Self::is_deferrable_callback) {
      return false;
    }
    walk_arguments(self, &mut call_expr.arguments);
    let has_on_rejected = call_expr.arguments.len() > 1;
    let mut callback = std::mem::replace(&mut call_expr.arguments[0], self.thunk_runner());
    self.defer_callback_body(&mut callback);
    let Expression::StaticMemberExpression(callee) = &mut call_expr.callee else {
      unreachable!();
    };
    let import_then = Expression::new_call_expression(
      SPAN,
      Expression::new_static_member_expression(
        SPAN,
        callee.object.take_in(self),
        IdentifierName::new(SPAN, "then", self),
        false,
        self,
      ),
      None,
      [callback],
      false,
      self,
    );
    let factory = Argument::from(Expression::new_arrow_returning(import_then, self));
    if has_on_rejected {
      callee.object = self.vite_preload_call(PRELOAD_METHOD, factory);
    } else {
      *expr = self.vite_preload_call(PRELOAD_THUNK_METHOD, factory);
    }
    true
  }

  /// The pattern that the factory destructures from the namespace. It reads only the top-level
  /// keys: each value becomes the first name it binds, so nested patterns and defaults run outside,
  /// on the result. A key computed at runtime would run twice, so such a pattern gets none.
  pub fn factory_pattern(
    &self,
    object_pat: &oxc::allocator::Box<'a, ObjectPattern<'a>>,
  ) -> Option<oxc::allocator::Box<'a, ObjectPattern<'a>>> {
    if object_pat.properties.iter().any(|prop| prop.key.static_name().is_none()) {
      return None;
    }
    let mut object_pat = object_pat.clone_in(self.ast_builder.allocator());
    for prop in &mut object_pat.properties {
      if !prop.value.is_binding_identifier() {
        let name = prop.value.get_binding_identifiers().first()?.name;
        prop.value = BindingPattern::new_binding_identifier(SPAN, name, self);
      }
    }
    Some(object_pat)
  }

  /// `.then()` passes one argument, the namespace, which is never `undefined`. So the parameters
  /// bind without running code when each is a plain name and only the first has a default. The
  /// body must not redeclare a parameter: moved into the thunk, it would start as `undefined`.
  fn is_deferrable_callback(arg: &Argument<'a>) -> bool {
    let (params, body) = match arg {
      Argument::ArrowFunctionExpression(func) => match &func.body {
        ArrowFunctionBody::FunctionBody(body) => (&func.params, Some(&**body)),
        _ => (&func.params, None),
      },
      Argument::FunctionExpression(func) if !func.generator => (&func.params, func.body.as_deref()),
      _ => return false,
    };
    let mut names = Vec::with_capacity(params.items.len() + 1);
    for (index, param) in params.items.iter().enumerate() {
      let BindingPattern::BindingIdentifier(id) = &param.pattern else { return false };
      if index > 0 && param.initializer.is_some() {
        return false;
      }
      names.push(id.name.as_str());
    }
    if let Some(rest) = &params.rest {
      let BindingPattern::BindingIdentifier(id) = &rest.rest.argument else { return false };
      names.push(id.name.as_str());
    }
    body.is_none_or(|body| {
      let mut finder = RedeclarationFinder { names: &names, found: false };
      finder.visit_function_body(body);
      !finder.found
    })
  }

  /// `(m) => body` to `(m) => () => body`, and `function (m) { body }` to
  /// `function (m) { return () => { body } }`. `async` moves to the inner arrow.
  fn defer_callback_body(&self, callback: &mut Argument<'a>) {
    match callback {
      Argument::ArrowFunctionExpression(func) => {
        let thunk = self.new_thunk(std::mem::take(&mut func.r#async), func.body.take_in(self));
        func.body = ArrowFunctionBody::from(thunk);
      }
      Argument::FunctionExpression(func) => {
        let is_async = std::mem::take(&mut func.r#async);
        let body = func.body.as_mut().expect("a function expression has a body");
        // Directives stay on the outer function, so it keeps its strictness.
        let inner = FunctionBody::boxed(SPAN, [], body.statements.take_in(self), self);
        let thunk = self.new_thunk(is_async, ArrowFunctionBody::FunctionBody(inner));
        body.statements.push(Statement::new_return_statement(SPAN, Some(thunk), self));
      }
      _ => unreachable!(),
    }
  }

  /// `() => body`
  fn new_thunk(&self, is_async: bool, body: ArrowFunctionBody<'a>) -> Expression<'a> {
    Expression::new_arrow_function_expression(
      SPAN,
      is_async,
      None,
      FormalParameters::boxed(SPAN, FormalParameterKind::ArrowFormalParameters, [], None, self),
      None,
      body,
      self,
    )
  }

  /// `(f) => f?.()`, because `__vitePreload` resolves to `undefined` when the page prevents a
  /// `vite:preloadError`.
  fn thunk_runner(&self) -> Argument<'a> {
    Argument::new_arrow_function_expression(
      SPAN,
      false,
      None,
      FormalParameters::boxed(
        SPAN,
        FormalParameterKind::ArrowFormalParameters,
        [FormalParameter::new(
          SPAN,
          [],
          BindingPattern::new_binding_identifier(SPAN, "f", self),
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
      ArrowFunctionBody::from(Expression::new_chain_expression(
        SPAN,
        ChainElement::new_call_expression(
          SPAN,
          Expression::new_identifier(SPAN, "f", self),
          None,
          [],
          true,
          self,
        ),
        self,
      )),
      self,
    )
  }

  /// transform `import('foo')`
  /// to `__vitePreload(() => import('foo'),...)`
  pub fn rewrite_import_expr(&mut self, expr: &mut Expression<'a>) -> bool {
    if !Self::is_import_with_static_specifier(expr) {
      return false;
    }
    let factory = Argument::from(Expression::new_arrow_returning(expr.take_in(self), self));
    *expr = self.vite_preload_call(PRELOAD_METHOD, factory);
    true
  }

  pub fn construct_vite_preload_call(
    &mut self,
    object_pat: oxc::allocator::Box<'a, ObjectPattern<'a>>,
    await_expr: Expression<'a>,
  ) -> Expression<'a> {
    let factory = Argument::new_arrow_function_expression(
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
    );
    self.vite_preload_call(PRELOAD_METHOD, factory)
  }

  pub fn vite_preload_call(
    &mut self,
    helper: &'static str,
    argument: Argument<'a>,
  ) -> Expression<'a> {
    if !self.used_helpers.contains(&helper) {
      self.used_helpers.push(helper);
    }
    Expression::new_call_expression(
      SPAN,
      Expression::new_identifier(SPAN, helper, self),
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

/// Finds a `var` or function declaration in the visited function body that binds one of `names`.
struct RedeclarationFinder<'n> {
  names: &'n [&'n str],
  found: bool,
}

impl<'a> Visit<'a> for RedeclarationFinder<'_> {
  fn visit_variable_declaration(&mut self, decl: &VariableDeclaration<'a>) {
    if decl.kind.is_var() {
      self.found |= decl.declarations.iter().any(|declarator| {
        declarator
          .id
          .get_binding_identifiers()
          .iter()
          .any(|id| self.names.contains(&id.name.as_str()))
      });
    }
  }

  // A nested function has its own scope, but a function declaration binds its name in this one.
  fn visit_function(&mut self, func: &Function<'a>, _flags: ScopeFlags) {
    self.found |= func.is_declaration()
      && func.id.as_ref().is_some_and(|id| self.names.contains(&id.name.as_str()));
  }

  fn visit_arrow_function_expression(&mut self, _arrow: &ArrowFunctionExpression<'a>) {}
}
