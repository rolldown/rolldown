use oxc::ast::ast::{self, Expression, IdentifierReference};
use oxc::span::GetSpanMut;
use rolldown_common::SymbolRef;
use rolldown_ecmascript_utils::ExpressionExt;

use super::ScopeHoistingFinalizer;

fn finalized_reference_expr_mut<'a, 'ast>(
  expr: &'a mut Expression<'ast>,
) -> &'a mut Expression<'ast> {
  match expr {
    Expression::ParenthesizedExpression(expr) => finalized_reference_expr_mut(&mut expr.expression),
    Expression::SequenceExpression(expr) => finalized_reference_expr_mut(
      expr.expressions.last_mut().expect("sequence expression should not be empty"),
    ),
    expr => expr,
  }
}

impl<'ast> ScopeHoistingFinalizer<'_, 'ast> {
  /// return `None` if
  /// - the reference is for a global variable/the reference doesn't have a `SymbolId`
  /// - the reference doesn't have a `ReferenceId`
  /// - the canonical name is the same as the original name
  pub fn generate_finalized_expr_for_reference(
    &self,
    id_ref: &IdentifierReference<'ast>,
    is_callee: bool,
  ) -> Option<ast::Expression<'ast>> {
    // Some `IdentifierReference`s constructed by bundler don't have `ReferenceId` and we just ignore them.
    let reference_id = id_ref.reference_id.get()?;

    // we will hit this branch if the reference points to a global variable
    let symbol_id = self.scope.symbol_id_for(reference_id)?;

    let symbol_ref: SymbolRef = (self.ctx.idx, symbol_id).into();
    // A symbol of a nested scope is always a plain identifier.
    if !symbol_ref.is_declared_in_root_scope(self.ctx.symbol_db)
      && id_ref.name == self.canonical_name_for(symbol_ref)
    {
      return None;
    }
    let (mut expr, _) = self.finalized_expr_for_symbol_ref(symbol_ref, is_callee, false);
    // Keep comments on the whole replacement. See internal-docs/ast-mutation/implementation.md.
    expr.set_node_id(id_ref.node_id());

    // See https://github.com/oxc-project/oxc/issues/4606

    // A namespace member used as a callee may be wrapped as `(0, namespace.member)` to avoid
    // binding `this`. Apply the original identifier's span to the member expression inside
    // that wrapper so codegen can map the generated callee back to the import reference.
    match finalized_reference_expr_mut(&mut expr) {
      ast::Expression::Identifier(it) => {
        it.span = id_ref.span;
      }
      ast::Expression::StaticMemberExpression(it) => {
        it.span = id_ref.span;
        it.property.span = id_ref.span;
        if let Some(object) = it.object.as_identifier_mut() {
          object.span = id_ref.span;
        }
      }
      ast::Expression::ComputedMemberExpression(it) => {
        it.span = id_ref.span;
        *it.expression.span_mut() = id_ref.span;
        if let Some(object) = it.object.as_identifier_mut() {
          object.span = id_ref.span;
        }
      }
      _ => {}
    }

    Some(expr)
  }

  /// return `None` if
  /// - the reference is for a global variable/the reference doesn't have a `SymbolId`
  /// - the reference doesn't have a `ReferenceId`
  /// - the canonical name is the same as the original name
  pub fn generate_finalized_simple_assignment_target_for_reference(
    &self,
    id_ref: &IdentifierReference,
  ) -> Option<ast::SimpleAssignmentTarget<'ast>> {
    // Some `IdentifierReference`s constructed by bundler don't have `ReferenceId` and we just ignore them.
    let reference_id = id_ref.reference_id.get()?;

    // we will hit this branch if the reference points to a global variable
    let symbol_id = self.scope.symbol_id_for(reference_id)?;

    let canonical_name = self.canonical_name_for((self.ctx.idx, symbol_id).into());
    if id_ref.name != canonical_name {
      return Some(ast::SimpleAssignmentTarget::new_assignment_target_identifier(
        id_ref.span,
        oxc::ast::ast::Str::from_str_in(canonical_name, self),
        self,
      ));
    }

    None
  }

  pub fn try_rewrite_identifier_reference_expr(
    &self,
    ident_ref: &ast::IdentifierReference<'ast>,
    is_callee: bool,
  ) -> Option<Expression<'ast>> {
    if self.ctx.module.dummy_record_set.contains(&ident_ref.node_id()) {
      // use `__require` instead of `require`
      return Some(self.finalized_require_expr());
    }

    if let Some(new_expr) = self.generate_finalized_expr_for_reference(ident_ref, is_callee) {
      Some(new_expr)
    } else {
      // Nevertheless, this identifier is processed and don't need to be processed again.
      ident_ref.reference_id.take();
      None
    }
  }

  pub fn rewrite_simple_assignment_target(
    &self,
    target: &mut ast::SimpleAssignmentTarget<'ast>,
  ) -> Option<()> {
    // Some `IdentifierReference`s constructed by bundler don't have `ReferenceId` and we just ignore them.
    if let ast::SimpleAssignmentTarget::AssignmentTargetIdentifier(target_id_ref) = target {
      let reference_id = target_id_ref.reference_id.get()?;
      let symbol_id = self.scope.symbol_id_for(reference_id)?;

      let canonical_name = self.canonical_name_for((self.ctx.idx, symbol_id).into());
      if target_id_ref.name != canonical_name {
        target_id_ref.name = oxc::ast::ast::Str::from_str_in(canonical_name, self).into();
      }
      target_id_ref.reference_id.take();
    }
    None
  }

  pub fn rewrite_object_pat_shorthand(&self, pat: &mut ast::ObjectPattern<'ast>) {
    for prop in &mut pat.properties {
      match &mut prop.value {
        // Ensure `const { a } = ...;` will be rewritten to `const { a: a } = ...` instead of `const { a } = ...`
        // Ensure `function foo({ a }) {}` will be rewritten to `function foo({ a: a }) {}` instead of `function foo({ a }) {}`
        ast::BindingPattern::BindingIdentifier(ident) if prop.shorthand => {
          if let Some(symbol_id) = ident.symbol_id.get() {
            let canonical_name = self.canonical_name_for((self.ctx.idx, symbol_id).into());
            if ident.name != canonical_name {
              ident.name = oxc::ast::ast::Str::from_str_in(canonical_name, self).into();
              prop.shorthand = false;
            }
            ident.symbol_id.get_mut().take();
          }
        }
        // Ensure `const { a = 1 } = ...;` will be rewritten to `const { a: a = 1 } = ...` instead of `const { a = 1 } = ...`
        // Ensure `function foo({ a = 1 }) {}` will be rewritten to `function foo({ a: a = 1 }) {}` instead of `function foo({ a = 1 }) {}`
        ast::BindingPattern::AssignmentPattern(assign_pat) if prop.shorthand => {
          let ast::BindingPattern::BindingIdentifier(ident) = &mut assign_pat.left else {
            continue;
          };
          if let Some(symbol_id) = ident.symbol_id.get() {
            let canonical_name = self.canonical_name_for((self.ctx.idx, symbol_id).into());
            if ident.name != canonical_name {
              ident.name = oxc::ast::ast::Str::from_str_in(canonical_name, self).into();
              prop.shorthand = false;
            }
            ident.symbol_id.get_mut().take();
          }
        }
        _ => {
          // For other patterns:
          // - `const [a] = ...` or `function foo([a]) {}`
          // - `const { a: b } = ...` or `function foo({ a: b }) {}`
          // - `const { a: b = 1 } = ...` or `function foo({ a: b = 1 }) {}`
          // They could keep correct semantics after renaming, so we don't need to do anything special.
        }
      }
    }
  }
}
