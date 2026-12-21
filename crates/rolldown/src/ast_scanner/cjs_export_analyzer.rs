use oxc::ast::{
  AstKind, MemberExpressionKind,
  ast::{self, AssignmentExpression, Expression, IdentifierReference, PropertyKey},
};
use oxc::semantic::{NodeId, SymbolId};
use oxc_str::{CompactStr, JSStr};
use rolldown_common::{AstScopes, EcmaModuleAstUsage, StmtInfoIdx, SymbolRefFlags};
use rolldown_ecmascript_utils::ExpressionExt;
use rustc_hash::FxHashMap;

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

#[derive(Default)]
pub(super) struct CjsThisUsage<'ast> {
  reads: Vec<CjsThisRead<'ast>>,
  helpers: FxHashMap<SymbolId, HelperThis>,
  may_use_symbol_has_instance: bool,
}

struct HelperThis {
  declaration: StmtInfoIdx,
  unbound_reads: usize,
  nested: bool,
}

enum CjsThisRead<'ast> {
  Property(StmtInfoIdx, &'ast str),
  LocalInstanceof(StmtInfoIdx),
  Unknown(StmtInfoIdx),
}

impl<'me, 'ast: 'me> AstScanner<'me, 'ast> {
  pub(super) fn record_global_symbol_reference(&mut self, ident: &IdentifierReference) {
    // Only exclude uses that cannot expose Symbol.hasInstance. Even a static
    // member like `Symbol.valueOf()` can give an alias to Symbol.
    let safe = match self.visit_path.last() {
      Some(AstKind::UnaryExpression(expr)) => expr.operator == ast::UnaryOperator::Typeof,
      Some(AstKind::CallExpression(call)) => call.callee.node_id() == ident.node_id(),
      parent => parent.and_then(AstKind::as_member_expression_kind).is_some_and(|member| {
        member.object().node_id() == ident.node_id()
          && matches!(
            member.static_property_name().and_then(JSStr::as_str),
            Some(
              "iterator"
                | "asyncIterator"
                | "toStringTag"
                | "toPrimitive"
                | "species"
                | "dispose"
                | "asyncDispose"
                | "isConcatSpreadable"
                | "match"
                | "matchAll"
                | "replace"
                | "search"
                | "split"
                | "unscopables"
                | "for"
                | "keyFor"
            )
          )
      }),
    };
    self.cjs_this_usage.may_use_symbol_has_instance |= !safe;
  }

  pub(super) fn record_cjs_this_read(&mut self, this: &ast::ThisExpression) {
    // In TypeScript helpers like `(this && this.__assign) || ...`, the left operand
    // only tests truthiness. The property read on the right is visited separately.
    if let Some(AstKind::LogicalExpression(expr)) = self.visit_path.last()
      && expr.operator == ast::LogicalOperator::And
      && expr.left.node_id() == this.node_id()
    {
      return;
    }

    let member = self.visit_path.last().and_then(AstKind::as_member_expression_kind);
    // `this.port = port` doesn't read the old value. Both `this.port += 1` and
    // `this.port.value = 1` still read `port`.
    if let Some(member) = member
      && member.object().node_id() == this.node_id()
      && let [.., parent @ AstKind::AssignmentExpression(assign), _] = self.visit_path.as_slice()
      && assign.operator == ast::AssignmentOperator::Assign
      && member.is_assigned_to_in_parent(parent)
    {
      return;
    }

    // Decide after scanning the whole module, since a custom Symbol.hasInstance
    // can be installed after the constructor declaration.
    let scope = self.result.symbol_ref_db.scoping();
    let stmt = self.current_stmt_idx;
    let read = if let Some(AstKind::BinaryExpression(expr)) = self.visit_path.last()
      && expr.operator == ast::BinaryOperator::Instanceof
      && expr.left.node_id() == this.node_id()
      && let Expression::Identifier(id) = &expr.right
      && let Some(symbol) = self.resolve_symbol_from_reference(id)
      && scope.symbol_flags(symbol).is_function()
      && !scope.symbol_is_mutated(symbol)
      && scope.symbol_redeclarations(symbol).is_empty()
    {
      CjsThisRead::LocalInstanceof(stmt)
    } else {
      member
        .and_then(|m| m.static_property_name())
        .and_then(JSStr::as_str)
        .map_or(CjsThisRead::Unknown(stmt), |name| CjsThisRead::Property(stmt, name))
    };
    if matches!(read, CjsThisRead::Unknown(_)) && self.defer_helper_this(this) {
      return;
    }
    self.cjs_this_usage.reads.push(read);
  }

  // The lookup in `var h = (this && this.h) || function () { ... }` may have
  // side effects. Keeping the lookup doesn't mean the function is called.
  fn defer_helper_this(&mut self, this: &ast::ThisExpression) -> bool {
    let [
      AstKind::VariableDeclaration(_),
      AstKind::VariableDeclarator(decl),
      AstKind::LogicalExpression(or),
      AstKind::Function(func),
      body @ ..,
    ] = self.visit_path.as_slice()
    else {
      return false;
    };
    let ast::BindingPattern::BindingIdentifier(id) = &decl.id else { return false };
    let symbol = id.symbol_id();
    let scope = self.result.symbol_ref_db.scoping();
    if or.operator != ast::LogicalOperator::Or
      || or.right.node_id() != func.node_id()
      || func.id.is_some()
      || scope.root_scope_flags().contains_direct_eval()
      || !scope.symbol_redeclarations(symbol).is_empty()
    {
      return false;
    }
    let helper = self.cjs_this_usage.helpers.entry(symbol).or_insert(HelperThis {
      declaration: self.current_stmt_idx,
      unbound_reads: 0,
      nested: false,
    });
    helper.nested |= body.iter().any(|node| matches!(node, AstKind::Function(_)));
    // TypeScript's __assign forwards its own receiver after replacing itself.
    if let Some(AstKind::CallExpression(call)) = body.last()
      && call.arguments.first().is_some_and(|arg| arg.node_id() == this.node_id())
      && let Some(member) = call.callee.as_member_expression()
      && member.static_property_name().is_some_and(|name| name == "apply")
      && let Some(obj) = member.object().as_identifier()
      && scope.get_reference(obj.reference_id()).symbol_id() == Some(symbol)
    {
      helper.unbound_reads += 1;
    }
    true
  }

  pub(super) fn record_helper_call(&mut self, symbol: SymbolId, id: &IdentifierReference) {
    if !self.cjs_this_usage.helpers.is_empty()
      && let Some(AstKind::CallExpression(call)) = self.visit_path.last()
      && call.callee.node_id() == id.node_id()
      && let Some(helper) = self.cjs_this_usage.helpers.get_mut(&symbol)
    {
      helper.unbound_reads += 1;
      // A bare call doesn't pass exports as the receiver. A nested function
      // returned by the helper can still be installed as a method.
      if helper.nested {
        self.cjs_this_usage.reads.push(CjsThisRead::Unknown(self.current_stmt_idx));
      }
    }
  }

  // Calling `service.getConfig()` can read another export via `this._cfg` (#12429).
  // Keep that export only if the statement containing the read survives tree shaking.
  pub(super) fn resolve_cjs_this_reads(&mut self) {
    for (&symbol, helper) in &self.cjs_this_usage.helpers {
      // Fall back for aliases, exports, calls before the declaration and any
      // statement that also writes a CommonJS export.
      let refs = self.result.symbol_ref_db.get_resolved_references(symbol);
      if refs.filter(|r| r.is_read()).count() != helper.unbound_reads
        || self.result.stmt_infos[helper.declaration].declared_symbols.len() != 1
      {
        self.cjs_this_usage.reads.push(CjsThisRead::Unknown(helper.declaration));
      }
    }
    for read in &self.cjs_this_usage.reads {
      let (stmt, symbol) = match *read {
        CjsThisRead::Property(stmt, name) => {
          let Some([export]) = self.result.commonjs_exports.get(name).map(Vec::as_slice) else {
            continue;
          };
          (stmt, export.referenced)
        }
        CjsThisRead::LocalInstanceof(_) if !self.cjs_this_usage.may_use_symbol_has_instance => {
          continue;
        }
        // A computed key, escaping receiver or custom handler can expose every export.
        CjsThisRead::LocalInstanceof(stmt) | CjsThisRead::Unknown(stmt) => {
          (stmt, self.result.namespace_object_ref)
        }
      };
      self.result.stmt_infos[stmt].referenced_symbols.push(symbol.into());
    }
  }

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
    let static_property_name = member_expr.static_property_name();

    if !member_expr.is_assigned_to_in_parent(parent) {
      return Some(CommonJsAstType::ExportsRead);
    }

    // Rolldown stores export names as UTF-8, so a name with a lone surrogate is treated like a
    // computed one.
    let Some(static_property_name) = static_property_name.and_then(JSStr::as_str) else {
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
