//! rolldown's recurring AST constructions, as `new_*` associated functions on
//! extension traits implemented on the oxc AST types they build (`Expression`,
//! `Statement`, ...).
//!
//! Every helper is generic over `B: GetAstBuilder<'ast> + GetAllocator<'ast>` and takes
//! the builder as its **last** argument: oxc's per-type node constructors need
//! [`GetAstBuilder`](oxc::ast::builder::GetAstBuilder), and arena allocation of
//! `Vec`/`Str`/`Box` needs [`GetAllocator`]. oxc's
//! [`AstBuilder`](oxc::ast::builder::AstBuilder) implements both, so it (or any
//! rolldown/oxc context that forwards both traits) can be passed directly.
//!
//! Passing the builder last — rather than as a `self` receiver — is what lets a caller
//! borrow `&mut self` in the same call, e.g.
//! `Expression::new_id_ref_expr(SPAN, self.gen_name(), self)`.
//!
//! See `internal-docs/ast-construction/implementation.md`.

use oxc::{
  allocator::{self, CloneIn, GetAllocator, IntoIn},
  ast::{
    ast::{
      Argument, ArrowFunctionBody, ArrowFunctionExpression, AssignmentOperator, AssignmentTarget,
      BindingIdentifier, BindingPattern, BlockStatement, CallExpression, CatchClause,
      CatchParameter, ClassElement, ExportDefaultDeclarationKind, ExportSpecifier, Expression,
      FormalParameter, FormalParameterKind, FormalParameters, FunctionBody, FunctionType,
      IdentifierName, ImportDeclarationSpecifier, ImportOrExportKind, MemberExpression,
      ModuleExportName, ObjectExpression, ObjectPropertyKind, PropertyDefinitionType, PropertyKey,
      Statement, StringLiteral, VariableDeclarationKind, VariableDeclarator,
    },
    builder::GetAstBuilder,
  },
  span::{GetSpanMut, SPAN, Span},
};
use rolldown_common::{Interop, MemberExprProp};
use rolldown_utils::ecmascript::is_validate_identifier_name;

/// Options for [`StatementFactoryExt::new_esm_wrapper_stmt`].
pub struct EsmWrapperStmtOptions<'ast, 'data> {
  pub binding_name: &'data str,
  pub esm_fn_expr: Expression<'ast>,
  pub statements: allocator::Vec<'ast, Statement<'ast>>,
  pub profiler_name: Option<&'data str>,
  pub call_kind: EsmWrapperCallKind,
  pub body_kind: EsmWrapperBodyKind,
  pub decl_kind: EsmWrapperDeclKind,
  /// Calls emitted in the wrapper's optional dependency callback.
  pub async_deps: allocator::Vec<'ast, Expression<'ast>>,
  /// `Some` for the `__esmState` wrapper of a module that a deferred access observes
  /// (`import defer`).
  pub state: Option<EsmWrapperState<'ast>>,
}

/// The `__esmState` wrapper of a module that a deferred access observes (`import defer`):
/// `__esmState(() => { ... }, () => [init_y, ...], flags)`. The hoisted function passes
/// `arguments[0]`, the init function of the importer, to the new wrapper. A named parameter could
/// shadow a top-level binding that the body reads.
pub struct EsmWrapperState<'ast> {
  /// `() => [init_y, ...]`, the second argument.
  pub deps: Expression<'ast>,
  /// The module has its own top-level await: flag 2 of the third argument.
  pub own_tla: bool,
  /// Leading initializer statements evaluated before the module body starts.
  pub dependency_count: usize,
  /// `(__esmEnd, __esmFail)` for an async body (flag 1 of the third argument). The body becomes
  /// `try { ... } catch (e) { throw __esmFail(init_x, e) } __esmEnd(init_x);`, because a promise
  /// cannot tell synchronously that the body finished.
  pub end_and_fail: Option<(Expression<'ast>, Expression<'ast>)>,
}

#[derive(Clone, Copy)]
pub enum EsmWrapperCallKind {
  Plain,
  Pife,
}

#[derive(Clone, Copy)]
pub enum EsmWrapperBodyKind {
  Sync,
  Async,
}

#[derive(Clone, Copy)]
pub enum EsmWrapperDeclKind {
  Var,
  HoistedFunction,
  /// Forward the dynamic request flag on the first call to an inline async entry.
  HoistedAsyncEntry,
}

/// rolldown's recurring `Expression` constructions.
pub trait ExpressionFactoryExt<'ast> {
  /// A reference to `<name>` as an `Expression`, with the name copied into the arena.
  fn new_id_ref_expr<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    span: Span,
    name: &str,
    builder: &B,
  ) -> Expression<'ast> {
    Expression::new_identifier(span, oxc::ast::ast::Str::from_str_in(name, builder), builder)
  }

  /// `() => <expr>`
  fn new_arrow_returning<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    expr: Expression<'ast>,
    builder: &B,
  ) -> Expression<'ast> {
    Expression::new_arrow_function_expression(
      SPAN,
      false,
      None,
      FormalParameters::boxed(SPAN, FormalParameterKind::Signature, [], None, builder),
      None,
      ArrowFunctionBody::from(expr),
      builder,
    )
  }

  /// `<object>.<property>` as an `Expression`.
  fn new_member_access_expr<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    object: &str,
    property: &str,
    builder: &B,
  ) -> Expression<'ast> {
    Expression::from(MemberExpression::new_member_access(object, property, builder))
  }

  /// `<callee>(<arg>)`, optionally annotated `@__PURE__`.
  fn new_call_with_arg<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    callee: Expression<'ast>,
    arg: Expression<'ast>,
    pure: bool,
    builder: &B,
  ) -> Expression<'ast> {
    let mut call_expr = CallExpression::new(SPAN, callee, None, [], false, builder);
    call_expr.pure = pure;
    call_expr.arguments.push(arg.into());
    Expression::CallExpression(call_expr.into_in(builder.allocator()))
  }

  /// `Promise.resolve()`
  fn new_promise_resolve<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    builder: &B,
  ) -> Expression<'ast> {
    Expression::new_call_expression(
      SPAN,
      Expression::new_static_member_expression(
        SPAN,
        Expression::new_identifier(SPAN, "Promise", builder),
        IdentifierName::new(SPAN, "resolve", builder),
        false,
        builder,
      ),
      None,
      [],
      false,
      builder,
    )
  }

  /// `Promise.resolve().then(() => <expr>)`
  fn new_promise_resolve_then<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    expr: Expression<'ast>,
    builder: &B,
  ) -> Expression<'ast> {
    Expression::new_call_expression(
      SPAN,
      Expression::new_static_member_expression(
        SPAN,
        Expression::new_promise_resolve(builder),
        IdentifierName::new(SPAN, "then", builder),
        false,
        builder,
      ),
      None,
      [Argument::from(Expression::new_arrow_returning(expr, builder))],
      false,
      builder,
    )
  }

  /// `None` → `<call_expr>`; `Babel` → `__toESM(<call_expr>)`; `Node` → `__toESM(<call_expr>, 1)`.
  fn new_to_esm_call_with_interop<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    to_esm_fn_name: &str,
    call_expr: Expression<'ast>,
    interop: Option<Interop>,
    builder: &B,
  ) -> Expression<'ast> {
    let arguments = match interop {
      None => return call_expr,
      Some(Interop::Babel) => {
        oxc::allocator::Vec::from_value_in(Argument::from(call_expr), builder)
      }
      Some(Interop::Node) => oxc::allocator::Vec::from_iter_in(
        [Argument::from(call_expr), Argument::new_numeric_literal(SPAN, 1.0, None, builder)],
        builder,
      ),
    };
    Expression::new_call_expression(
      SPAN,
      Expression::new_identifier(
        SPAN,
        oxc::ast::ast::Str::from_str_in(to_esm_fn_name, builder),
        builder,
      ),
      None,
      arguments,
      false,
      builder,
    )
  }

  /// `(<a>, <b>)` — a parenthesized two-element sequence expression.
  fn new_seq_in_parens<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    a: Expression<'ast>,
    b: Expression<'ast>,
    builder: &B,
  ) -> Expression<'ast> {
    let mut expressions = oxc::allocator::Vec::with_capacity_in(2, builder);
    expressions.push(a);
    expressions.push(b);
    Expression::new_parenthesized_expression(
      SPAN,
      Expression::new_sequence_expression(SPAN, expressions, builder),
      builder,
    )
  }

  /// `<object>.<prop>.<prop>...` — chains member access for each prop, then sets the span.
  fn new_member_expr_or_ident_ref<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    object: Expression<'ast>,
    props: &[MemberExprProp],
    span: Span,
    builder: &B,
  ) -> Expression<'ast> {
    let mut cur = object;
    for prop in props {
      cur = if oxc::syntax::identifier::is_identifier_name(&prop.name) {
        Expression::new_static_member_expression(
          SPAN,
          cur,
          IdentifierName::new(
            prop.span,
            oxc::ast::ast::Str::from_str_in(&prop.name, builder),
            builder,
          ),
          prop.optional,
          builder,
        )
      } else {
        Expression::new_computed_member_expression(
          SPAN,
          cur,
          Expression::new_string_literal(
            prop.span,
            oxc::ast::ast::Str::from_str_in(&prop.name, builder),
            None,
            builder,
          ),
          prop.optional,
          builder,
        )
      };
    }
    *cur.span_mut() = span;
    cur
  }

  /// The props of `foo_exports.value.a` is `["value", "a"]`; here convert it to `(void 0).a`.
  #[inline]
  fn new_member_expr_with_void_zero_object<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    props: &[MemberExprProp],
    span: Span,
    builder: &B,
  ) -> Expression<'ast> {
    if props.is_empty() {
      Expression::new_void_0(SPAN, builder)
    } else {
      Expression::new_member_expr_or_ident_ref(
        Expression::new_void_0(SPAN, builder),
        &props[1..],
        span,
        builder,
      )
    }
  }

  /// `<callee>(<original_name as target>, "<original_name>")`, optionally `@__PURE__`. With
  /// `only_default`, `<callee>(<target>, "<original_name>", 1)`: the `__name` helper then keeps a
  /// static `name` member of the class.
  fn new_keep_name_call<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    original_name: &str,
    target: Expression<'ast>,
    callee: Expression<'ast>,
    pure: bool,
    only_default: bool,
    builder: &B,
  ) -> Expression<'ast> {
    Expression::new_call_expression_with_pure(
      SPAN,
      callee,
      None,
      {
        let mut items = oxc::allocator::Vec::with_capacity_in(3, builder);
        items.push(target.into());
        items.push(
          Expression::new_string_literal(
            SPAN,
            oxc::ast::ast::Str::from_str_in(original_name, builder),
            None,
            builder,
          )
          .into(),
        );
        if only_default {
          items.push(Argument::new_numeric_literal(SPAN, 1.0, None, builder));
        }
        items
      },
      false,
      pure,
      builder,
    )
  }

  /// `node_mode` ? `__toESM(<expr>, 1)` : `__toESM(<expr>)` (callee `to_esm_fn_expr`, `@__PURE__`).
  fn new_to_esm_wrapper<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    to_esm_fn_expr: Expression<'ast>,
    expr: Expression<'ast>,
    node_mode: bool,
    builder: &B,
  ) -> Expression<'ast> {
    let args = if node_mode {
      oxc::allocator::Vec::from_iter_in(
        [Argument::from(expr), Argument::new_numeric_literal(SPAN, 1.0, None, builder)],
        builder,
      )
    } else {
      oxc::allocator::Vec::from_value_in(Argument::from(expr), builder)
    };
    Expression::new_call_expression_with_pure(
      SPAN,
      to_esm_fn_expr,
      None,
      args,
      false,
      true,
      builder,
    )
  }

  /// `<call_expr>.then(() => <return_expr>)`
  fn new_callee_then_call<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    call_expr: Expression<'ast>,
    return_expr: Expression<'ast>,
    builder: &B,
  ) -> Expression<'ast> {
    Expression::new_call_expression(
      SPAN,
      Expression::new_static_member_expression(
        SPAN,
        call_expr,
        IdentifierName::new(SPAN, "then", builder),
        false,
        builder,
      ),
      None,
      [Argument::from(Expression::new_arrow_returning(return_expr, builder))],
      false,
      builder,
    )
  }
}

impl<'ast> ExpressionFactoryExt<'ast> for Expression<'ast> {}

/// rolldown's recurring `BindingIdentifier` constructions.
pub trait BindingIdentifierFactoryExt<'ast> {
  /// `<name>` as a `BindingIdentifier`, with the name copied into the arena.
  fn new_id<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    span: Span,
    name: &str,
    builder: &B,
  ) -> BindingIdentifier<'ast> {
    BindingIdentifier::new(span, oxc::ast::ast::Str::from_str_in(name, builder), builder)
  }
}

impl<'ast> BindingIdentifierFactoryExt<'ast> for BindingIdentifier<'ast> {}

/// rolldown's recurring `IdentifierName` constructions.
pub trait IdentifierNameFactoryExt<'ast> {
  /// `<name>` as an `IdentifierName`, with the name copied into the arena.
  fn new_id_name<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    span: Span,
    name: &str,
    builder: &B,
  ) -> IdentifierName<'ast> {
    IdentifierName::new(span, oxc::ast::ast::Str::from_str_in(name, builder), builder)
  }
}

impl<'ast> IdentifierNameFactoryExt<'ast> for IdentifierName<'ast> {}

/// rolldown's recurring `MemberExpression` constructions.
pub trait MemberExpressionFactoryExt<'ast> {
  /// `<object>.<property>` as a `MemberExpression`.
  fn new_member_access<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    object: &str,
    property: &str,
    builder: &B,
  ) -> MemberExpression<'ast> {
    MemberExpression::new_static_member_expression(
      SPAN,
      Expression::new_id_ref_expr(SPAN, object, builder),
      IdentifierName::new_id_name(SPAN, property, builder),
      false,
      builder,
    )
  }
}

impl<'ast> MemberExpressionFactoryExt<'ast> for MemberExpression<'ast> {}

/// rolldown's recurring `ObjectPropertyKind` constructions.
pub trait ObjectPropertyKindFactoryExt<'ast> {
  /// `<key>: () => <expr>` — a lazy-export object property. The key `__proto__` is always
  /// computed: a plain `__proto__:` sets the object's prototype instead of adding a property.
  fn new_lazy_export_property<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    key: &str,
    expr: Expression<'ast>,
    computed: bool,
    builder: &B,
  ) -> ObjectPropertyKind<'ast> {
    ObjectPropertyKind::new_object_property(
      SPAN,
      if computed || key == "__proto__" {
        PropertyKey::new_string_literal(
          SPAN,
          oxc::ast::ast::Str::from_str_in(key, builder),
          None,
          builder,
        )
      } else {
        PropertyKey::new_static_identifier(
          SPAN,
          oxc::ast::ast::Str::from_str_in(key, builder),
          builder,
        )
      },
      Expression::new_arrow_returning(expr, builder),
      false,
      builder,
    )
  }
}

impl<'ast> ObjectPropertyKindFactoryExt<'ast> for ObjectPropertyKind<'ast> {}

/// rolldown's recurring `ClassElement` constructions.
pub trait ClassElementFactoryExt<'ast> {
  /// `static { <callee>(this, "<name>"); }`. See [`ExpressionFactoryExt::new_keep_name_call`] for
  /// `only_default`.
  fn new_static_block_keep_name<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    name: &str,
    callee: Expression<'ast>,
    only_default: bool,
    builder: &B,
  ) -> ClassElement<'ast> {
    ClassElement::new_static_block(
      SPAN,
      [Statement::new_expression_statement(
        SPAN,
        Expression::new_keep_name_call(
          name,
          Expression::new_this_expression(SPAN, builder),
          callee,
          false,
          only_default,
          builder,
        ),
        builder,
      )],
      builder,
    )
  }

  /// `static #<key> = <callee>(this, "<name>");`. See
  /// [`ExpressionFactoryExt::new_keep_name_call`] for `only_default`.
  fn new_private_static_field_keep_name<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    key: &str,
    name: &str,
    callee: Expression<'ast>,
    only_default: bool,
    builder: &B,
  ) -> ClassElement<'ast> {
    ClassElement::new_property_definition(
      SPAN,
      PropertyDefinitionType::PropertyDefinition,
      [],
      PropertyKey::new_private_identifier(
        SPAN,
        oxc::ast::ast::Str::from_str_in(key, builder),
        builder,
      ),
      None,
      Some(Expression::new_keep_name_call(
        name,
        Expression::new_this_expression(SPAN, builder),
        callee,
        false,
        only_default,
        builder,
      )),
      true, // static
      false,
      false,
      false,
      false,
      false,
      None,
      builder,
    )
  }
}

impl<'ast> ClassElementFactoryExt<'ast> for ClassElement<'ast> {}

/// rolldown's recurring `CallExpression` constructions.
pub trait CallExpressionFactoryExt<'ast> {
  /// `__reExport(<first>, <second>)` (callee provided as `re_export_fn_ref`).
  fn new_re_export_call<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    re_export_fn_ref: Expression<'ast>,
    first_arg: Expression<'ast>,
    second_arg: Expression<'ast>,
    builder: &B,
  ) -> CallExpression<'ast> {
    let args = oxc::allocator::Vec::from_iter_in([first_arg.into(), second_arg.into()], builder);
    CallExpression::new(SPAN, re_export_fn_ref, None, args, false, builder)
  }

  /// `<expr>.then(n => n.<property_name>)`, or with `module`
  /// `<expr>.then(n => (n = <module>, n.<property_name>))`
  fn new_then_extract_property<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    expr: Expression<'ast>,
    module: Option<Expression<'ast>>,
    property_name: &str,
    builder: &B,
  ) -> allocator::Box<'ast, CallExpression<'ast>> {
    debug_assert!(is_validate_identifier_name(property_name));
    // `n.<property_name>`
    let member = Expression::new_static_member_expression(
      SPAN,
      Expression::new_identifier(SPAN, "n", builder),
      IdentifierName::new(SPAN, oxc::ast::ast::Str::from_str_in(property_name, builder), builder),
      false,
      builder,
    );
    then_with_arrow_callback(expr, module, allocator::Vec::from_value_in(member, builder), builder)
  }

  /// `<expr>.then(n => (n.<wrapper_name>()..., n.<namespace_name>))`, or with `module`
  /// `<expr>.then(n => (n = <module>, n.<wrapper_name>()..., n.<namespace_name>))`
  fn new_then_call_esm_wrappers_with_namespace<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    expr: Expression<'ast>,
    module: Option<Expression<'ast>>,
    wrapper_names: &[&str],
    namespace_name: &str,
    builder: &B,
  ) -> allocator::Box<'ast, CallExpression<'ast>> {
    let mut expressions = allocator::Vec::with_capacity_in(wrapper_names.len() + 1, builder);
    for wrapper_name in wrapper_names {
      debug_assert!(is_validate_identifier_name(wrapper_name));
      let wrapper_member = Expression::new_static_member_expression(
        SPAN,
        Expression::new_identifier(SPAN, "n", builder),
        IdentifierName::new(SPAN, oxc::ast::ast::Str::from_str_in(wrapper_name, builder), builder),
        false,
        builder,
      );
      expressions.push(Expression::new_call_expression(
        SPAN,
        wrapper_member,
        None,
        [],
        false,
        builder,
      ));
    }
    debug_assert!(is_validate_identifier_name(namespace_name));
    let namespace_member = Expression::new_static_member_expression(
      SPAN,
      Expression::new_identifier(SPAN, "n", builder),
      IdentifierName::new(SPAN, oxc::ast::ast::Str::from_str_in(namespace_name, builder), builder),
      false,
      builder,
    );
    expressions.push(namespace_member);
    then_with_arrow_callback(expr, module, expressions, builder)
  }

  /// `<expr>.then(n => __toESM(n.<property_name>()))`, or with `module`
  /// `<expr>.then(n => (n = <module>, __toESM(n.<property_name>())))`
  fn new_then_call_cjs_wrapper_with_to_esm<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    expr: Expression<'ast>,
    module: Option<Expression<'ast>>,
    property_name: &str,
    to_esm_fn_expr: Expression<'ast>,
    node_mode: bool,
    builder: &B,
  ) -> allocator::Box<'ast, CallExpression<'ast>> {
    let member_expr = Expression::new_static_member_expression(
      SPAN,
      Expression::new_identifier(SPAN, "n", builder),
      IdentifierName::new(SPAN, oxc::ast::ast::Str::from_str_in(property_name, builder), builder),
      false,
      builder,
    );
    let wrapper_call = Expression::new_call_expression(SPAN, member_expr, None, [], false, builder);
    let to_esm_call =
      Expression::new_to_esm_wrapper(to_esm_fn_expr, wrapper_call, node_mode, builder);
    then_with_arrow_callback(
      expr,
      module,
      allocator::Vec::from_value_in(to_esm_call, builder),
      builder,
    )
  }
}

impl<'ast> CallExpressionFactoryExt<'ast> for CallExpression<'ast> {}

/// rolldown's recurring `Statement` constructions.
pub trait StatementFactoryExt<'ast> {
  /// `var <name> = <init>;`
  fn new_var_decl<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    name: &str,
    init: Expression<'ast>,
    builder: &B,
  ) -> Statement<'ast> {
    let declarations = oxc::allocator::Vec::from_value_in(
      VariableDeclarator::new(
        SPAN,
        BindingPattern::new_binding_identifier(
          SPAN,
          oxc::ast::ast::Str::from_str_in(name, builder),
          builder,
        ),
        None,
        Some(init),
        false,
        builder,
      ),
      builder,
    );

    Statement::new_variable_declaration(
      SPAN,
      VariableDeclarationKind::Var,
      declarations,
      false,
      builder,
    )
  }

  /// `var <name>;`
  fn new_var_decl_no_init<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    name: &str,
    builder: &B,
  ) -> Statement<'ast> {
    let declarations = oxc::allocator::Vec::from_value_in(
      VariableDeclarator::new(
        SPAN,
        BindingPattern::new_binding_identifier(
          SPAN,
          oxc::ast::ast::Str::from_str_in(name, builder),
          builder,
        ),
        None,
        None,
        false,
        builder,
      ),
      builder,
    );

    Statement::new_variable_declaration(
      SPAN,
      VariableDeclarationKind::Var,
      declarations,
      false,
      builder,
    )
  }

  /// `export default <expr>`
  fn new_export_default_stmt<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    expr: Expression<'ast>,
    builder: &B,
  ) -> Statement<'ast> {
    Statement::new_export_default_declaration(
      SPAN,
      ExportDefaultDeclarationKind::from(expr),
      builder,
    )
  }

  /// `module.exports = <expr>`
  fn new_module_exports_stmt<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    expr: Expression<'ast>,
    builder: &B,
  ) -> Statement<'ast> {
    Statement::new_expression_statement(
      SPAN,
      Expression::new_assignment_expression(
        SPAN,
        AssignmentOperator::Assign,
        AssignmentTarget::new_static_member_expression(
          SPAN,
          Expression::new_identifier(SPAN, "module", builder),
          IdentifierName::new(SPAN, "exports", builder),
          false,
          builder,
        ),
        expr,
        builder,
      ),
      builder,
    )
  }

  /// `export { <local> as <exported>, ... };`.
  fn new_export_named_stmt<'a, T, I, B>(specifiers: I, builder: &B) -> Statement<'ast>
  where
    T: AsRef<str> + 'a,
    I: Iterator<Item = (&'a T, &'a (T, bool))>,
    B: GetAstBuilder<'ast> + GetAllocator<'ast>,
  {
    Statement::new_export_named_declaration(
      SPAN,
      oxc::allocator::Vec::from_iter_in(
        specifiers.into_iter().map(|(local, (exported, legal_ident))| {
          ExportSpecifier::new(
            SPAN,
            ModuleExportName::new_identifier_reference(
              SPAN,
              oxc::ast::ast::Str::from_str_in(local.as_ref(), builder),
              builder,
            ),
            if *legal_ident {
              ModuleExportName::new_identifier_name(
                SPAN,
                oxc::ast::ast::Str::from_str_in(exported.as_ref(), builder),
                builder,
              )
            } else {
              ModuleExportName::new_string_literal(
                SPAN,
                oxc::ast::ast::Str::from_str_in(exported.as_ref(), builder),
                None,
                builder,
              )
            },
            ImportOrExportKind::Value,
            builder,
          )
        }),
        builder,
      ),
      ImportOrExportKind::Value,
      builder,
    )
  }

  /// `import * as <as_name> from "<source>";`
  fn new_import_star_stmt<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    source: &str,
    as_name: &str,
    builder: &B,
  ) -> Statement<'ast> {
    let specifiers = oxc::allocator::Vec::from_value_in(
      ImportDeclarationSpecifier::new_import_namespace_specifier(
        SPAN,
        BindingIdentifier::new(SPAN, oxc::ast::ast::Str::from_str_in(as_name, builder), builder),
        builder,
      ),
      builder,
    );
    Statement::new_import_declaration(
      SPAN,
      Some(specifiers),
      StringLiteral::new(SPAN, oxc::ast::ast::Str::from_str_in(source, builder), None, builder),
      None,
      None,
      ImportOrExportKind::Value,
      builder,
    )
  }

  /// `var <binding_name> = __commonJS(... (<params>) => { <statements> } ...)`
  ///
  /// The closure is an arrow function, so it binds only `params`. The `this` and `arguments` of
  /// the module resolve past it.
  #[expect(clippy::too_many_arguments)]
  fn new_commonjs_wrapper_stmt<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    binding_name: &str,
    commonjs_expr: Expression<'ast>,
    statements: allocator::Vec<'ast, Statement<'ast>>,
    params: &[&str],
    shared_cjs_key: Option<u32>,
    profiler_names: bool,
    stable_id: &str,
    is_async: bool,
    builder: &B,
  ) -> Statement<'ast> {
    let params = FormalParameters::boxed(
      SPAN,
      FormalParameterKind::Signature,
      oxc::allocator::Vec::from_iter_in(
        params.iter().map(|name| {
          FormalParameter::new(
            SPAN,
            [],
            BindingPattern::new_binding_identifier(
              SPAN,
              oxc::ast::ast::Str::from_str_in(name, builder),
              builder,
            ),
            None,
            None,
            false,
            None,
            false,
            false,
            builder,
          )
        }),
        builder,
      ),
      None,
      builder,
    );
    let body = FunctionBody::boxed(SPAN, [], statements, builder);
    let mut commonjs_call_expr =
      CallExpression::new_with_pure(SPAN, commonjs_expr, None, [], false, true, builder);
    let mut arrow_expr = ArrowFunctionExpression::boxed(
      SPAN,
      is_async,
      None,
      params,
      None,
      ArrowFunctionBody::FunctionBody(body),
      builder,
    );
    arrow_expr.pife = true;
    if profiler_names {
      let obj_expr = ObjectExpression::boxed(
        SPAN,
        [ObjectPropertyKind::new_object_property(
          SPAN,
          PropertyKey::new_static_string_literal(
            SPAN,
            oxc::ast::ast::Str::from_str_in(stable_id, builder),
            None,
            builder,
          ),
          Expression::ArrowFunctionExpression(arrow_expr),
          false,
          builder,
        )],
        builder,
      );
      commonjs_call_expr.arguments.push(Argument::ObjectExpression(obj_expr));
    } else {
      commonjs_call_expr.arguments.push(Argument::ArrowFunctionExpression(arrow_expr));
    }
    if let Some(key) = shared_cjs_key {
      commonjs_call_expr.arguments.push(Argument::new_numeric_literal(
        SPAN,
        key.into(),
        None,
        builder,
      ));
    }
    Statement::new_var_decl(
      binding_name,
      Expression::CallExpression(commonjs_call_expr.into_in(builder.allocator())),
      builder,
    )
  }

  /// `var <binding_name> = __esm(... () => { <statements> } ...)`
  /// or, for order wrappers that must be callable across chunk cycles before assignment:
  /// `function <binding_name>() { return (<binding_name> = __esm(... () => { <statements> } ...))(); }`
  fn new_esm_wrapper_stmt<B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
    options: EsmWrapperStmtOptions<'ast, '_>,
    builder: &B,
  ) -> Statement<'ast> {
    let EsmWrapperStmtOptions {
      binding_name,
      esm_fn_expr,
      statements,
      profiler_name,
      call_kind,
      body_kind,
      decl_kind,
      state,
      async_deps,
    } = options;
    let has_state = state.is_some();
    let (state_deps, state_flags, end_and_fail, dependency_count) = match state {
      Some(EsmWrapperState { deps, own_tla, end_and_fail, dependency_count }) => {
        debug_assert_eq!(end_and_fail.is_some(), matches!(body_kind, EsmWrapperBodyKind::Async));
        let flags = u8::from(end_and_fail.is_some()) | (u8::from(own_tla) << 1);
        (Some(deps), flags, end_and_fail, if own_tla { dependency_count } else { 0 })
      }
      None => (None, 0, None, 0),
    };
    let statements = match end_and_fail {
      Some((end_expr, fail_expr)) => esm_state_async_body(
        binding_name,
        statements,
        dependency_count,
        end_expr,
        fail_expr,
        builder,
      ),
      None => statements,
    };
    let params = FormalParameters::boxed(SPAN, FormalParameterKind::Signature, [], None, builder);
    let body = FunctionBody::boxed(SPAN, [], statements, builder);
    let mut esm_call_expr = CallExpression::new(SPAN, esm_fn_expr, None, [], false, builder);
    let mut arrow_expr = ArrowFunctionExpression::boxed(
      SPAN,
      matches!(body_kind, EsmWrapperBodyKind::Async),
      None,
      params,
      None,
      ArrowFunctionBody::FunctionBody(body),
      builder,
    );
    arrow_expr.pife = matches!(call_kind, EsmWrapperCallKind::Pife);
    if let Some(stable_id) = profiler_name {
      let obj_expr = ObjectExpression::boxed(
        SPAN,
        [ObjectPropertyKind::new_object_property(
          SPAN,
          PropertyKey::new_static_string_literal(
            SPAN,
            oxc::ast::ast::Str::from_str_in(stable_id, builder),
            None,
            builder,
          ),
          Expression::ArrowFunctionExpression(arrow_expr),
          false,
          builder,
        )],
        builder,
      );
      // Ordinary profiled wrappers accept the object. A state wrapper takes a callable,
      // so extract the arrow after the property initializer gives it the module's name.
      let arg = if has_state {
        Expression::new_computed_member_expression(
          SPAN,
          Expression::ObjectExpression(obj_expr),
          Expression::new_string_literal(
            SPAN,
            oxc::ast::ast::Str::from_str_in(stable_id, builder),
            None,
            builder,
          ),
          false,
          builder,
        )
        .into()
      } else {
        Argument::ObjectExpression(obj_expr)
      };
      esm_call_expr.arguments.push(arg);
    } else {
      esm_call_expr.arguments.push(Argument::ArrowFunctionExpression(arrow_expr));
    }
    if let Some(deps) = state_deps {
      esm_call_expr.arguments.push(deps.into());
      if state_flags != 0 {
        esm_call_expr.arguments.push(
          Expression::new_numeric_literal(SPAN, f64::from(state_flags), None, builder).into(),
        );
      }
    } else if !async_deps.is_empty() {
      // `() => init_a()`, or `() => (init_a(), init_b())`
      let deps = if async_deps.len() == 1 {
        async_deps.into_iter().next().expect("one dependency call")
      } else {
        Expression::new_parenthesized_expression(
          SPAN,
          Expression::new_sequence_expression(SPAN, async_deps, builder),
          builder,
        )
      };
      esm_call_expr.arguments.push(Argument::from(Expression::new_arrow_returning(deps, builder)));
    }
    // An eager async sibling can use a state record for startup errors
    // and still need a lexical arrow for top-level `arguments` or `eval`.
    // Only records reachable from deferred reads must be hoisted.
    // See internal-docs/import-defer/implementation.md#top-level-await.
    if matches!(decl_kind, EsmWrapperDeclKind::Var) {
      debug_assert!(!has_state || matches!(body_kind, EsmWrapperBodyKind::Async));
      return Statement::new_var_decl(
        binding_name,
        Expression::CallExpression(esm_call_expr.into_in(builder.allocator())),
        builder,
      );
    }
    let assignment_expr = Expression::new_assignment_expression(
      SPAN,
      AssignmentOperator::Assign,
      AssignmentTarget::new_assignment_target_identifier(
        SPAN,
        oxc::ast::ast::Str::from_str_in(binding_name, builder),
        builder,
      ),
      Expression::CallExpression(esm_call_expr.into_in(builder.allocator())),
      builder,
    );
    let mut call_expr = CallExpression::new(SPAN, assignment_expr, None, [], false, builder);
    if has_state || matches!(decl_kind, EsmWrapperDeclKind::HoistedAsyncEntry) {
      // Forward the tracked caller or the dynamic request flag. A first
      // dynamic call that loses its flag could throw synchronously.
      // See internal-docs/import-defer/implementation.md#top-level-await.
      call_expr.arguments.push(
        Expression::new_computed_member_expression(
          SPAN,
          Expression::new_identifier(SPAN, "arguments", builder),
          Expression::new_numeric_literal(SPAN, 0.0, None, builder),
          false,
          builder,
        )
        .into(),
      );
    }
    let call_expr = Expression::CallExpression(call_expr.into_in(builder.allocator()));
    Statement::new_function_declaration(
      SPAN,
      FunctionType::FunctionDeclaration,
      Some(BindingIdentifier::new(
        SPAN,
        oxc::ast::ast::Str::from_str_in(binding_name, builder),
        builder,
      )),
      false,
      false,
      false,
      None,
      None,
      FormalParameters::boxed(SPAN, FormalParameterKind::Signature, [], None, builder),
      None,
      Some(FunctionBody::boxed(
        SPAN,
        [],
        [Statement::new_return_statement(SPAN, Some(call_expr), builder)],
        builder,
      )),
      builder,
    )
  }
}

impl<'ast> StatementFactoryExt<'ast> for Statement<'ast> {}

/// Preserve the origin of a throw from the static requests of a TLA module.
fn esm_state_try_stmt<'ast, B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
  binding_name: &str,
  statements: allocator::Vec<'ast, Statement<'ast>>,
  fail: Expression<'ast>,
  dependency: bool,
  builder: &B,
) -> Statement<'ast> {
  let mut fail_call = CallExpression::new(
    SPAN,
    fail,
    None,
    [
      Expression::new_id_ref_expr(SPAN, binding_name, builder).into(),
      Expression::new_id_ref_expr(SPAN, "e", builder).into(),
    ],
    false,
    builder,
  );
  if dependency {
    fail_call.arguments.push(Expression::new_boolean_literal(SPAN, true, builder).into());
  }
  let fail_call = Expression::CallExpression(fail_call.into_in(builder.allocator()));
  let handler = CatchClause::boxed(
    SPAN,
    Some(CatchParameter::new(
      SPAN,
      BindingPattern::new_binding_identifier(
        SPAN,
        oxc::ast::ast::Str::from_str_in("e", builder),
        builder,
      ),
      None,
      builder,
    )),
    BlockStatement::boxed(
      SPAN,
      [Statement::new_throw_statement(SPAN, fail_call, builder)],
      builder,
    ),
    builder,
  );
  Statement::new_try_statement(
    SPAN,
    BlockStatement::boxed(SPAN, statements, builder),
    Some(handler),
    None,
    builder,
  )
}

/// `try { <statements> } catch (e) { throw __esmFail(init_x, e) } __esmEnd(init_x);`
fn esm_state_async_body<'ast, B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
  binding_name: &str,
  mut statements: allocator::Vec<'ast, Statement<'ast>>,
  dependency_count: usize,
  end_expr: Expression<'ast>,
  fail_expr: Expression<'ast>,
  builder: &B,
) -> allocator::Vec<'ast, Statement<'ast>> {
  let mut body = allocator::Vec::new_in(builder);

  if dependency_count != 0 {
    let dependencies = allocator::Vec::from_iter_in(statements.drain(..dependency_count), builder);
    body.push(esm_state_try_stmt(
      binding_name,
      dependencies,
      fail_expr.clone_in(builder.allocator()),
      true,
      builder,
    ));
  }
  body.push(esm_state_try_stmt(binding_name, statements, fail_expr, false, builder));
  let end_call = Expression::new_call_expression(
    SPAN,
    end_expr,
    None,
    [Expression::new_id_ref_expr(SPAN, binding_name, builder).into()],
    false,
    builder,
  );
  body.push(Statement::new_expression_statement(SPAN, end_call, builder));
  body
}

/// `<expr>.then(n => (<expressions>))`, or `<expr>.then(n => (n = <module>, <expressions>))`
/// when the callback must first replace what the promise resolved to.
fn then_with_arrow_callback<'ast, B: GetAstBuilder<'ast> + GetAllocator<'ast>>(
  expr: Expression<'ast>,
  module: Option<Expression<'ast>>,
  mut expressions: allocator::Vec<'ast, Expression<'ast>>,
  builder: &B,
) -> allocator::Box<'ast, CallExpression<'ast>> {
  if let Some(module) = module {
    let assignment = Expression::new_assignment_expression(
      SPAN,
      AssignmentOperator::Assign,
      AssignmentTarget::new_assignment_target_identifier(SPAN, "n", builder),
      module,
      builder,
    );
    expressions.insert(0, assignment);
  }
  let return_expr = if expressions.len() == 1 {
    expressions.pop().expect("one expression")
  } else {
    Expression::new_parenthesized_expression(
      SPAN,
      Expression::new_sequence_expression(SPAN, expressions, builder),
      builder,
    )
  };
  let arrow_fn = Argument::new_arrow_function_expression(
    SPAN,
    false,
    None,
    FormalParameters::boxed(
      SPAN,
      FormalParameterKind::ArrowFormalParameters,
      [FormalParameter::new(
        SPAN,
        [],
        BindingPattern::new_binding_identifier(SPAN, "n", builder),
        None,
        None,
        false,
        None,
        false,
        false,
        builder,
      )],
      None,
      builder,
    ),
    None,
    ArrowFunctionBody::from(return_expr),
    builder,
  );
  let callee = Expression::new_static_member_expression(
    SPAN,
    expr,
    IdentifierName::new(SPAN, "then", builder),
    false,
    builder,
  );
  CallExpression::boxed(SPAN, callee, None, [arrow_fn], false, builder)
}
