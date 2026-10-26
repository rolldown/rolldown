use oxc::ast::{
  AstKind, MemberExpressionKind,
  ast::{self, AssignmentExpression, Expression, IdentifierReference, PropertyKey},
};
use oxc::semantic::NodeId;
use oxc_str::CompactStr;
use rolldown_common::{AstScopes, EcmaModuleAstUsage, SymbolRefFlags};
use rolldown_ecmascript_utils::ExpressionExt;

use crate::ast_scanner::IdentifierReferenceKind;

use super::AstScanner;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CommonjsExportSymbolUsage {
  pub read: u32,
  pub write: u32,
  pub bailout: bool,
}

impl CommonjsExportSymbolUsage {
  /// A commonjs export symbol could only be removed if both of these conditions are met:
  /// 1. It is never read locally.
  /// 2. It is only be written once in top level.
  /// 3. It should be analyzable. Which means the `bailout` flag is false.
  pub fn can_be_removed(&self) -> bool {
    !self.bailout && self.read == 0 && self.write == 1
  }

  pub fn can_be_inlined(&self) -> bool {
    !self.bailout && self.write == 1
  }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommonJsAstType {
  /// We don't need extra `module.exports` related type for now.
  /// If `CompactStr` eq = `*`, it means the property name is not a static string.
  ExportsPropWrite(CompactStr),
  /// Read global `exports` object, but not write to it. e.g.
  /// `console.log(exports)`
  ExportsRead,
  EsModuleFlag,
  Reexport(NodeId),
}

impl<'me, 'ast: 'me> AstScanner<'me, 'ast> {
  /// A named import can call a CommonJS function as a method only if the property keeps
  /// that function. Check local writes here and access from other modules during linking.
  pub(super) fn record_cjs_function_exports(&mut self, program: &ast::Program<'ast>) {
    // A file consisting solely of `module.exports = require(...)` passes the object on
    // unchanged. IsCjsReexport alone also covers conditional and partial re-exports.
    if let [require_id] = self.result.cjs_reexport_require_node_ids.as_slice()
      && let [ast::Statement::ExpressionStatement(stmt)] = program.body.as_slice()
      && let Expression::AssignmentExpression(assign) = &stmt.expression
      && assign.operator == ast::AssignmentOperator::Assign
      && assign.right.node_id() == *require_id
    {
      self.result.ast_usage.insert(EcmaModuleAstUsage::DirectCjsReexport);
    }

    // A hoisted root declaration can follow the block that overwrites it.
    for id in &self.annex_b_writes {
      if let Some(flags) = self.result.symbol_ref_db.flags.get_mut(id) {
        flags.remove(SymbolRefFlags::NeverReadsThis);
      }
    }

    if self.cjs_function_exports.is_empty() {
      return;
    }
    let scope = self.result.symbol_ref_db.scoping();
    // Account for every reference to the exports object. An alias, getter, computed
    // write, or use of `module` or top-level `this` could replace even a single write.
    if self.result.ast_usage.contains(EcmaModuleAstUsage::ModuleRef)
      || !self.top_level_this_expr_set.is_empty()
      || scope.root_scope_flags().contains_direct_eval()
      || self.result.commonjs_exports.contains_key("__proto__")
      || scope.root_unresolved_references().get("exports").map_or(0, |refs| refs.len())
        != self.result.commonjs_exports.values().map(Vec::len).sum::<usize>()
    {
      return;
    }
    for &(export, local) in &self.cjs_function_exports {
      if local.is_none_or(|id| {
        self
          .result
          .symbol_ref_db
          .flags
          .get(&id)
          .is_some_and(|flags| flags.contains(SymbolRefFlags::NeverReadsThis))
      }) {
        export
          .flags_mut(&mut self.result.symbol_ref_db)
          .insert(SymbolRefFlags::CjsFunctionNeverReadsThis);
      }
    }
  }

  pub fn commonjs_export_analyzer(
    &self,
    ident_ref: &IdentifierReference,
    ty: CjsGlobalAssignmentType,
  ) -> Option<CommonJsAstType> {
    let cursor = self.visit_path.len() - 1;
    let parent = self.visit_path.get(cursor)?;
    match parent {
      kind if kind.is_member_expression_kind() => match ty {
        // two scenarios:
        // 1. module.exports.__esModule = true;
        // 2. Object.defineProperty(module.exports, "__esModule", { value: true });
        CjsGlobalAssignmentType::ModuleExportsAssignment => {
          let member_expr = kind.as_member_expression_kind().unwrap();
          let property_name = member_expr.static_property_name()?;
          if property_name != "exports" {
            return None;
          }
          let parent_parent_kind = self.visit_path.get(cursor - 1)?;
          match parent_parent_kind {
            parent_parent_kind if parent_parent_kind.is_member_expression_kind() => {
              let parent_parent = parent_parent_kind.as_member_expression_kind().unwrap();
              Self::check_assignment_target_property(
                &parent_parent,
                self.visit_path.get(cursor - 2)?,
              )
            }
            AstKind::CallExpression(call_expr)
              if call_expr
                .arguments
                .first()
                .is_some_and(|arg| arg.node_id() == parent.node_id()) =>
            {
              self.check_object_define_property(call_expr)
            }
            AstKind::AssignmentExpression(assignment_expr) => {
              self.check_assignment_is_cjs_reexport(assignment_expr)
            }
            _ => None,
          }
        }
        CjsGlobalAssignmentType::ExportsAssignment => {
          // one scenario:
          // 1. exports.__esModule = true;
          let member_expr = kind.as_member_expression_kind().unwrap();
          Self::check_assignment_target_property(&member_expr, self.visit_path.get(cursor - 1)?)
        }
      },
      AstKind::CallExpression(call_expr)
        if call_expr.arguments.first().is_some_and(|arg| arg.node_id() == ident_ref.node_id()) =>
      {
        // one scenario:
        // 1. Object.defineProperty(exports, "__esModule", { value: true });
        self.check_object_define_property(call_expr)
      }
      _ => None,
    }
  }

  /// In a CommonJS module, a top-level `this` is the exports object, so the code can read an export
  /// through it, e.g. `exports.foo = () => this.bar`. `this.bar` reads the export `bar`, and
  /// `this && …` only tests the object, as in the `tsc` helper `(this && this.__importDefault)`.
  /// Any other use can read any export, as a read of `exports` can. The module kind is known only
  /// after the visit, so `scan` applies the result to a CommonJS module.
  /// See internal-docs/commonjs-require-tracking/implementation.md.
  pub fn record_top_level_this_usage(&mut self, this_expr: &ast::ThisExpression) {
    let Some(parent_idx) = self.visit_path.len().checked_sub(1) else {
      return;
    };
    let parent = self.visit_path[parent_idx];
    if let AstKind::LogicalExpression(logical) = parent
      && logical.operator == ast::LogicalOperator::And
      && logical.left.node_id() == this_expr.node_id()
    {
      return;
    }
    // A call passes the exports object as `this`, and a write or a `delete` changes it.
    if let Some(member) = parent.as_member_expression_kind()
      && member.object().node_id() == this_expr.node_id()
      && self.member_expr_write_kind(parent_idx).is_none()
      && !self.member_is_called(parent_idx)
      && let Some(name) = exact_property_name(&member)
    {
      if let Some(reads) = &mut self.top_level_this_reads {
        reads.push(name.into());
      }
      return;
    }
    self.top_level_this_reads = None;
  }

  pub fn update_ast_usage_for_commonjs_export(&mut self, v: Option<&CommonJsAstType>) {
    match v.as_ref() {
      Some(CommonJsAstType::EsModuleFlag) => {
        self.result.ast_usage.insert(EcmaModuleAstUsage::EsModuleFlag);
      }
      Some(CommonJsAstType::ExportsRead) => {
        self.result.ast_usage.remove(EcmaModuleAstUsage::AllStaticExportPropertyAccess);
      }
      Some(CommonJsAstType::ExportsPropWrite(prop)) if prop == "*" => {
        self.result.ast_usage.remove(EcmaModuleAstUsage::AllStaticExportPropertyAccess);
      }
      Some(CommonJsAstType::Reexport(node_id)) => {
        self.result.ast_usage.insert(EcmaModuleAstUsage::IsCjsReexport);
        self.result.cjs_reexport_require_node_ids.push(*node_id);
      }
      _ => {}
    }
  }

  /// Check if the argument is a valid `Object.defineProperty` call expression for `__esModule` flag.
  fn check_object_define_property(
    &self,
    call_expr: &ast::CallExpression<'_>,
  ) -> Option<CommonJsAstType> {
    is_object_define_property_es_module(&self.result.symbol_ref_db.ast_scopes, call_expr)
  }

  /// Check if the member expression is a valid assignment target for `__esModule` flag.
  fn check_assignment_target_property(
    member_expr: &MemberExpressionKind,
    parent: &AstKind<'ast>,
  ) -> Option<CommonJsAstType> {
    if !member_expr.is_assigned_to_in_parent(parent) {
      return Some(CommonJsAstType::ExportsRead);
    }

    // `exports.__proto__ = …` sets the prototype of the exports object, so a name with no own
    // export can have an inherited value. It is treated like a computed name, which keeps every
    // export.
    let Some(static_property_name) =
      exact_property_name(member_expr).filter(|name| *name != "__proto__")
    else {
      return Some(CommonJsAstType::ExportsPropWrite(CompactStr::from("*")));
    };
    if static_property_name != "__esModule" {
      return Some(CommonJsAstType::ExportsPropWrite(CompactStr::from(static_property_name)));
    }

    let assignment_expr = parent.as_assignment_expression()?;

    let Expression::BooleanLiteral(bool_lit) = &assignment_expr.right else {
      return Some(CommonJsAstType::ExportsPropWrite("__esModule".into()));
    };
    bool_lit.value.then_some(CommonJsAstType::EsModuleFlag)
  }

  /// check if the `module` is used as : module.exports = require('mod');
  fn check_assignment_is_cjs_reexport(
    &self,
    assignment_expr: &AssignmentExpression<'ast>,
  ) -> Option<CommonJsAstType> {
    let call_expr = assignment_expr.right.as_call_expression()?;
    let callee = call_expr.callee.as_identifier()?;

    if !(callee.name == "require"
      && call_expr.arguments.len() == 1
      && matches!(self.resolve_identifier_reference(callee), IdentifierReferenceKind::Global,))
    {
      return None;
    }
    call_expr
      .arguments
      .first()?
      .as_expression()?
      .as_string_literal()
      .is_some()
      .then_some(CommonJsAstType::Reexport(call_expr.node_id()))
  }
}

#[derive(Debug, Clone, Copy)]
pub enum CjsGlobalAssignmentType {
  ModuleExportsAssignment,
  ExportsAssignment,
}

/// The name of the property that `member` accesses, when the source gives the exact property key:
/// `a.foo`, `a['foo']` or `` a[`foo`] ``. `static_property_name` also gives the source text of a
/// regex key, but `a[/x/ig]` accesses the key `'/x/gi'`. Rolldown stores export names as UTF-8, so
/// a name with a lone surrogate gives `None`.
pub fn exact_property_name<'a>(member: &MemberExpressionKind<'a>) -> Option<&'a str> {
  match member {
    MemberExpressionKind::Static(expr) => Some(expr.property.name.as_str()),
    MemberExpressionKind::Computed(expr) => match &expr.expression {
      Expression::StringLiteral(lit) => lit.value.as_str(),
      Expression::TemplateLiteral(lit) if lit.quasis.len() == 1 => {
        lit.quasis[0].value.cooked?.as_str()
      }
      _ => None,
    },
    MemberExpressionKind::PrivateField(_) => None,
  }
}

/// check if the `CallExpression` is Object.defineProperty(exports, "__esModule", { value: true });
pub fn is_object_define_property_es_module(
  scope: &AstScopes,
  call_expr: &ast::CallExpression<'_>,
) -> Option<CommonJsAstType> {
  let callee = call_expr.callee.as_member_expression()?;
  let callee_object = callee.object().as_identifier()?;
  if callee_object.name != "Object" {
    return Some(CommonJsAstType::ExportsRead);
  }
  if callee.static_property_name()? != "defineProperty" {
    return Some(CommonJsAstType::ExportsRead);
  }
  if !scope.is_unresolved(callee_object.reference_id()) {
    return None;
  }
  let first = call_expr.arguments.first()?.as_expression()?;
  let is_cjs_exports_ref = match first {
    Expression::Identifier(first) => {
      first.name == "exports" && scope.is_unresolved(first.reference_id())
    }
    Expression::StaticMemberExpression(member) => {
      member.property.name == "exports"
        && matches!(&member.object, Expression::Identifier(module_id)
          if module_id.name == "module" && scope.is_unresolved(module_id.reference_id()))
    }
    _ => false,
  };

  if !is_cjs_exports_ref {
    return None;
  }

  let second = call_expr.arguments.get(1)?;
  let Some(string_lit) = second.as_expression().and_then(|item| item.as_string_literal()) else {
    return Some(CommonJsAstType::ExportsPropWrite("*".into()));
  };
  if string_lit.value != "__esModule" {
    let Some(name) = string_lit.value.as_str() else {
      return Some(CommonJsAstType::ExportsPropWrite("*".into()));
    };
    return Some(CommonJsAstType::ExportsPropWrite(name.into()));
  }
  let third = call_expr.arguments.get(2)?;
  let ret = third
    .as_expression()
    .and_then(|item| match item {
      Expression::ObjectExpression(expr) => Some(expr),
      _ => None,
    })
    .is_some_and(|obj_expr| match obj_expr.properties.as_slice() {
      [ast::ObjectPropertyKind::ObjectProperty(kind)] => match (&kind.key, &kind.value) {
        (PropertyKey::StaticIdentifier(id), Expression::BooleanLiteral(bool_lit)) => {
          id.name == "value" && bool_lit.value
        }
        _ => false,
      },
      _ => false,
    });
  if ret {
    Some(CommonJsAstType::EsModuleFlag)
  } else {
    Some(CommonJsAstType::ExportsPropWrite("__esModule".into()))
  }
}

#[cfg(test)]
mod tests {

  use super::*;
  use oxc::{
    allocator::Allocator, ast::ast::Program, parser::Parser, semantic::SemanticBuilder,
    span::SourceType,
  };
  use rolldown_common::AstScopes;

  fn create_ast_scopes_and_program_from_source<'ast, 'a: 'ast>(
    source: &'ast str,
    allocator: &'a Allocator,
  ) -> (AstScopes, Program<'ast>) {
    let source_type = SourceType::default();
    let ret = Parser::new(allocator, source, source_type).parse();
    let program = ret.program;
    let semantic_ret = SemanticBuilder::new().build(&program);
    (AstScopes::new(semantic_ret.semantic.into_scoping()), program)
  }

  fn extract_call_expr<'a>(
    program: &'a oxc::ast::ast::Program<'a>,
  ) -> Option<&'a oxc::ast::ast::CallExpression<'a>> {
    let first = program.body.first()?;
    let oxc::ast::ast::Statement::ExpressionStatement(expr_stmt) = first else {
      return None;
    };
    expr_stmt.expression.as_call_expression()
  }

  #[test]
  fn test_is_object_define_property_es_module_valid() {
    let source = r#"Object.defineProperty(exports, "__esModule", { value: true });"#;
    let allocator = Allocator::default();
    let (ast_scopes, program) = create_ast_scopes_and_program_from_source(source, &allocator);

    if let Some(call_expr) = extract_call_expr(&program) {
      let result = is_object_define_property_es_module(&ast_scopes, call_expr);
      assert_eq!(result, Some(CommonJsAstType::EsModuleFlag));
    }
  }

  #[test]
  fn test_is_object_define_property_es_module_valid_for_module_exports() {
    let source = r#"Object.defineProperty(module.exports, "__esModule", { value: true });"#;
    let allocator = Allocator::default();
    let (ast_scopes, program) = create_ast_scopes_and_program_from_source(source, &allocator);

    if let Some(call_expr) = extract_call_expr(&program) {
      let result = is_object_define_property_es_module(&ast_scopes, call_expr);
      assert_eq!(result, Some(CommonJsAstType::EsModuleFlag));
    }
  }

  #[test]
  fn test_is_object_define_property_es_module_invalid() {
    let source = r#"Object.defineProperty(exports, "notEsModule", { value: true });"#;
    let allocator = Allocator::default();
    let (ast_scopes, program) = create_ast_scopes_and_program_from_source(source, &allocator);

    if let Some(call_expr) = extract_call_expr(&program) {
      let result = is_object_define_property_es_module(&ast_scopes, call_expr);
      assert_eq!(result, Some(CommonJsAstType::ExportsPropWrite("notEsModule".into())));
    }
  }

  #[test]
  fn test_is_object_define_property_with_false_value() {
    let source = r#"Object.defineProperty(exports, "__esModule", { value: false });"#;
    let allocator = Allocator::default();
    let (ast_scopes, program) = create_ast_scopes_and_program_from_source(source, &allocator);

    if let Some(call_expr) = extract_call_expr(&program) {
      let result = is_object_define_property_es_module(&ast_scopes, call_expr);
      assert_eq!(result, Some(CommonJsAstType::ExportsPropWrite("__esModule".into())));
    }
  }
}
