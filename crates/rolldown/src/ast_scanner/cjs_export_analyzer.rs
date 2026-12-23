use oxc::ast::{
  AstKind, MemberExpressionKind,
  ast::{self, AssignmentExpression, Expression, IdentifierReference, PropertyKey},
};
use oxc::semantic::{NodeId, Scoping, SymbolId};
use oxc::span::Span;
use oxc_str::{CompactStr, JSStr};
use rolldown_common::{
  AstScopes, EcmaModuleAstUsage, MemberExprWriteKind, StmtInfoIdx, SymbolRef, SymbolRefFlags,
};
use rolldown_ecmascript_utils::ExpressionExt;
use rustc_hash::FxHashMap;

use crate::ast_scanner::IdentifierReferenceKind;

use super::{AstScanner, StmtInfoSource};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CommonjsExportSymbolUsage {
  pub write: u32,
  pub bailout: bool,
}

impl CommonjsExportSymbolUsage {
  /// A commonjs export symbol could only be removed if both of these conditions are met:
  /// 1. It is only be written once in top level.
  /// 2. It should be analyzable. Which means the `bailout` flag is false.
  pub fn can_be_removed(&self) -> bool {
    !self.bailout && self.write == 1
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

#[derive(Clone, Copy)]
pub(super) enum CjsFunction {
  Inline(NodeId),
  Local(SymbolId),
  Unknown,
}

#[derive(Clone, Copy)]
enum CjsBinding {
  NonCallable,
  Function(NodeId),
}

#[derive(Clone, Copy)]
enum CjsThisUsage<'ast> {
  Read(&'ast str),
  Call(&'ast str),
  Write(&'ast str),
  DynamicRead,
  Unknown,
}

/// CommonJS analysis state used only while scanning one module.
#[expect(clippy::struct_excessive_bools)]
pub(super) struct CjsScanState<'ast> {
  /// First uses of `exports` and `module` in assignment targets for `commonjs_variable_in_esm`.
  pub(super) exports_ident: Option<Span>,
  pub(super) module_ident: Option<Span>,
  pub(super) named_exports_usage: FxHashMap<CompactStr, CommonjsExportSymbolUsage>,
  /// Only unconditional exports can also enable the named import call optimization.
  pub(super) function_exports: Vec<(Option<SymbolRef>, StmtInfoIdx, CjsFunction)>,
  /// Keyed by the ordinary function that owns each `this`, including uses in nested arrows.
  this_usage: FxHashMap<NodeId, Vec<CjsThisUsage<'ast>>>,
  /// Global `exports` references, excluding discarded `__esModule` marker calls.
  pub(super) global_exports_ref_count: usize,
  /// Stable top-level bindings used to resolve `exports.f = f` after scanning.
  bindings: FxHashMap<SymbolId, CjsBinding>,
  /// Static method calls on `exports` or `module.exports` (`exports.foo()`), checked alongside
  /// `this.foo()` calls once all exported symbols and writers are known.
  exports_calls: Vec<(StmtInfoIdx, &'ast str)>,
  /// Root bindings that a block function can overwrite in a non-strict CommonJS wrapper.
  pub(super) annex_b_writes: Vec<SymbolId>,
  /// The exports object can be replaced, escaped, or have unknown properties written.
  pub(super) has_unknown_writes: bool,
  /// Unconditional top-level `__esModule = true` before any `require()`.
  pub(super) has_unconditional_es_module_flag: bool,
  /// Any non-`true` write or deletion of `__esModule`.
  pub(super) es_module_flag_mutated: bool,
  /// Unconditional top-level `default` export before any `require()`.
  pub(super) has_unconditional_default_export: bool,
  /// Any deletion (or `this.default` write) that could remove the own `default` property.
  pub(super) default_deleted: bool,
}

impl CjsScanState<'_> {
  pub(super) fn new(scoping: &Scoping) -> Self {
    let global_exports_ref_count =
      scoping.root_unresolved_references().get("exports").map_or(0, |refs| refs.len());
    Self {
      exports_ident: None,
      module_ident: None,
      named_exports_usage: FxHashMap::from_iter([(
        "__esModule".into(),
        CommonjsExportSymbolUsage { write: 0, bailout: true },
      )]),
      function_exports: Vec::new(),
      this_usage: FxHashMap::default(),
      global_exports_ref_count,
      bindings: FxHashMap::default(),
      exports_calls: Vec::new(),
      annex_b_writes: Vec::new(),
      has_unknown_writes: false,
      has_unconditional_es_module_flag: false,
      es_module_flag_mutated: false,
      has_unconditional_default_export: false,
      default_deleted: false,
    }
  }
}

impl<'me, 'ast: 'me> AstScanner<'me, 'ast> {
  /// Values that cannot be called with the exports object as their receiver.
  pub(super) fn is_non_callable_cjs_value(&self, value: &Expression<'ast>) -> bool {
    match value {
      Expression::ArrayExpression(_)
      | Expression::ObjectExpression(_)
      | Expression::TemplateLiteral(_)
      | Expression::UnaryExpression(_) => true,
      Expression::ClassExpression(class) => class.decorators.is_empty(),
      Expression::AssignmentExpression(assign)
        if assign.operator == ast::AssignmentOperator::Assign =>
      {
        self.is_non_callable_cjs_value(&assign.right)
      }
      // React's Fragment and other tags are bound to Symbol.for(...) results.
      Expression::CallExpression(call) => {
        matches!(call.callee.as_member_expression(), Some(member)
          if member.is_specific_member_access("Symbol", "for")
            && member.object().get_identifier_reference().is_some_and(|id| self.is_global_identifier_reference(id)))
      }
      Expression::NewExpression(new) => {
        matches!(&new.callee, Expression::Identifier(id)
          if matches!(id.name.as_str(), "Map" | "Set" | "WeakMap" | "WeakSet") && self.is_global_identifier_reference(id))
      }
      _ => value.is_literal(),
    }
  }

  pub(super) fn record_cjs_this_usage(&mut self, this: &ast::ThisExpression) {
    // Arrows inherit the receiver. Class fields and static blocks own theirs,
    // but computed keys and `extends` use the surrounding receiver.
    let owner = self.visit_path.iter().rev().find(|kind| {
      matches!(kind, AstKind::Function(_))
        || (self.is_nested_this_inside_class && matches!(kind, AstKind::ClassBody(_)))
    });
    let id = match owner {
      Some(AstKind::Function(function)) => function.node_id(),
      Some(_) => return,
      None => {
        // The wrapper's `this` is the initial exports object, including in nested arrows.
        // In TypeScript's `this && this.__awaiter`, the left side only tests that
        // object for truthiness. The right side still records the property read.
        if let Some(AstKind::LogicalExpression(expr)) = self.visit_path.last()
          && expr.operator == ast::LogicalOperator::And
          && expr.left.node_id() == this.node_id()
        {
          return;
        }
        let id = this.node_id();
        self.cjs.function_exports.push((None, self.current_stmt_idx, CjsFunction::Inline(id)));
        id
      }
    };
    let access = self.cjs_this_access(this);
    self.cjs.this_usage.entry(id).or_default().push(access);
  }

  /// Attach accessor dependencies to the statement that installs them. A getter
  /// called by `this.cfg` can itself read other exports through `this`.
  fn record_cjs_accessors(&mut self, call: &ast::CallExpression<'_>) {
    let Some(ast::Argument::ObjectExpression(descriptor)) = call.arguments.get(2) else {
      self.cjs.function_exports.push((None, self.current_stmt_idx, CjsFunction::Unknown));
      return;
    };
    for prop in &descriptor.properties {
      // A null prototype cannot supply inherited accessors.
      let Some(key) = prop
        .key()
        .and_then(PropertyKey::static_name)
        .filter(|key| key != "__proto__" || prop.as_property().is_some_and(|p| p.value.is_null()))
      else {
        self.cjs.function_exports.push((None, self.current_stmt_idx, CjsFunction::Unknown));
        return;
      };
      if key != "get" && key != "set" && key != "value" {
        continue;
      }
      if key == "value"
        && let ast::ObjectPropertyKind::ObjectProperty(p) = prop
        && self.is_non_callable_cjs_value(&p.value)
      {
        continue;
      }
      let target = match prop {
        ast::ObjectPropertyKind::MethodProperty(m) if m.kind == ast::ObjectMethodKind::Method => {
          CjsFunction::Inline(m.value.node_id())
        }
        ast::ObjectPropertyKind::ObjectProperty(p) if p.value.is_function() => {
          CjsFunction::Inline(p.value.node_id())
        }
        ast::ObjectPropertyKind::ObjectProperty(p)
          if p.value.is_void()
            || matches!(&p.value, Expression::Identifier(id) if id.name == "undefined" && self.is_global_identifier_reference(id)) =>
        {
          continue;
        }
        ast::ObjectPropertyKind::ObjectProperty(p) => p
          .value
          .as_identifier()
          .and_then(|id| self.resolve_symbol_from_reference(id))
          .map_or(CjsFunction::Unknown, CjsFunction::Local),
        _ => CjsFunction::Unknown,
      };
      self.cjs.function_exports.push((None, self.current_stmt_idx, target));
    }
  }

  fn cjs_this_access(&self, this: &ast::ThisExpression) -> CjsThisUsage<'ast> {
    let Some(member) = self.visit_path.last() else { return CjsThisUsage::Unknown };
    let Some(member) = member.as_member_expression_kind() else { return CjsThisUsage::Unknown };
    if member.object().node_id() != this.node_id() {
      return CjsThisUsage::Unknown;
    }
    let idx = self.visit_path.len() - 1;
    let write = self.member_expr_write_kind(idx).is_some();
    let call = self.member_expr_is_called(idx);
    let Some(name) = member.static_property_name().and_then(JSStr::as_str) else {
      return if write || call { CjsThisUsage::Unknown } else { CjsThisUsage::DynamicRead };
    };
    if name == "__proto__" {
      CjsThisUsage::Unknown
    } else if write {
      CjsThisUsage::Write(name)
    } else if call {
      CjsThisUsage::Call(name)
    } else {
      CjsThisUsage::Read(name)
    }
  }

  /// Record only stable top-level declarations. A class requires `new` and cannot
  /// receive the exports object as its constructor's `this`.
  pub(super) fn record_cjs_binding(&mut self, source: StmtInfoSource<'_, 'ast>) {
    let (id, value) = match source {
      StmtInfoSource::Statement(ast::Statement::FunctionDeclaration(f)) => {
        (f.id.as_ref(), CjsBinding::Function(f.node_id()))
      }
      StmtInfoSource::Statement(ast::Statement::ClassDeclaration(c)) if c.decorators.is_empty() => {
        (c.id.as_ref(), CjsBinding::NonCallable)
      }
      StmtInfoSource::Declarator { declarator, .. }
        if let ast::BindingPattern::BindingIdentifier(id) = &declarator.id
          && let Some(init) = &declarator.init =>
      {
        let binding = match super::indirect_value(init) {
          value if value.is_function() => CjsBinding::Function(value.node_id()),
          _ if self.is_non_callable_cjs_value(init) => CjsBinding::NonCallable,
          _ => return,
        };
        (Some(id.as_ref()), binding)
      }
      _ => return,
    };
    if let Some(id) = id
      && self.is_stable_binding(id.symbol_id())
    {
      self.cjs.bindings.insert(id.symbol_id(), value);
    }
  }

  /// A named import can call a CommonJS function as a method only if the property keeps
  /// that function. Check local writes here and access from other modules during linking.
  /// See internal-docs/linking/commonjs-import-calls/implementation.md.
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

    // An export can follow the constructor that writes the field. Check after scanning
    // the whole module, and never mark these functions as safe to call with a different receiver.
    let scope = self.result.symbol_ref_db.scoping();
    let has_direct_eval = scope.root_scope_flags().contains_direct_eval();
    let may_have_setters = self.result.commonjs_exports.contains_key("__proto__");
    if may_have_setters {
      self.cjs.has_unknown_writes = true;
    }
    // Local uses of the object can supply it as a receiver even without an importer.
    let only_static_writes = !self.result.ast_usage.contains(EcmaModuleAstUsage::ModuleRef)
      && self.top_level_this_expr_set.is_empty()
      && !has_direct_eval
      && !may_have_setters
      && self.cjs.global_exports_ref_count
        == self.result.commonjs_exports.values().map(Vec::len).sum::<usize>();

    // A hoisted root declaration can follow the block that overwrites it.
    for id in &self.cjs.annex_b_writes {
      if let Some(flags) = self.result.symbol_ref_db.flags.get_mut(id) {
        flags.remove(SymbolRefFlags::NeverReadsThis);
      }
      self.cjs.bindings.remove(id);
    }

    // Attach dependencies to the assignment. React keeps some declarations
    // alive through prototype writes even when their exports are unused.
    let namespace = self.result.namespace_object_ref;
    let mut calls = Vec::new();
    let stmts = &mut self.result.stmt_infos;
    let mut reference = |stmt: StmtInfoIdx, symbol: SymbolRef| {
      if only_static_writes {
        stmts.cjs_receiver_refs.get_or_insert_default().push((stmt, symbol));
      } else {
        stmts[stmt].referenced_symbols.push(symbol.into());
      }
    };
    for &(export, stmt, target) in &self.cjs.function_exports {
      let binding = match target {
        CjsFunction::Inline(id) => Some(CjsBinding::Function(id)),
        CjsFunction::Local(id) => self.cjs.bindings.get(&id).copied(),
        CjsFunction::Unknown => None,
      };
      let accesses: &[CjsThisUsage] = match binding {
        _ if has_direct_eval || may_have_setters => &[CjsThisUsage::Unknown],
        Some(CjsBinding::NonCallable) => continue,
        Some(CjsBinding::Function(id)) => self.cjs.this_usage.get(&id).map_or(&[], Vec::as_slice),
        None => &[CjsThisUsage::Unknown],
      };
      if accesses.is_empty() {
        if only_static_writes && let Some(export) = export {
          export
            .flags_mut(&mut self.result.symbol_ref_db)
            .insert(SymbolRefFlags::CjsFunctionNeverReadsThis);
        }
        continue;
      }
      let mut keep_all = false;
      for &access in accesses {
        let name = match access {
          CjsThisUsage::DynamicRead => {
            keep_all = true;
            continue;
          }
          CjsThisUsage::Unknown => {
            self.cjs.has_unknown_writes = true;
            keep_all = true;
            break;
          }
          CjsThisUsage::Call(name) => {
            calls.push((stmt, name));
            continue;
          }
          CjsThisUsage::Read(name) | CjsThisUsage::Write(name) => {
            if matches!(access, CjsThisUsage::Write(_)) {
              if name == "__esModule" {
                self.cjs.es_module_flag_mutated = true;
              } else if name == "default" {
                self.cjs.default_deleted = true;
              }
            }
            name
          }
        };
        let Some(exports) = self.result.commonjs_exports.get(name) else { continue };
        for export in exports {
          let symbol = export.referenced;
          if !matches!(access, CjsThisUsage::Read(_)) {
            self.result.constant_export_map.remove(&symbol.symbol);
            symbol
              .flags_mut(&mut self.result.symbol_ref_db)
              .insert(SymbolRefFlags::CjsWrittenViaThis);
          }
          reference(stmt, symbol);
        }
      }
      if keep_all {
        reference(stmt, namespace);
      }
    }

    // All writers must be known before we follow calls to sibling methods.
    calls.extend(self.cjs.exports_calls.iter().copied());
    for (stmt, name) in calls {
      let target = if let Some([export]) = self.result.commonjs_exports.get(name).map(Vec::as_slice)
        && !export
          .referenced
          .flags(&self.result.symbol_ref_db)
          .is_some_and(|flags| flags.contains(SymbolRefFlags::CjsWrittenViaThis))
      {
        export
          .referenced
          .flags_mut(&mut self.result.symbol_ref_db)
          .insert(SymbolRefFlags::CjsCalledViaThis);
        export.referenced
      } else {
        self.cjs.has_unknown_writes = true;
        namespace
      };
      reference(stmt, target);
    }
  }

  pub fn commonjs_export_analyzer(
    &mut self,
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
          if member_expr.object().node_id() != ident_ref.node_id() {
            self.cjs.has_unknown_writes = true;
            return None;
          }
          let Some(property_name) = member_expr.static_property_name() else {
            // `module[key]` can read or write `module['exports']`.
            self.cjs.has_unknown_writes = true;
            return None;
          };
          if property_name != "exports" {
            if self.member_expr_is_called(cursor) {
              self.cjs.has_unknown_writes = true;
            }
            return None;
          }
          if self.member_expr_write_kind(cursor).is_some() {
            self.cjs.has_unknown_writes = true;
            if let Some(AstKind::AssignmentExpression(assignment_expr)) =
              cursor.checked_sub(1).and_then(|idx| self.visit_path.get(idx))
            {
              return self.check_assignment_is_cjs_reexport(assignment_expr);
            }
            return None;
          }
          let Some(parent_parent_idx) = cursor.checked_sub(1) else {
            self.cjs.has_unknown_writes = true;
            return None;
          };
          let parent_parent_kind = self.visit_path.get(parent_parent_idx)?;
          match parent_parent_kind {
            parent_parent_kind if parent_parent_kind.is_member_expression_kind() => {
              let parent_parent = parent_parent_kind.as_member_expression_kind().unwrap();
              if parent_parent.object().node_id() != parent.node_id() {
                self.cjs.has_unknown_writes = true;
                return None;
              }
              self.check_assignment_target_property(&parent_parent, parent_parent_idx)
            }
            AstKind::CallExpression(call_expr)
              if call_expr
                .arguments
                .first()
                .is_some_and(|arg| arg.node_id() == parent.node_id()) =>
            {
              self.check_object_define_property(call_expr, parent_parent_idx)
            }
            _ => {
              if !self.is_value_non_escaping(cursor, parent.node_id()) {
                self.cjs.has_unknown_writes = true;
              }
              None
            }
          }
        }
        CjsGlobalAssignmentType::ExportsAssignment => {
          // one scenario:
          // 1. exports.__esModule = true;
          let member_expr = kind.as_member_expression_kind().unwrap();
          if member_expr.object().node_id() != ident_ref.node_id() {
            self.cjs.has_unknown_writes = true;
            return None;
          }
          self.check_assignment_target_property(&member_expr, cursor)
        }
      },
      AstKind::CallExpression(call_expr)
        if call_expr.arguments.first().is_some_and(|arg| arg.node_id() == ident_ref.node_id()) =>
      {
        // one scenario:
        // 1. Object.defineProperty(exports, "__esModule", { value: true });
        self.check_object_define_property(call_expr, cursor)
      }
      _ => {
        if !self.is_value_non_escaping(self.visit_path.len(), ident_ref.node_id()) {
          self.cjs.has_unknown_writes = true;
        }
        None
      }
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

  /// Recognize the `__esModule` marker and property definitions on the exports object.
  fn check_object_define_property(
    &mut self,
    call_expr: &ast::CallExpression<'_>,
    call_idx: usize,
  ) -> Option<CommonJsAstType> {
    let usage =
      is_object_define_property_es_module(&self.result.symbol_ref_db.ast_scopes, call_expr);
    match &usage {
      Some(CommonJsAstType::EsModuleFlag) => {
        if !self.expr_result_is_unused(call_idx, call_expr.node_id()) {
          self.cjs.has_unknown_writes = true;
        }
        if self.is_unconditional_module_level_path(call_idx)
          && self.result.import_records.is_empty()
        {
          self.cjs.has_unconditional_es_module_flag = true;
        }
      }
      Some(CommonJsAstType::ExportsPropWrite(prop)) => {
        if !self.expr_result_is_unused(call_idx, call_expr.node_id())
          || prop == "*"
          || prop == "__proto__"
        {
          self.cjs.has_unknown_writes = true;
        }
        if prop == "__esModule" {
          self.cjs.es_module_flag_mutated = true;
        } else if prop == "default"
          && self.is_unconditional_module_level_path(call_idx)
          && self.result.import_records.is_empty()
        {
          self.cjs.has_unconditional_default_export = true;
        }
        self.record_cjs_accessors(call_expr);
      }
      // `Object.assign(exports, ...)`, `foo.bar(exports)`, `bump(exports)`, or shadowed `Object`:
      // the exports object is passed as an argument and escapes.
      Some(CommonJsAstType::ExportsRead | CommonJsAstType::Reexport(_)) | None => {
        self.cjs.has_unknown_writes = true;
      }
    }
    usage
  }

  /// Check if the member expression is a valid assignment target for `__esModule` flag.
  fn check_assignment_target_property(
    &mut self,
    member_expr: &MemberExpressionKind<'ast>,
    member_idx: usize,
  ) -> Option<CommonJsAstType> {
    let static_property_name = member_expr.static_property_name();
    let Some(write_kind) = self.member_expr_write_kind(member_idx) else {
      if self.member_expr_is_called(member_idx) {
        if let Some(name) =
          static_property_name.and_then(JSStr::as_str).filter(|name| *name != "__proto__")
        {
          self.cjs.exports_calls.push((self.current_stmt_idx, name));
        } else {
          self.cjs.has_unknown_writes = true;
        }
      }
      return Some(CommonJsAstType::ExportsRead);
    };

    // Rolldown stores export names as UTF-8, so a name with a lone surrogate is treated like a
    // computed one.
    let Some(static_property_name) = static_property_name.and_then(JSStr::as_str) else {
      self.cjs.has_unknown_writes = true;
      return Some(CommonJsAstType::ExportsPropWrite(CompactStr::from("*")));
    };
    if static_property_name == "__proto__" {
      self.cjs.has_unknown_writes = true;
      return Some(CommonJsAstType::ExportsPropWrite(CompactStr::from("__proto__")));
    }
    if static_property_name == "default" {
      match write_kind {
        MemberExprWriteKind::Delete => {
          self.cjs.default_deleted = true;
        }
        MemberExprWriteKind::Assign => {
          if let Some(AstKind::AssignmentExpression(assign)) =
            member_idx.checked_sub(1).and_then(|idx| self.visit_path.get(idx))
            && assign.operator == ast::AssignmentOperator::Assign
            && self.is_unconditional_module_level_path(member_idx)
            && self.result.import_records.is_empty()
          {
            self.cjs.has_unconditional_default_export = true;
          }
        }
      }
      return Some(CommonJsAstType::ExportsPropWrite(CompactStr::from("default")));
    }
    if static_property_name != "__esModule" {
      return Some(CommonJsAstType::ExportsPropWrite(CompactStr::from(static_property_name)));
    }

    let parent = member_idx.checked_sub(1).and_then(|idx| self.visit_path.get(idx))?;
    let Some(assignment_expr) = parent.as_assignment_expression() else {
      self.cjs.es_module_flag_mutated = true;
      return Some(CommonJsAstType::ExportsPropWrite("__esModule".into()));
    };

    let Expression::BooleanLiteral(bool_lit) = &assignment_expr.right else {
      self.cjs.es_module_flag_mutated = true;
      return Some(CommonJsAstType::ExportsPropWrite("__esModule".into()));
    };
    if bool_lit.value && assignment_expr.operator == ast::AssignmentOperator::Assign {
      if self.is_unconditional_module_level_path(member_idx)
        && self.result.import_records.is_empty()
      {
        self.cjs.has_unconditional_es_module_flag = true;
      }
      Some(CommonJsAstType::EsModuleFlag)
    } else {
      self.cjs.es_module_flag_mutated = true;
      None
    }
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
