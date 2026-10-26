use oxc::{
  ast::{
    AstKind, MemberExpressionKind,
    ast::{Expression, IdentifierReference, UnaryOperator},
  },
  semantic::{NodeId, SymbolFlags, SymbolId},
  span::Span,
  str::JSStr,
};
use rolldown_common::{DeferredNamespaceWrite, MemberExprWriteKind, Specifier, SymbolRef};
use rolldown_error::BuildDiagnostic;

use super::AstScanner;

impl<'me, 'ast: 'me> AstScanner<'me, 'ast> {
  pub fn check_import_assign(&mut self, ident: &IdentifierReference, symbol_id: SymbolId) {
    let symbol_flag = self.result.symbol_ref_db.scoping().symbol_flags(symbol_id);
    if symbol_flag.contains(SymbolFlags::Import) {
      let symbol_ref: SymbolRef = (self.immutable_ctx.idx, symbol_id).into();
      let named_import = self.result.named_imports.get(&symbol_ref);
      let import_decl_span = self.result.symbol_ref_db.scoping().symbol_span(symbol_id);
      let is_namespace =
        named_import.is_some_and(|import| matches!(import.imported, Specifier::Star));
      if is_namespace {
        if let Some(parent) = self.visit_path.last() {
          let expr_span = match parent {
            AstKind::CallExpression(call_expr) => {
              (call_expr.callee.node_id() == ident.node_id()).then_some(call_expr.span)
            }
            AstKind::TaggedTemplateExpression(call_expr) => {
              (call_expr.tag.node_id() == ident.node_id()).then_some(call_expr.span)
            }
            _ => None,
          };
          if let Some(span) = expr_span {
            let name = self.result.symbol_ref_db.symbol_name(symbol_id);
            let declaration_span =
              named_import.map(|import| import.span_imported).unwrap_or_default();
            self.result.warnings.push(
              BuildDiagnostic::cannot_call_namespace(
                self.immutable_ctx.id.as_arc_str().clone(),
                self.immutable_ctx.source.clone(),
                span,
                name.into(),
                declaration_span,
              )
              .with_severity_warning(),
            );
          }
        }

        if let Some((span, name)) = self.get_span_if_namespace_specifier_updated() {
          // For namespace imports, get the actual imported name (the namespace identifier)
          let imported_name = self.result.symbol_ref_db.symbol_name(symbol_id);
          let is_deferred = named_import
            .is_some_and(|import| self.result.import_records[import.record_idx].is_defer_phase());
          if is_deferred {
            // A build that keeps the deferral keeps the write. See `EcmaView::import_defer_scan`.
            let write = DeferredNamespaceWrite {
              span,
              name: name.display().to_string().into(),
              import_decl_span,
              imported_name: imported_name.into(),
            };
            self.result.import_defer_scan.get_or_insert_default().namespace_writes.push(write);
            return;
          }
          self.result.errors.push(BuildDiagnostic::assign_to_import(
            self.immutable_ctx.id.as_arc_str().clone(),
            self.immutable_ctx.source.clone(),
            span,
            name.display().to_string().into(),
            Some(import_decl_span),
            Some(imported_name.into()),
          ));
          return;
        }
      }
      let reference_flag =
        self.result.symbol_ref_db.scoping().get_reference(ident.reference_id()).flags();
      if reference_flag.is_write() {
        self.result.errors.push(BuildDiagnostic::assign_to_import(
          self.immutable_ctx.id.as_arc_str().clone(),
          self.immutable_ctx.source.clone(),
          ident.span,
          ident.name.as_str().into(),
          Some(import_decl_span),
          None, // For non-namespace imports, use the name itself
        ));
      }
    }
  }

  /// How the member expression at `visit_path[member_idx]` is written when it is the target of an
  /// assignment or a `delete`. `None` when it is only an object on the way to a deeper target
  /// (`ns.a[k] = 1`), or is not written.
  pub fn member_expr_write_kind(&self, member_idx: usize) -> Option<MemberExprWriteKind> {
    let member_expr_kind =
      self.visit_path.get(member_idx).and_then(AstKind::as_member_expression_kind)?;
    let ancestor =
      |depth: usize| member_idx.checked_sub(depth).and_then(|i| self.visit_path.get(i));
    let parent_kind = ancestor(1)?;
    let is_unary_expression_with_delete_operator = |kind: &AstKind| matches!(kind, AstKind::UnaryExpression(expr) if expr.operator == UnaryOperator::Delete);
    if member_expr_kind.is_assigned_to_in_parent(parent_kind) {
      return Some(MemberExprWriteKind::Assign);
    }
    // delete namespace.module
    let is_deleted = is_unary_expression_with_delete_operator(parent_kind)
      // delete namespace?.module
      || matches!(parent_kind, AstKind::ChainExpression(_) if ancestor(2).is_some_and(is_unary_expression_with_delete_operator));
    is_deleted.then_some(MemberExprWriteKind::Delete)
  }

  /// Whether the member expression at `visit_path[member_idx]`, whose node ID is `node_id`, is the
  /// callee of a call or the tag of a tagged template. Such a call passes the object of the last
  /// property as `this`. Parentheses and an optional chain around the callee keep that object, as
  /// in `(ns?.a)()`.
  pub fn is_callee_at(&self, member_idx: usize, node_id: NodeId) -> bool {
    let mut callee = node_id;
    for kind in self.visit_path[..member_idx].iter().rev() {
      match kind {
        AstKind::ChainExpression(_) | AstKind::ParenthesizedExpression(_) => {
          callee = kind.node_id();
        }
        AstKind::CallExpression(call_expr) => return call_expr.callee.node_id() == callee,
        AstKind::TaggedTemplateExpression(tagged) => return tagged.tag.node_id() == callee,
        _ => return false,
      }
    }
    false
  }

  pub fn get_span_if_namespace_specifier_updated(&self) -> Option<(Span, JSStr<'ast>)> {
    let ancestor_cursor = self.visit_path.len() - 1;
    let parent_node = self.visit_path.get(ancestor_cursor)?;
    if let Some(member_expr_kind) = parent_node.as_member_expression_kind() {
      if self.member_expr_write_kind(ancestor_cursor).is_some() {
        return match member_expr_kind {
          MemberExpressionKind::Computed(expr) => match &expr.expression {
            Expression::StringLiteral(lit) => Some((lit.span, lit.value)),
            Expression::TemplateLiteral(lit) => {
              if lit.quasis.len() == 1 {
                lit.quasis[0].value.cooked.map(|cooked| (lit.span, cooked))
              } else {
                None
              }
            }
            _ => None,
          },
          MemberExpressionKind::Static(expr) => {
            Some((expr.property.span, expr.property.name.into()))
          }
          MemberExpressionKind::PrivateField(_) => None,
        };
      }
    }
    None
  }
}
