use bitflags::bitflags;
use oxc::ast::{
  AstKind, MemberExpressionKind,
  ast::{self, AssignmentExpression, Expression, IdentifierReference, PropertyKey},
};
use oxc::ast_visit::{VisitJs, walk_js};
use oxc::semantic::{NodeId, Scoping, SymbolId};
use oxc::span::Span;
use oxc_str::{CompactStr, JSStr};
use rolldown_common::{
  AstScopes, CjsPropAliasUsage, EcmaModuleAstUsage, MemberExprWriteKind, StmtInfoIdx, SymbolRef,
  SymbolRefFlags,
};
use rolldown_ecmascript_utils::ExpressionExt;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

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
  /// A known name. A lone surrogate uses `*` because it cannot name a UTF-8 export.
  ExportsPropWrite(CompactStr),
  /// A computed key that can overwrite any known property.
  DynamicWrite,
  /// Read global `exports` object, but not write to it. e.g.
  /// `console.log(exports)`
  ExportsRead,
  EsModuleFlag,
  ToStringTag,
  Reexport(NodeId),
}

#[derive(Clone, Copy)]
pub(super) enum CjsFunction {
  Inline(NodeId),
  Wrapper(NodeId),
  Local(SymbolId),
  AccessorLocal(SymbolId),
  Unknown,
  AccessorUnknown,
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

/// `__toESM` needs both an enabled marker and an own default property.
#[derive(Default)]
pub(super) struct CjsDefaultInterop {
  pub(super) has_unconditional_marker: bool,
  /// The scanner recognized a namespace header containing `Symbol.toStringTag`.
  has_to_string_tag: bool,
  pub(super) default_export: Option<SymbolRef>,
}

bitflags! {
  #[derive(Default, Clone, Copy)]
  pub(super) struct CjsDefaultWriteFlags: u8 {
    /// `Object.defineProperty(exports, "default", ...)` can create a non-writable or accessor `default`.
    const HasDefinePropertyDefault = 1;
    /// `exports.default = ...` inside a function/class field could run after a wrapper overwrites `default`.
    const HasNestedDefaultWrite = 1 << 1;
    /// `module.exports = ...` inside a function/class field could run after a top-level self-default write.
    const HasNestedModuleExportsAssign = 1 << 2;
    /// An unconditional top-level `module.exports.default = module.exports` ran after the last
    /// `module.exports = ...` assignment visited so far.
    const UnconditionalSelfDefaultOverwrite = 1 << 3;
    /// A non-self callable value was written onto `module.exports.<prop>` (or via
    /// `Object.defineProperty(module.exports, ...)`), or a property was deleted / `__proto__` was written,
    /// so a method call could mutate `this.default`.
    const HasModuleExportsCallableProp = 1 << 4;
    /// At least one unconditional top-level `module.exports = require(...)` ran in this module.
    const HasUnconditionalCjsReexport = 1 << 5;
    /// A non-reexport assignment replaced `module.exports` or rebound `exports`.
    const HasNonReexportExportsAssign = 1 << 6;
  }
}

const OPAQUE_CJS_INTEROP: EcmaModuleAstUsage =
  EcmaModuleAstUsage::MayHaveCjsDefault.union(EcmaModuleAstUsage::MayHaveCjsEsModule);

fn assignment_target_node_id(target: &ast::AssignmentTarget<'_>) -> Option<NodeId> {
  match target {
    ast::AssignmentTarget::AssignmentTargetIdentifier(id) => Some(id.node_id()),
    ast::AssignmentTarget::StaticMemberExpression(member) => Some(member.node_id()),
    ast::AssignmentTarget::ComputedMemberExpression(member) => Some(member.node_id()),
    _ => None,
  }
}

fn member_expr_write_kind_in_path(
  visit_path: &[AstKind<'_>],
  member_idx: usize,
) -> Option<MemberExprWriteKind> {
  let member_expr_kind = visit_path.get(member_idx).and_then(AstKind::as_member_expression_kind)?;
  let parent_idx = member_idx.checked_sub(1)?;
  if member_expr_kind.is_assigned_to_in_parent(&visit_path[parent_idx]) {
    return Some(MemberExprWriteKind::Assign);
  }
  for ancestor in visit_path[..member_idx].iter().rev() {
    match ancestor {
      AstKind::ParenthesizedExpression(_) | AstKind::ChainExpression(_) => {}
      AstKind::UnaryExpression(expr) if expr.operator == ast::UnaryOperator::Delete => {
        return Some(MemberExprWriteKind::Delete);
      }
      _ => return None,
    }
  }
  None
}

fn member_expr_is_called_in_path(visit_path: &[AstKind<'_>], member_idx: usize) -> bool {
  let mut callee_id = visit_path[member_idx].node_id();
  for ancestor in visit_path[..member_idx].iter().rev() {
    match ancestor {
      AstKind::ParenthesizedExpression(_) | AstKind::ChainExpression(_) => {
        callee_id = ancestor.node_id();
      }
      AstKind::CallExpression(call) => return call.callee.node_id() == callee_id,
      AstKind::TaggedTemplateExpression(tagged) => return tagged.tag.node_id() == callee_id,
      _ => return false,
    }
  }
  false
}

#[derive(Clone, Copy)]
enum CjsValueBinding {
  ModuleExports,
  Exports,
  LocalAlias(SymbolId),
  ModuleObj,
}

impl CjsValueBinding {
  fn is_exports_value(self) -> bool {
    !matches!(self, Self::ModuleObj)
  }
}

enum CjsPropRead {
  None,
  Static(CompactStr),
  Dynamic,
}

enum CjsValueUse {
  /// Read-only inspection or discarded expression; cannot mutate or leak the object.
  ReadOnly,
  /// Assigned onto static properties of `exports` / `module.exports` without escaping.
  SelfAliasProps(SmallVec<[CompactStr; 2]>),
  /// Bound to a stable local variable (e.g. `var lib = module.exports = require(...)`).
  LocalAlias(SymbolId, SmallVec<[CompactStr; 2]>),
  /// Static property read whose value escapes or is mutated on a nested property.
  EscapingPropRead(CompactStr),
  /// Arbitrary mutation or escape of `module` / `exports` / `module.exports`.
  Opaque,
}

/// CommonJS analysis state used only while scanning one module.
pub(super) struct CjsScanState<'ast> {
  /// First uses of `exports` and `module` in assignment targets for `commonjs_variable_in_esm`.
  pub(super) exports_ident: Option<Span>,
  pub(super) module_ident: Option<Span>,
  pub(super) named_exports_usage: FxHashMap<CompactStr, CommonjsExportSymbolUsage>,
  /// Only unconditional exports can also enable the named import call optimization.
  pub(super) function_exports: Vec<(Option<SymbolRef>, StmtInfoIdx, CjsFunction)>,
  /// Keyed by the ordinary function that owns each `this`, including uses in nested arrows.
  this_usage: FxHashMap<NodeId, Vec<CjsThisUsage<'ast>>>,
  /// Global `exports` references, excluding discarded data property definitions.
  pub(super) global_exports_ref_count: usize,
  /// Stable top-level bindings used to resolve `exports.f = f` after scanning.
  bindings: FxHashMap<SymbolId, CjsBinding>,
  /// Root bindings that a block function can overwrite in a non-strict CommonJS wrapper.
  pub(super) annex_b_writes: Vec<SymbolId>,
  /// The exports object can be replaced or its properties written through `this`.
  pub(super) has_unknown_writes: bool,
  /// Interop flags (`MayHaveCjsDefault`, `MayHaveCjsEsModule`) introduced by `module` / `exports`
  /// uses beyond static property writes, namespace markers, and tracked `require(...)` re-exports.
  pub(super) interop_usage: EcmaModuleAstUsage,
  /// Static properties assigned `exports` / `module.exports` without escaping.
  self_aliased_props: FxHashSet<CompactStr>,
  /// Static properties read off `exports` / `module.exports` in a non-read-only context.
  escaping_prop_reads: FxHashSet<CompactStr>,
  /// Stable local variables initialized directly from `exports` / `module.exports`.
  exports_alias_symbols: FxHashSet<SymbolId>,
  /// The wrapper uses the object as a receiver or lets it escape.
  has_wrapper_receiver: bool,
  pub(super) default_write_flags: CjsDefaultWriteFlags,
  pub(super) interop: CjsDefaultInterop,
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
      annex_b_writes: Vec::new(),
      has_unknown_writes: false,
      interop_usage: EcmaModuleAstUsage::empty(),
      self_aliased_props: FxHashSet::default(),
      escaping_prop_reads: FxHashSet::default(),
      exports_alias_symbols: FxHashSet::default(),
      has_wrapper_receiver: false,
      default_write_flags: CjsDefaultWriteFlags::empty(),
      interop: CjsDefaultInterop::default(),
    }
  }
}

impl<'me, 'ast: 'me> AstScanner<'me, 'ast> {
  // An unresolved identifier can still refer to a property of a `with` object.
  fn is_global_builtin(&self, id: &IdentifierReference) -> bool {
    self.is_global_identifier_reference(id)
      && !self.visit_path.iter().any(|kind| matches!(kind, AstKind::WithStatement(_)))
  }

  /// Values that cannot be called with the exports object as their receiver.
  pub(super) fn is_non_callable_cjs_value(&self, value: &Expression<'ast>) -> bool {
    match value {
      Expression::ArrayExpression(_)
      | Expression::ObjectExpression(_)
      | Expression::BinaryExpression(_)
      | Expression::TemplateLiteral(_)
      | Expression::UnaryExpression(_) => true,
      Expression::ClassExpression(class) => class.decorators.is_empty(),
      Expression::ConditionalExpression(expr) => {
        self.is_non_callable_cjs_value(&expr.consequent)
          && self.is_non_callable_cjs_value(&expr.alternate)
      }
      Expression::AssignmentExpression(assign)
        if assign.operator == ast::AssignmentOperator::Assign =>
      {
        self.is_non_callable_cjs_value(&assign.right)
      }
      // React's Fragment and other tags are bound to Symbol.for(...) results.
      Expression::CallExpression(call) => {
        matches!(&call.callee, Expression::Identifier(id)
          if id.name == "Symbol" && self.is_global_builtin(id))
          || matches!(call.callee.as_member_expression(), Some(member)
          if member.is_specific_member_access("Symbol", "for")
            && member.object().get_identifier_reference().is_some_and(|id| self.is_global_builtin(id)))
      }
      Expression::NewExpression(new) => {
        matches!(&new.callee, Expression::Identifier(id)
          if matches!(id.name.as_str(), "Map" | "Set" | "WeakMap" | "WeakSet") && self.is_global_builtin(id))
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
    let access = self.cjs_this_access(this);
    match owner {
      Some(AstKind::Function(function)) => {
        self.cjs.this_usage.entry(function.node_id()).or_default().push(access);
      }
      Some(_) => {}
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
        self.record_wrapper_access(this.node_id(), access);
      }
    }
  }

  fn record_wrapper_access(&mut self, id: NodeId, access: CjsThisUsage<'ast>) {
    // A helper lookup such as `this.__awaiter` still needs the property,
    // but doesn't call any exported function with the object as its receiver.
    self.cjs.has_wrapper_receiver |= !matches!(access, CjsThisUsage::Read(_));
    self.cjs.function_exports.push((None, self.current_stmt_idx, CjsFunction::Wrapper(id)));
    self.cjs.this_usage.entry(id).or_default().push(access);
  }

  /// Attach descriptor dependencies to the statement that installs them. A getter
  /// called by `this.cfg` can itself read other exports through `this`.
  /// Returns true for a data descriptor. Accessors can receive the exports object
  /// even when a named import only reads the property.
  fn record_cjs_descriptor(&mut self, call: &ast::CallExpression<'_>) -> bool {
    let Some(ast::Argument::ObjectExpression(descriptor)) = call.arguments.get(2) else {
      self.cjs.function_exports.push((None, self.current_stmt_idx, CjsFunction::AccessorUnknown));
      return false;
    };
    let mut has_value = false;
    let mut has_accessor = false;
    for prop in &descriptor.properties {
      // A null prototype cannot supply inherited accessors.
      let Some(key) = prop
        .key()
        .and_then(PropertyKey::static_name)
        .filter(|key| key != "__proto__" || prop.as_property().is_some_and(|p| p.value.is_null()))
      else {
        self.cjs.function_exports.push((None, self.current_stmt_idx, CjsFunction::AccessorUnknown));
        return false;
      };
      // A descriptor can also replace an existing method with a data property.
      let is_accessor = if key == "value" {
        has_value = true;
        if prop.as_property().is_some_and(|p| self.is_non_callable_cjs_value(&p.value)) {
          continue;
        }
        false
      } else if key == "get" || key == "set" {
        has_accessor = true;
        true
      } else {
        continue;
      };
      let target = match prop {
        ast::ObjectPropertyKind::MethodProperty(m) if m.kind == ast::ObjectMethodKind::Method => {
          if is_accessor {
            CjsFunction::Wrapper(m.value.node_id())
          } else {
            CjsFunction::Inline(m.value.node_id())
          }
        }
        ast::ObjectPropertyKind::ObjectProperty(p) if p.value.is_function() => {
          if is_accessor {
            CjsFunction::Wrapper(p.value.node_id())
          } else {
            CjsFunction::Inline(p.value.node_id())
          }
        }
        ast::ObjectPropertyKind::ObjectProperty(p)
          if p.value.is_void()
            || matches!(&p.value, Expression::Identifier(id) if id.name == "undefined" && self.is_global_identifier_reference(id)) =>
        {
          continue;
        }
        ast::ObjectPropertyKind::ObjectProperty(p) => {
          p.value.as_identifier().and_then(|id| self.resolve_symbol_from_reference(id)).map_or(
            if is_accessor { CjsFunction::AccessorUnknown } else { CjsFunction::Unknown },
            if is_accessor { CjsFunction::AccessorLocal } else { CjsFunction::Local },
          )
        }
        _ if is_accessor => CjsFunction::AccessorUnknown,
        _ => CjsFunction::Unknown,
      };
      self.cjs.function_exports.push((None, self.current_stmt_idx, target));
    }
    has_value && !has_accessor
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

  pub(super) fn replacement_ignores_receiver(
    &mut self,
    node: NodeId,
    value: &Expression<'ast>,
  ) -> bool {
    match value {
      Expression::Identifier(id) => {
        if let Some(local) = self.resolve_symbol_from_reference(id)
          && self.is_root_symbol(local)
        {
          self
            .result
            .stmt_infos
            .cjs_receiver_refs
            .get_or_insert_default()
            .replacements
            .insert(node, (self.immutable_ctx.idx, local).into());
        }
        false
      }
      // A class field can capture the object returned by `super()` even at top level.
      Expression::ArrowFunctionExpression(_) if self.is_top_level && !self.is_this_nested() => true,
      Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_) => {
        #[derive(Default)]
        struct ThisFinder(bool);
        impl VisitJs<'_> for ThisFinder {
          fn visit_this_expression(&mut self, _: &ast::ThisExpression) {
            self.0 = true;
          }

          // An arrow's `super.x` uses the enclosing receiver for calls and writes.
          fn visit_super(&mut self, _: &ast::Super) {
            self.0 = true;
          }
        }
        let mut finder = ThisFinder::default();
        finder.visit_expression(value);
        !finder.0 && !self.result.symbol_ref_db.scoping().root_scope_flags().contains_direct_eval()
      }
      // Custom console properties can implement their own `bind`.
      Expression::CallExpression(call)
        if let Some(bind) = call.callee.as_member_expression()
          && bind.static_property_name().is_some_and(|name| name == "bind")
          && let Some(method) = bind.object().as_member_expression()
          && matches!(
            method.static_property_name().and_then(JSStr::as_str),
            Some("log" | "info" | "warn" | "error" | "debug" | "trace")
          )
          && matches!(method.object(), Expression::Identifier(id) if id.name == "console" && self.is_global_builtin(id))
          && matches!(call.arguments.first(), Some(ast::Argument::Identifier(id)) if id.name == "console" && self.is_global_builtin(id)) =>
      {
        true
      }
      _ => self.is_non_callable_cjs_value(value),
    }
  }

  // A write through `const alias = lib` need not mention the original binding again.
  fn cjs_alias_has_member_write(&self, parent: &AstKind<'ast>) -> bool {
    let AstKind::VariableDeclarator(decl) = parent else { return false };
    let ast::BindingPattern::BindingIdentifier(id) = &decl.id else { return false };
    self
      .result
      .symbol_ref_db
      .scoping()
      .get_resolved_references(id.symbol_id())
      .any(|reference| reference.flags().is_member_write_target())
  }

  pub(super) fn record_cjs_object_use(
    &mut self,
    symbol: SymbolRef,
    idx: usize,
    node: NodeId,
    write: bool,
  ) {
    let parent = self.visit_path[..idx].last();
    // An alias of a deferred namespace rejects writes. Its `ns.default` can
    // still refer to the mutable exports object.
    let alias_write = parent.is_some_and(|kind| self.cjs_alias_has_member_write(kind))
      && (idx < self.visit_path.len()
        || !self.result.import_records[self.result.named_imports[&symbol].record_idx]
          .is_defer_phase());
    let flag = if write || alias_write {
      SymbolRefFlags::HasComputedMemberWrite
    } else if let Some(AstKind::ComputedMemberExpression(expr)) = parent
      && expr.object.node_id() == node
    {
      if !self.member_expr_is_called(idx - 1) {
        return;
      }
      SymbolRefFlags::HasComputedMemberCall
    } else if let Some(AstKind::CallExpression(call)) = parent
      && call.arguments.first().is_some_and(|arg| arg.node_id() == node)
      && let Some(callee) = call.callee.as_member_expression()
      && matches!(callee.object(), Expression::Identifier(id) if id.name == "Object" || id.name == "Reflect")
      && callee.static_property_name().and_then(JSStr::as_str).is_some_and(|name| {
        matches!(
          name,
          "assign"
            | "defineProperty"
            | "defineProperties"
            | "setPrototypeOf"
            | "set"
            | "deleteProperty"
        )
      })
    {
      SymbolRefFlags::HasComputedMemberWrite
    } else {
      SymbolRefFlags::CjsObjectEscapes
    };
    symbol.flags_mut(&mut self.result.symbol_ref_db).insert(flag);
  }

  pub(super) fn invalidate_annex_b_bindings(&mut self) {
    // A hoisted root declaration can follow the block that overwrites it.
    for id in &self.cjs.annex_b_writes {
      if let Some(flags) = self.result.symbol_ref_db.flags.get_mut(id) {
        flags.remove(SymbolRefFlags::NeverReadsThis);
      }
      self.cjs.bindings.remove(id);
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
    // Local uses of the object can supply it as a receiver even without an importer.
    let only_static_writes = !self.result.ast_usage.contains(EcmaModuleAstUsage::ModuleRef)
      && !self.cjs.has_wrapper_receiver
      && !has_direct_eval
      && !may_have_setters
      && self.cjs.global_exports_ref_count
        == self.result.commonjs_exports.values().map(Vec::len).sum::<usize>();

    // Attach dependencies to the assignment. React keeps some declarations
    // alive through prototype writes even when their exports are unused.
    let namespace = self.result.namespace_object_ref;
    let default_exports = self.result.commonjs_exports.get("default").map(Vec::as_slice);
    let mut calls = Vec::new();
    let mut writes = Vec::new();
    let mut deferred_unknown_writes = false;
    let mut deferred_non_default_unknown_writes = false;
    let mut this_interop = EcmaModuleAstUsage::empty();
    let stmts = &mut self.result.stmt_infos;
    let mut reference = |stmt: StmtInfoIdx, symbol: SymbolRef, defer: bool| {
      if defer {
        stmts.cjs_receiver_refs.get_or_insert_default().dependencies.push((stmt, symbol));
      } else {
        stmts[stmt].referenced_symbols.push(symbol.into());
      }
    };
    for &(export, stmt, target) in &self.cjs.function_exports {
      let binding = match target {
        CjsFunction::Inline(id) | CjsFunction::Wrapper(id) => Some(CjsBinding::Function(id)),
        CjsFunction::Local(id) | CjsFunction::AccessorLocal(id) => {
          self.cjs.bindings.get(&id).copied()
        }
        CjsFunction::Unknown | CjsFunction::AccessorUnknown => None,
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
      let is_wrapper = matches!(
        target,
        CjsFunction::Wrapper(_) | CjsFunction::AccessorLocal(_) | CjsFunction::AccessorUnknown
      );
      let defer = only_static_writes && !is_wrapper;
      let mut keep_all = false;
      for &access in accesses {
        let name = match access {
          CjsThisUsage::DynamicRead => {
            keep_all = true;
            continue;
          }
          CjsThisUsage::Unknown => {
            if is_wrapper {
              this_interop |=
                EcmaModuleAstUsage::MayHaveCjsDefault | EcmaModuleAstUsage::MayHaveCjsEsModule;
            }
            if defer {
              deferred_unknown_writes = true;
              if !export.is_some_and(|sym| {
                default_exports.is_some_and(|exps| exps.iter().any(|e| e.referenced == sym))
              }) {
                deferred_non_default_unknown_writes = true;
              }
            } else {
              self.cjs.has_unknown_writes = true;
            }
            keep_all = true;
            break;
          }
          CjsThisUsage::Call(name) => {
            calls.push((stmt, name));
            continue;
          }
          CjsThisUsage::Read(name) => name,
          CjsThisUsage::Write(name) => {
            if name == "default" {
              this_interop |= EcmaModuleAstUsage::MayHaveCjsDefault;
            } else if name == "__esModule" {
              this_interop |= EcmaModuleAstUsage::MayHaveCjsEsModule;
            }
            name
          }
        };
        let Some(exports) = self.result.commonjs_exports.get(name) else {
          // A computed call can also invoke a newly installed method.
          if matches!(access, CjsThisUsage::Write(_)) {
            writes.push((stmt, namespace));
          }
          continue;
        };
        for export in exports {
          let symbol = export.referenced;
          if !matches!(access, CjsThisUsage::Read(_)) {
            writes.push((stmt, symbol));
            self.result.constant_export_map.remove(&symbol.symbol);
            symbol
              .flags_mut(&mut self.result.symbol_ref_db)
              .insert(SymbolRefFlags::CjsWrittenViaThis);
          }
          reference(stmt, symbol, defer);
        }
      }
      if keep_all {
        reference(stmt, namespace, defer);
      }
    }

    // All writers must be known before we follow calls to sibling methods.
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
      reference(stmt, target, only_static_writes);
    }
    if deferred_unknown_writes || !writes.is_empty() {
      let refs = stmts.cjs_receiver_refs.get_or_insert_default();
      refs.unknown_writes = deferred_unknown_writes;
      refs.writes = writes;
    }
    self.analyze_cjs_alias_refs(program);
    self.record_cjs_default_interop(
      only_static_writes && !deferred_unknown_writes,
      only_static_writes && !deferred_non_default_unknown_writes,
      this_interop,
    );
  }

  /// Inspects all references to stable local aliases of `exports` / `module.exports`
  /// (e.g. `var lib = module.exports = require('./lib.cjs'); lib.extra = 2;`).
  fn analyze_cjs_alias_refs(&mut self, program: &ast::Program<'ast>) {
    if self.cjs.exports_alias_symbols.is_empty()
      || self.cjs.interop_usage.contains(OPAQUE_CJS_INTEROP)
    {
      return;
    }
    if self.cjs.annex_b_writes.iter().any(|sym| self.cjs.exports_alias_symbols.contains(sym)) {
      self.cjs.interop_usage |= OPAQUE_CJS_INTEROP;
      return;
    }

    let mut analyzer = CjsAliasRefAnalyzer {
      ast_scopes: &self.result.symbol_ref_db.ast_scopes,
      alias_symbols: &self.cjs.exports_alias_symbols,
      visit_path: Vec::new(),
      interop_usage: EcmaModuleAstUsage::empty(),
      self_aliased_props: FxHashSet::default(),
      escaping_prop_reads: FxHashSet::default(),
      has_callable_prop_or_delete: false,
    };
    walk_js::walk_program(&mut analyzer, program);
    self.cjs.interop_usage |= analyzer.interop_usage;
    self.cjs.self_aliased_props.extend(analyzer.self_aliased_props);
    self.cjs.escaping_prop_reads.extend(analyzer.escaping_prop_reads);
    if analyzer.has_callable_prop_or_delete {
      self.cjs.default_write_flags.insert(CjsDefaultWriteFlags::HasModuleExportsCallableProp);
    }
  }

  // __toESM needs both a truthy marker and an own default (#10360).
  // See internal-docs/linking/commonjs-import-calls/implementation.md.
  fn record_cjs_default_interop(
    &mut self,
    only_static_writes: bool,
    only_static_non_default_writes: bool,
    this_interop: EcmaModuleAstUsage,
  ) {
    // A logical assignment can enable the marker without a plain `= true`.
    // A helper declared before the marker can clear it after initialization.
    let marker_written = self.cjs.named_exports_usage["__esModule"].write != 0;
    let has_direct_eval =
      self.result.symbol_ref_db.scoping().root_scope_flags().contains_direct_eval();
    self.result.ast_usage.insert(this_interop | self.cjs.interop_usage);
    if has_direct_eval
      || self.cjs.self_aliased_props.iter().any(|prop| self.cjs.escaping_prop_reads.contains(prop))
    {
      self.result.ast_usage.insert(OPAQUE_CJS_INTEROP);
    }
    if !self.cjs.self_aliased_props.is_empty() || !self.cjs.escaping_prop_reads.is_empty() {
      self.result.cjs_prop_alias_usage = Some(Box::new(CjsPropAliasUsage {
        self_aliased_props: std::mem::take(&mut self.cjs.self_aliased_props),
        escaping_prop_reads: std::mem::take(&mut self.cjs.escaping_prop_reads),
      }));
    }
    if self.result.ast_usage.contains(EcmaModuleAstUsage::IsCjsReexport) {
      if self
        .cjs
        .default_write_flags
        .contains(CjsDefaultWriteFlags::UnconditionalSelfDefaultOverwrite)
        && !self.cjs.default_write_flags.intersects(
          CjsDefaultWriteFlags::HasNestedModuleExportsAssign
            | CjsDefaultWriteFlags::HasModuleExportsCallableProp,
        )
        && !self.result.ast_usage.contains(EcmaModuleAstUsage::MayHaveCjsDefault)
      {
        self.result.ast_usage.insert(EcmaModuleAstUsage::CjsDefaultOverwrittenWithSelf);
      }
      if self.cjs.default_write_flags.intersects(
        CjsDefaultWriteFlags::HasModuleExportsCallableProp
          | CjsDefaultWriteFlags::HasNonReexportExportsAssign
          | CjsDefaultWriteFlags::HasNestedModuleExportsAssign,
      ) || !self
        .cjs
        .default_write_flags
        .contains(CjsDefaultWriteFlags::HasUnconditionalCjsReexport)
      {
        self.result.ast_usage.insert(EcmaModuleAstUsage::CjsReexportMayAlterCallables);
      }
    }
    if only_static_non_default_writes
      && !self.cjs.has_unknown_writes
      && !self.cjs.default_write_flags.intersects(
        CjsDefaultWriteFlags::HasDefinePropertyDefault
          | CjsDefaultWriteFlags::HasNestedDefaultWrite,
      )
      && !this_interop.contains(EcmaModuleAstUsage::MayHaveCjsDefault)
    {
      self.result.ast_usage.insert(EcmaModuleAstUsage::CjsWritableDefault);
    }
    if marker_written {
      self.result.ast_usage.insert(EcmaModuleAstUsage::MayHaveCjsEsModule);
    }
    if !self.result.commonjs_exports.contains_key("default") {
      return;
    }
    if !marker_written && !self.result.ast_usage.contains(EcmaModuleAstUsage::EsModuleFlag) {
      return;
    }
    let written_via_this = |symbol: SymbolRef| {
      symbol
        .flags(&self.result.symbol_ref_db)
        .is_some_and(|flags| flags.contains(SymbolRefFlags::CjsWrittenViaThis))
    };
    let interop = &self.cjs.interop;
    if marker_written
      || !interop.has_unconditional_marker
      || interop.default_export.is_none_or(written_via_this)
      || self
        .result
        .commonjs_exports
        .get("__esModule")
        .is_some_and(|exports| exports.iter().any(|export| written_via_this(export.referenced)))
      || !self
        .cjs
        .named_exports_usage
        .get("default")
        .is_some_and(CommonjsExportSymbolUsage::can_be_inlined)
    {
      self.result.ast_usage.insert(EcmaModuleAstUsage::ConditionalCjsDefault);
    } else if only_static_writes && !self.cjs.has_unknown_writes {
      // An alias such as `exports.default = exports` fails the static-writes check.
      self.result.ast_usage.insert(EcmaModuleAstUsage::SeparateCjsDefault);
    } else if interop.has_to_string_tag {
      // Recognizing Rolldown's header enables tree shaking even with re-export getters.
      // Keep the runtime lookup so a same-named export cannot displace the default.
      self.result.ast_usage.insert(EcmaModuleAstUsage::ConditionalCjsDefault);
    }
  }

  fn is_exports_ident_expr(&self, expr: &Expression<'_>) -> bool {
    is_exports_ident_expr_in_path(&self.result.symbol_ref_db.ast_scopes, &self.visit_path, expr)
  }

  fn is_module_exports_expr(&self, expr: &Expression<'_>) -> bool {
    is_module_exports_expr_in_path(&self.result.symbol_ref_db.ast_scopes, &self.visit_path, expr)
  }

  fn is_module_exports_assign_target(&self, target: &ast::AssignmentTarget<'_>) -> bool {
    is_module_exports_assign_target_in_path(
      &self.result.symbol_ref_db.ast_scopes,
      &self.visit_path,
      target,
    )
  }

  fn is_cjs_exports_assign_target(&self, target: &ast::AssignmentTarget<'_>) -> bool {
    is_cjs_exports_assign_target_in_path(
      &self.result.symbol_ref_db.ast_scopes,
      &self.visit_path,
      target,
    )
  }

  /// Whether a `default` property write assigns the exact same exports binding back onto itself
  /// (`module.exports.default = module.exports`, `module.exports.default = module.exports.default || module.exports`,
  /// or the `exports` equivalents), which cannot make `.default` resolve to a new object distinct
  /// from the exports object itself.
  fn is_self_alias_default_write(&self, ty: CjsGlobalAssignmentType, end: usize) -> bool {
    let (member_idx, binding) = match ty {
      CjsGlobalAssignmentType::ModuleExportsAssignment if end >= 3 => {
        (end - 2, CjsValueBinding::ModuleExports)
      }
      CjsGlobalAssignmentType::ExportsAssignment if end >= 2 => (end - 1, CjsValueBinding::Exports),
      _ => return false,
    };
    is_self_alias_default_write_in_path(
      &self.result.symbol_ref_db.ast_scopes,
      &self.visit_path,
      binding,
      member_idx,
    )
  }

  fn is_module_exports_self_alias_rhs(&self, expr: &Expression<'_>) -> bool {
    let ast_scopes = &self.result.symbol_ref_db.ast_scopes;
    let mut rhs = expr.without_parentheses();
    while let Expression::AssignmentExpression(inner) = rhs
      && inner.operator == ast::AssignmentOperator::Assign
      && cjs_prop_assign_target_name(
        ast_scopes,
        &self.visit_path,
        &inner.left,
        CjsValueBinding::ModuleExports,
        true,
      )
      .is_some()
    {
      rhs = inner.right.without_parentheses();
    }
    is_module_exports_expr_in_path(ast_scopes, &self.visit_path, rhs)
  }

  /// Whether a `default` property write unconditionally overwrites `module.exports.default`
  /// with `module.exports` via a top-level plain `=` assignment (excluding logical fallbacks
  /// such as `||` / `??` / `||=`).
  fn is_unconditional_self_default_overwrite(&self, end: usize) -> bool {
    if end < 3 {
      return false;
    }
    let member_idx = end - 2;
    let assign_idx = end - 3;
    let AstKind::AssignmentExpression(assign) = self.visit_path[assign_idx] else {
      return false;
    };
    if assign.operator != ast::AssignmentOperator::Assign
      || assignment_target_node_id(&assign.left) != Some(self.visit_path[member_idx].node_id())
      || !self.is_unconditional_module_level_expr(&self.visit_path[..assign_idx])
    {
      return false;
    }
    self.is_module_exports_self_alias_rhs(&assign.right)
  }

  /// Interop flags (`MayHaveCjsDefault`, `MayHaveCjsEsModule`) that assigning `expr` to
  /// `module.exports` or `exports` can introduce beyond tracked `require(...)` re-exports
  /// and references to `exports` / `module.exports` themselves.
  fn cjs_assigned_value_interop(&self, expr: &Expression<'ast>) -> EcmaModuleAstUsage {
    match expr {
      Expression::ParenthesizedExpression(paren) => {
        self.cjs_assigned_value_interop(&paren.expression)
      }
      Expression::ObjectExpression(obj) => {
        let mut usage = EcmaModuleAstUsage::empty();
        for prop in &obj.properties {
          if matches!(
            prop,
            ast::ObjectPropertyKind::MethodProperty(m)
              if m.kind != ast::ObjectMethodKind::Method
          ) {
            return OPAQUE_CJS_INTEROP;
          }
          let Some(name) = prop.key().and_then(PropertyKey::static_name) else {
            return OPAQUE_CJS_INTEROP;
          };
          if name == "__proto__" {
            if !prop.as_property().is_some_and(|p| p.value.is_null()) {
              return OPAQUE_CJS_INTEROP;
            }
          } else if name == "default" {
            usage |= EcmaModuleAstUsage::MayHaveCjsDefault;
          } else if name == "__esModule" {
            usage |= EcmaModuleAstUsage::MayHaveCjsEsModule;
          }
        }
        usage
      }
      Expression::ArrayExpression(_)
      | Expression::FunctionExpression(_)
      | Expression::ArrowFunctionExpression(_)
      | Expression::TemplateLiteral(_)
      | Expression::UnaryExpression(_)
      | Expression::BinaryExpression(_) => EcmaModuleAstUsage::empty(),
      Expression::Identifier(id) if id.name == "undefined" && self.is_global_builtin(id) => {
        EcmaModuleAstUsage::empty()
      }
      _ if self.is_exports_ident_expr(expr) || self.is_module_exports_expr(expr) => {
        EcmaModuleAstUsage::empty()
      }
      Expression::CallExpression(call)
        if call.arguments.len() == 1
          && call.arguments[0].as_expression().is_some_and(Expression::is_null)
          && call.callee.as_member_expression().is_some_and(|member| {
            member.is_specific_member_access("Object", "create")
              && member
                .object()
                .get_identifier_reference()
                .is_some_and(|id| self.is_global_builtin(id))
          }) =>
      {
        EcmaModuleAstUsage::empty()
      }
      Expression::AssignmentExpression(assign)
        if (assign.operator == ast::AssignmentOperator::Assign || assign.operator.is_logical())
          && self.is_cjs_exports_assign_target(&assign.left) =>
      {
        if self.is_module_exports_assign_target(&assign.left)
          && self.check_assignment_is_cjs_reexport(assign).is_some()
        {
          EcmaModuleAstUsage::empty()
        } else {
          self.cjs_assigned_value_interop(&assign.right)
        }
      }
      Expression::ConditionalExpression(cond) => {
        self.cjs_assigned_value_interop(&cond.consequent)
          | self.cjs_assigned_value_interop(&cond.alternate)
      }
      Expression::LogicalExpression(logical) => match logical.operator {
        ast::LogicalOperator::And => self.cjs_assigned_value_interop(&logical.right),
        ast::LogicalOperator::Or | ast::LogicalOperator::Coalesce => {
          self.cjs_assigned_value_interop(&logical.left)
            | self.cjs_assigned_value_interop(&logical.right)
        }
      },
      Expression::SequenceExpression(seq) => seq
        .expressions
        .last()
        .map_or(EcmaModuleAstUsage::empty(), |expr| self.cjs_assigned_value_interop(expr)),
      _ if expr.is_literal() => EcmaModuleAstUsage::empty(),
      _ => OPAQUE_CJS_INTEROP,
    }
  }

  /// Classifies how `child` (whose ancestors sit at `visit_path[..end]`) is used:
  /// read-only, stored as a non-escaping self-alias property or stable local alias,
  /// read through a static property whose value escapes, or used opaquely.
  fn classify_cjs_value_use(
    &self,
    child: NodeId,
    end: usize,
    binding: CjsValueBinding,
  ) -> CjsValueUse {
    classify_cjs_value_use_in_path(
      &self.result.symbol_ref_db.ast_scopes,
      &self.visit_path,
      child,
      end,
      binding,
      true,
    )
  }

  fn record_cjs_value_use(&mut self, value_use: CjsValueUse) {
    match value_use {
      CjsValueUse::ReadOnly => {}
      CjsValueUse::SelfAliasProps(props) => {
        self.cjs.self_aliased_props.extend(props);
      }
      CjsValueUse::LocalAlias(symbol_id, props) => {
        self.cjs.self_aliased_props.extend(props);
        self.cjs.exports_alias_symbols.insert(symbol_id);
      }
      CjsValueUse::EscapingPropRead(prop) => {
        self.cjs.escaping_prop_reads.insert(prop);
      }
      CjsValueUse::Opaque => {
        self.cjs.interop_usage |= OPAQUE_CJS_INTEROP;
      }
    }
  }

  /// Records interop flags (`MayHaveCjsDefault`, `MayHaveCjsEsModule`) and self-alias /
  /// property-read escape tracking for a global `module` or `exports` reference.
  pub(super) fn record_cjs_ref_interop_usage(
    &mut self,
    ident_ref: &IdentifierReference,
    ty: CjsGlobalAssignmentType,
    ast_type: Option<&CommonJsAstType>,
    is_write: bool,
  ) {
    let end = self.visit_path.len();
    match ast_type {
      Some(CommonJsAstType::Reexport(_)) => {
        // `module.exports = require(...)` already tracks its target in
        // `cjs_reexport_require_node_ids`, so inspect how the assignment result is used.
        let value_use = if end >= 2
          && let AstKind::AssignmentExpression(assign) = self.visit_path[end - 2]
        {
          if assign.operator == ast::AssignmentOperator::Assign
            && self.is_unconditional_module_level_expr(&self.visit_path[..end - 2])
          {
            self.cjs.default_write_flags.insert(CjsDefaultWriteFlags::HasUnconditionalCjsReexport);
          }
          self.classify_cjs_value_use(
            self.visit_path[end - 2].node_id(),
            end - 2,
            CjsValueBinding::ModuleExports,
          )
        } else {
          CjsValueUse::Opaque
        };
        self.record_cjs_value_use(value_use);
        return;
      }
      Some(
        CommonJsAstType::ExportsPropWrite(_)
        | CommonJsAstType::EsModuleFlag
        | CommonJsAstType::ToStringTag,
      ) => {
        // `Object.defineProperty(module.exports, ...)` returns `module.exports`, so inspect
        // whether that return value escapes. `exports` calls already return `DynamicWrite`
        // when non-discarded, and plain property assignments return the RHS value.
        if matches!(ty, CjsGlobalAssignmentType::ModuleExportsAssignment)
          && end >= 2
          && matches!(self.visit_path[end - 2], AstKind::CallExpression(_))
        {
          let value_use = self.classify_cjs_value_use(
            self.visit_path[end - 2].node_id(),
            end - 2,
            CjsValueBinding::ModuleExports,
          );
          self.record_cjs_value_use(value_use);
        }
        if let Some(CommonJsAstType::ExportsPropWrite(prop)) = ast_type {
          if prop == "default" {
            if matches!(ty, CjsGlobalAssignmentType::ModuleExportsAssignment)
              && self.is_unconditional_self_default_overwrite(end)
            {
              self
                .cjs
                .default_write_flags
                .insert(CjsDefaultWriteFlags::UnconditionalSelfDefaultOverwrite);
            } else if !self.is_self_alias_default_write(ty, end) {
              self.cjs.interop_usage |= EcmaModuleAstUsage::MayHaveCjsDefault;
            }
          } else if prop == "__proto__" {
            self.cjs.interop_usage |= OPAQUE_CJS_INTEROP;
            self.cjs.default_write_flags.insert(CjsDefaultWriteFlags::HasModuleExportsCallableProp);
          }
        }
        return;
      }
      Some(CommonJsAstType::DynamicWrite | CommonJsAstType::ExportsRead) | None => {}
    }

    let (subject_id, subject_end, binding) = match ty {
      CjsGlobalAssignmentType::ModuleExportsAssignment => {
        if let Some(parent) = self.visit_path.last()
          && let Some(member) = parent.as_member_expression_kind()
          && member.object().node_id() == ident_ref.node_id()
        {
          match member.static_property_name().and_then(JSStr::as_str) {
            Some("exports") => (parent.node_id(), end - 1, CjsValueBinding::ModuleExports),
            Some(name) if name != "__proto__" => {
              if self.member_expr_is_called(end - 1) {
                self.cjs.interop_usage |= OPAQUE_CJS_INTEROP;
              }
              return;
            }
            _ => (ident_ref.node_id(), end, CjsValueBinding::ModuleObj),
          }
        } else {
          (ident_ref.node_id(), end, CjsValueBinding::ModuleObj)
        }
      }
      CjsGlobalAssignmentType::ExportsAssignment => {
        (ident_ref.node_id(), end, CjsValueBinding::Exports)
      }
    };

    // An assignment to `module.exports` or `exports` whose value does not escape can only
    // introduce whatever interop properties its RHS expression can carry.
    if binding.is_exports_value()
      && subject_end >= 1
      && let AstKind::AssignmentExpression(assign) = self.visit_path[subject_end - 1]
      && (assign.operator == ast::AssignmentOperator::Assign || assign.operator.is_logical())
      && assignment_target_node_id(&assign.left) == Some(subject_id)
    {
      self.cjs.default_write_flags.insert(CjsDefaultWriteFlags::HasNonReexportExportsAssign);
      let value_use = self.classify_cjs_value_use(assign.node_id(), subject_end - 1, binding);
      let rhs_usage = self.cjs_assigned_value_interop(&assign.right);
      self.cjs.interop_usage |= rhs_usage;
      self.record_cjs_value_use(value_use);
      return;
    }

    if is_write {
      self.cjs.interop_usage |= OPAQUE_CJS_INTEROP;
    } else {
      let value_use = self.classify_cjs_value_use(subject_id, subject_end, binding);
      self.record_cjs_value_use(value_use);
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
          let property_name = member_expr.static_property_name()?;
          if property_name != "exports" {
            return None;
          }
          let parent_parent_kind = self.visit_path.get(cursor - 1)?;
          if self.cjs_alias_has_member_write(parent_parent_kind) {
            return Some(CommonJsAstType::DynamicWrite);
          }
          match parent_parent_kind {
            parent_parent_kind if parent_parent_kind.is_member_expression_kind() => {
              let parent_parent = parent_parent_kind.as_member_expression_kind().unwrap();
              let parent = self.visit_path.get(cursor - 2)?;
              // `module.exports.hook = fn` or `delete module.exports.hook` can replace or remove
              // `exports.hook`. This form has no facade symbol to carry receiver dependencies.
              if let Some(write_kind) = self.member_expr_write_kind(cursor - 1) {
                let is_proto =
                  parent_parent.static_property_name().is_some_and(|name| name == "__proto__");
                if matches!(write_kind, MemberExprWriteKind::Assign)
                  && let AstKind::AssignmentExpression(assign) = parent
                  && parent_parent.is_assigned_to_in_parent(parent)
                {
                  if is_proto || !self.is_non_callable_cjs_value(&assign.right) {
                    self.cjs.has_unknown_writes = true;
                    if is_proto || !self.is_module_exports_self_alias_rhs(&assign.right) {
                      self
                        .cjs
                        .default_write_flags
                        .insert(CjsDefaultWriteFlags::HasModuleExportsCallableProp);
                    }
                  }
                } else {
                  self.cjs.has_unknown_writes = true;
                  self
                    .cjs
                    .default_write_flags
                    .insert(CjsDefaultWriteFlags::HasModuleExportsCallableProp);
                }
              }
              self.classify_cjs_property(
                &parent_parent,
                cursor - 1,
                self.visit_path[cursor].node_id(),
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
          let member_expr = kind.as_member_expression_kind().unwrap();
          self.classify_cjs_property(&member_expr, cursor, ident_ref.node_id())
        }
      },
      _ if matches!(ty, CjsGlobalAssignmentType::ExportsAssignment)
        && self.cjs_alias_has_member_write(parent) =>
      {
        Some(CommonJsAstType::DynamicWrite)
      }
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
      Some(CommonJsAstType::DynamicWrite) => {
        self.cjs.has_unknown_writes = true;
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

  /// Match the single and combined headers from `render_namespace_markers`.
  /// Extra descriptors and spreads can replace string exports.
  fn namespace_header(&self, call: &ast::CallExpression<'_>) -> Option<CommonJsAstType> {
    let callee = call.callee.as_member_expression()?;
    let object = callee.object().as_identifier()?;
    if object.name != "Object" || !self.is_global_builtin(object) {
      return None;
    }
    let (key, desc, kind) = match (
      callee.static_property_name()?.as_str()?,
      call.arguments.as_slice(),
    ) {
      (
        "defineProperty",
        [_, ast::Argument::StaticMemberExpression(key), ast::Argument::ObjectExpression(desc)],
      ) => (key, desc, CommonJsAstType::ToStringTag),
      ("defineProperties", [_, ast::Argument::ObjectExpression(props)])
        if matches!(call.callee, Expression::StaticMemberExpression(_)) =>
      {
        let [marker, tag] = props.properties.as_slice() else { return None };
        let (marker, tag) = (marker.as_property()?, tag.as_property()?);
        if marker.key.static_name()? != "__esModule"
          || !matches!(&marker.value, Expression::ObjectExpression(desc) if is_es_module_marker(desc))
        {
          return None;
        }
        let (PropertyKey::StaticMemberExpression(key), Expression::ObjectExpression(desc)) =
          (&tag.key, &tag.value)
        else {
          return None;
        };
        (key, desc, CommonJsAstType::EsModuleFlag)
      }
      _ => return None,
    };
    (key.property.name == "toStringTag"
      && matches!(&key.object, Expression::Identifier(id) if id.name == "Symbol" && self.is_global_builtin(id))
      && match marker_value(desc)? {
        Expression::StringLiteral(value) => value.value == "Module",
        Expression::TemplateLiteral(value) => value.single_quasi().is_some_and(|s| s == "Module"),
        _ => false,
      }).then_some(kind)
  }

  /// Recognize the `__esModule` marker and property definitions on the exports object.
  fn check_object_define_property(
    &mut self,
    call: &ast::CallExpression<'_>,
  ) -> Option<CommonJsAstType> {
    let mut usage =
      is_object_define_property_es_module(&self.result.symbol_ref_db.ast_scopes, call);
    let on_exports = matches!(call.arguments.first(), Some(ast::Argument::Identifier(_)));
    let discarded = on_exports && self.call_result_is_unused(call.node_id());
    if discarded
      && matches!(usage, Some(CommonJsAstType::ExportsRead | CommonJsAstType::DynamicWrite))
      && let Some(header) = self.namespace_header(call)
    {
      self.cjs.interop.has_to_string_tag = true;
      usage = Some(header);
    }
    if matches!(usage, None | Some(CommonJsAstType::ExportsRead)) {
      self.cjs.has_unknown_writes = true;
      return usage;
    }
    let usage = usage?;
    if matches!(&usage, CommonJsAstType::ExportsPropWrite(prop) if prop == "default") {
      self.cjs.default_write_flags.insert(CjsDefaultWriteFlags::HasDefinePropertyDefault);
    } else if !on_exports && matches!(&usage, CommonJsAstType::ExportsPropWrite(_)) {
      self.cjs.default_write_flags.insert(CjsDefaultWriteFlags::HasModuleExportsCallableProp);
    }
    if discarded
      && matches!(usage, CommonJsAstType::EsModuleFlag)
      && self.is_unconditional_module_level_expr(&self.visit_path[..self.visit_path.len() - 1])
    {
      self.cjs.interop.has_unconditional_marker = true;
    }
    // Object.defineProperty returns its target. A discarded data definition
    // cannot pass the exports object to another caller.
    let data_property = match usage {
      CommonJsAstType::ExportsPropWrite(_) | CommonJsAstType::EsModuleFlag
        if on_exports && !discarded =>
      {
        // Keep the interop marker even when the returned object escapes.
        self.update_ast_usage_for_commonjs_export(Some(&usage));
        return Some(CommonJsAstType::DynamicWrite);
      }
      CommonJsAstType::ExportsPropWrite(_) => self.record_cjs_descriptor(call),
      CommonJsAstType::EsModuleFlag | CommonJsAstType::ToStringTag => true,
      _ => false,
    };
    if discarded && data_property {
      self.cjs.global_exports_ref_count -= 1;
    }
    Some(usage)
  }

  /// Classify a property access on `exports` or `module.exports`.
  fn classify_cjs_property(
    &mut self,
    member_expr: &MemberExpressionKind<'ast>,
    cursor: usize,
    object: NodeId,
  ) -> Option<CommonJsAstType> {
    let parent = self.visit_path.get(cursor - 1)?;
    let static_property_name = member_expr.static_property_name();

    if self.member_expr_write_kind(cursor).is_none() {
      // Like `this.log()`, a local `exports.log()` can invoke an installed method.
      if member_expr.object().node_id() == object && self.member_expr_is_called(cursor) {
        let access = static_property_name
          .and_then(JSStr::as_str)
          .map_or(CjsThisUsage::Unknown, CjsThisUsage::Call);
        self.record_wrapper_access(object, access);
      }
      return Some(CommonJsAstType::ExportsRead);
    }

    // A lone surrogate cannot collide with a UTF-8 export. Only a genuinely
    // dynamic key can overwrite an unrelated constant.
    let Some(static_property_name) = static_property_name else {
      return Some(CommonJsAstType::DynamicWrite);
    };
    let Some(static_property_name) = static_property_name.as_str() else {
      return Some(CommonJsAstType::ExportsPropWrite(CompactStr::from("*")));
    };
    if static_property_name == "__esModule"
      && let Some(assign) = parent.as_assignment_expression()
      && assign.operator == ast::AssignmentOperator::Assign
      && matches!(&assign.right, Expression::BooleanLiteral(value) if value.value)
    {
      return Some(CommonJsAstType::EsModuleFlag);
    }
    Some(CommonJsAstType::ExportsPropWrite(CompactStr::from(static_property_name)))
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

fn is_global_builtin_in_path(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  id: &IdentifierReference<'_>,
) -> bool {
  ast_scopes.is_unresolved(id.reference_id())
    && !visit_path.iter().any(|kind| matches!(kind, AstKind::WithStatement(_)))
}

fn is_null_or_global_undefined_in_path(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  expr: &Expression<'_>,
) -> bool {
  expr.is_null()
    || expr.is_void()
    || matches!(expr, Expression::Identifier(id) if id.name == "undefined" && is_global_builtin_in_path(ast_scopes, visit_path, id))
}

fn is_exports_ident_expr_in_path(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  expr: &Expression<'_>,
) -> bool {
  matches!(expr.without_parentheses(), Expression::Identifier(id) if id.name == "exports" && is_global_builtin_in_path(ast_scopes, visit_path, id))
}

fn is_module_exports_expr_in_path(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  expr: &Expression<'_>,
) -> bool {
  match expr.without_parentheses() {
    Expression::StaticMemberExpression(member) => {
      member.property.name == "exports"
        && matches!(&member.object, Expression::Identifier(id) if id.name == "module" && is_global_builtin_in_path(ast_scopes, visit_path, id))
    }
    Expression::ComputedMemberExpression(member) => {
      member.static_property_name().is_some_and(|name| name == "exports")
        && matches!(&member.object, Expression::Identifier(id) if id.name == "module" && is_global_builtin_in_path(ast_scopes, visit_path, id))
    }
    _ => false,
  }
}

fn is_module_exports_assign_target_in_path(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  target: &ast::AssignmentTarget<'_>,
) -> bool {
  match target {
    ast::AssignmentTarget::StaticMemberExpression(member) => {
      member.property.name == "exports"
        && matches!(&member.object, Expression::Identifier(id) if id.name == "module" && is_global_builtin_in_path(ast_scopes, visit_path, id))
    }
    ast::AssignmentTarget::ComputedMemberExpression(member) => {
      member.static_property_name().is_some_and(|name| name == "exports")
        && matches!(&member.object, Expression::Identifier(id) if id.name == "module" && is_global_builtin_in_path(ast_scopes, visit_path, id))
    }
    _ => false,
  }
}

fn is_cjs_exports_assign_target_in_path(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  target: &ast::AssignmentTarget<'_>,
) -> bool {
  match target {
    ast::AssignmentTarget::AssignmentTargetIdentifier(id) => {
      id.name == "exports" && is_global_builtin_in_path(ast_scopes, visit_path, id)
    }
    _ => is_module_exports_assign_target_in_path(ast_scopes, visit_path, target),
  }
}

fn is_cjs_binding_expr(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  expr: &Expression<'_>,
  binding: CjsValueBinding,
) -> bool {
  match binding {
    CjsValueBinding::ModuleExports => is_module_exports_expr_in_path(ast_scopes, visit_path, expr),
    CjsValueBinding::Exports => is_exports_ident_expr_in_path(ast_scopes, visit_path, expr),
    CjsValueBinding::LocalAlias(sym) => {
      matches!(expr.without_parentheses(), Expression::Identifier(id) if ast_scopes.scoping().get_reference(id.reference_id()).symbol_id() == Some(sym))
    }
    CjsValueBinding::ModuleObj => false,
  }
}

fn is_cjs_binding_prop_expr(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  expr: &Expression<'_>,
  binding: CjsValueBinding,
  prop_name: &str,
) -> bool {
  match expr.without_parentheses() {
    Expression::StaticMemberExpression(member) => {
      member.property.name == prop_name
        && is_cjs_binding_expr(ast_scopes, visit_path, &member.object, binding)
    }
    Expression::ComputedMemberExpression(member) => {
      member.static_property_name().is_some_and(|name| name == prop_name)
        && is_cjs_binding_expr(ast_scopes, visit_path, &member.object, binding)
    }
    _ => false,
  }
}

fn cjs_prop_assign_target_name(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  target: &ast::AssignmentTarget<'_>,
  binding: CjsValueBinding,
  require_same_binding: bool,
) -> Option<CompactStr> {
  let matches_obj = |obj: &Expression<'_>| {
    if require_same_binding {
      is_cjs_binding_expr(ast_scopes, visit_path, obj, binding)
    } else {
      is_module_exports_expr_in_path(ast_scopes, visit_path, obj)
        || is_exports_ident_expr_in_path(ast_scopes, visit_path, obj)
        || matches!(binding, CjsValueBinding::LocalAlias(_))
          && is_cjs_binding_expr(ast_scopes, visit_path, obj, binding)
    }
  };
  match target {
    ast::AssignmentTarget::StaticMemberExpression(member)
      if member.property.name != "__proto__" && matches_obj(&member.object) =>
    {
      Some(CompactStr::from(member.property.name.as_str()))
    }
    ast::AssignmentTarget::ComputedMemberExpression(member) if matches_obj(&member.object) => {
      member
        .static_property_name()
        .and_then(JSStr::as_str)
        .filter(|&name| name != "__proto__")
        .map(CompactStr::from)
    }
    _ => None,
  }
}

fn is_self_alias_default_write_in_path(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  binding: CjsValueBinding,
  member_idx: usize,
) -> bool {
  let Some(assign_idx) = member_idx.checked_sub(1) else {
    return false;
  };
  let AstKind::AssignmentExpression(assign) = visit_path[assign_idx] else {
    return false;
  };
  if !(assign.operator == ast::AssignmentOperator::Assign || assign.operator.is_logical())
    || assignment_target_node_id(&assign.left) != Some(visit_path[member_idx].node_id())
  {
    return false;
  }
  let mut rhs = assign.right.without_parentheses();
  // `x.default = x.default || x` and `x.default = x.default ?? x` preserve any existing
  // `default` property (already tracked on the target) or fall back to self.
  if assign.operator == ast::AssignmentOperator::Assign
    && let Expression::LogicalExpression(logical) = rhs
    && matches!(logical.operator, ast::LogicalOperator::Or | ast::LogicalOperator::Coalesce)
    && is_cjs_binding_prop_expr(ast_scopes, visit_path, &logical.left, binding, "default")
  {
    rhs = logical.right.without_parentheses();
  }
  while let Expression::AssignmentExpression(inner) = rhs
    && inner.operator == ast::AssignmentOperator::Assign
    && cjs_prop_assign_target_name(ast_scopes, visit_path, &inner.left, binding, false).is_some()
  {
    rhs = inner.right.without_parentheses();
  }
  is_cjs_binding_expr(ast_scopes, visit_path, rhs, binding)
}

fn classify_cjs_value_use_in_path(
  ast_scopes: &AstScopes,
  visit_path: &[AstKind<'_>],
  mut child: NodeId,
  end: usize,
  binding: CjsValueBinding,
  allow_local_alias: bool,
) -> CjsValueUse {
  let is_exports_value = binding.is_exports_value();
  let mut self_alias_props = SmallVec::<[CompactStr; 2]>::new();
  let mut read_prop = CjsPropRead::None;
  let finish_readonly = |props: SmallVec<[CompactStr; 2]>| {
    if props.is_empty() { CjsValueUse::ReadOnly } else { CjsValueUse::SelfAliasProps(props) }
  };

  for (idx, parent) in visit_path[..end].iter().enumerate().rev() {
    match parent {
      AstKind::ParenthesizedExpression(_) | AstKind::ChainExpression(_) => {}
      AstKind::AssignmentExpression(assign)
        if is_exports_value
          && (assign.operator == ast::AssignmentOperator::Assign
            || assign.operator.is_logical())
          && assign.right.node_id() == child =>
      {
        match &read_prop {
          CjsPropRead::None => {
            if is_cjs_exports_assign_target_in_path(ast_scopes, visit_path, &assign.left) {
              // Chained rebind (`exports = module.exports = ...`); keep walking upward.
            } else if let Some(prop) =
              cjs_prop_assign_target_name(ast_scopes, visit_path, &assign.left, binding, false)
            {
              self_alias_props.push(prop);
            } else {
              break;
            }
          }
          CjsPropRead::Static(prop)
            if assign.operator == ast::AssignmentOperator::Assign
              && cjs_prop_assign_target_name(
                ast_scopes,
                visit_path,
                &assign.left,
                binding,
                true,
              )
              .as_ref()
                == Some(prop) =>
          {
            // Self-preserving write-back (e.g. `module.exports.default = module.exports.default || module.exports`).
          }
          _ => break,
        }
      }
      AstKind::VariableDeclarator(decl)
        if allow_local_alias
          && is_exports_value
          && matches!(read_prop, CjsPropRead::None)
          && decl.init.as_ref().is_some_and(|init| init.node_id() == child)
          && let ast::BindingPattern::BindingIdentifier(id) = &decl.id
          && !visit_path[..idx].iter().any(|kind| matches!(kind, AstKind::WithStatement(_))) =>
      {
        let symbol_id = id.symbol_id();
        let scoping = ast_scopes.scoping();
        if scoping.symbol_redeclarations(symbol_id).is_empty()
          && !scoping.get_resolved_references(symbol_id).any(oxc::semantic::Reference::is_write)
        {
          return CjsValueUse::LocalAlias(symbol_id, self_alias_props);
        }
        break;
      }
      AstKind::UnaryExpression(unary)
        if matches!(
          unary.operator,
          ast::UnaryOperator::Typeof | ast::UnaryOperator::LogicalNot | ast::UnaryOperator::Void
        ) =>
      {
        return finish_readonly(self_alias_props);
      }
      AstKind::BinaryExpression(binary)
        if matches!(
          binary.operator,
          ast::BinaryOperator::StrictEquality | ast::BinaryOperator::StrictInequality
        ) || (binary.operator == ast::BinaryOperator::In && binary.right.node_id() == child) =>
      {
        return finish_readonly(self_alias_props);
      }
      AstKind::BinaryExpression(binary)
        if matches!(
          binary.operator,
          ast::BinaryOperator::Equality | ast::BinaryOperator::Inequality
        ) && (is_null_or_global_undefined_in_path(ast_scopes, visit_path, &binary.left)
          || is_null_or_global_undefined_in_path(ast_scopes, visit_path, &binary.right)) =>
      {
        return finish_readonly(self_alias_props);
      }
      AstKind::IfStatement(stmt) => {
        if stmt.test.node_id() == child {
          return finish_readonly(self_alias_props);
        }
        break;
      }
      AstKind::WhileStatement(stmt) => {
        if stmt.test.node_id() == child {
          return finish_readonly(self_alias_props);
        }
        break;
      }
      AstKind::DoWhileStatement(stmt) => {
        if stmt.test.node_id() == child {
          return finish_readonly(self_alias_props);
        }
        break;
      }
      AstKind::ForStatement(stmt) => {
        if stmt.test.as_ref().is_some_and(|test| test.node_id() == child)
          || stmt
            .init
            .as_ref()
            .and_then(ast::ForStatementInit::as_expression)
            .is_some_and(|init| init.node_id() == child)
          || stmt.update.as_ref().is_some_and(|update| update.node_id() == child)
        {
          return finish_readonly(self_alias_props);
        }
        break;
      }
      AstKind::ConditionalExpression(expr) => {
        if expr.test.node_id() == child {
          return finish_readonly(self_alias_props);
        }
      }
      AstKind::LogicalExpression(expr) => {
        // `v && rhs` only tests `v` for truthiness when `v` is an object; if `v` is falsy it
        // is already a primitive that cannot carry own properties or be mutated.
        if expr.operator == ast::LogicalOperator::And && expr.left.node_id() == child {
          return finish_readonly(self_alias_props);
        }
      }
      AstKind::SequenceExpression(seq) => {
        if seq.expressions.last().is_some_and(|last| last.node_id() != child) {
          return finish_readonly(self_alias_props);
        }
      }
      AstKind::ExpressionStatement(_) => return finish_readonly(self_alias_props),
      kind if kind.is_member_expression_kind() => {
        let member = kind.as_member_expression_kind().unwrap();
        if member.object().node_id() != child
          || member_expr_is_called_in_path(visit_path, idx)
          || member_expr_write_kind_in_path(visit_path, idx).is_some()
        {
          break;
        }
        if is_exports_value && matches!(read_prop, CjsPropRead::None) && self_alias_props.is_empty()
        {
          read_prop = match member.static_property_name().and_then(JSStr::as_str) {
            Some(name) if name != "__proto__" => CjsPropRead::Static(CompactStr::from(name)),
            _ => CjsPropRead::Dynamic,
          };
        }
      }
      _ => break,
    }
    child = parent.node_id();
  }

  match read_prop {
    CjsPropRead::Static(prop) => CjsValueUse::EscapingPropRead(prop),
    CjsPropRead::None | CjsPropRead::Dynamic => CjsValueUse::Opaque,
  }
}

struct CjsAliasRefAnalyzer<'a, 'ast> {
  ast_scopes: &'a AstScopes,
  alias_symbols: &'a FxHashSet<SymbolId>,
  visit_path: Vec<AstKind<'ast>>,
  interop_usage: EcmaModuleAstUsage,
  self_aliased_props: FxHashSet<CompactStr>,
  escaping_prop_reads: FxHashSet<CompactStr>,
  has_callable_prop_or_delete: bool,
}

impl<'ast> VisitJs<'ast> for CjsAliasRefAnalyzer<'_, 'ast> {
  fn enter_node(&mut self, kind: AstKind<'ast>) {
    self.visit_path.push(kind);
  }

  fn leave_node(&mut self, _kind: AstKind<'ast>) {
    self.visit_path.pop();
  }

  fn visit_with_statement(&mut self, _it: &ast::WithStatement<'ast>) {
    self.interop_usage |= OPAQUE_CJS_INTEROP;
  }

  fn visit_identifier_reference(&mut self, ident: &IdentifierReference<'ast>) {
    if self.interop_usage.contains(OPAQUE_CJS_INTEROP) {
      return;
    }
    let Some(symbol_id) = self.ast_scopes.scoping().get_reference(ident.reference_id()).symbol_id()
    else {
      return;
    };
    if !self.alias_symbols.contains(&symbol_id) {
      return;
    }
    let end = self.visit_path.len();
    let binding = CjsValueBinding::LocalAlias(symbol_id);
    if end >= 1
      && let Some(member) = self.visit_path[end - 1].as_member_expression_kind()
      && member.object().node_id() == ident.node_id()
      && let Some(write_kind) = member_expr_write_kind_in_path(&self.visit_path, end - 1)
    {
      match member.static_property_name().and_then(JSStr::as_str) {
        Some(name) if name != "__proto__" => match write_kind {
          MemberExprWriteKind::Assign => {
            if name == "__esModule" {
              self.interop_usage |= EcmaModuleAstUsage::MayHaveCjsEsModule;
            } else if name == "default"
              && !is_self_alias_default_write_in_path(
                self.ast_scopes,
                &self.visit_path,
                binding,
                end - 1,
              )
            {
              self.interop_usage |= EcmaModuleAstUsage::MayHaveCjsDefault;
            }
            let is_safe_assign = if end >= 2
              && let AstKind::AssignmentExpression(assign) = self.visit_path[end - 2]
            {
              assign.operator == ast::AssignmentOperator::Assign
                && assignment_target_node_id(&assign.left)
                  == Some(self.visit_path[end - 1].node_id())
                && (assign.right.is_literal()
                  || is_cjs_binding_expr(self.ast_scopes, &self.visit_path, &assign.right, binding)
                  || is_module_exports_expr_in_path(
                    self.ast_scopes,
                    &self.visit_path,
                    &assign.right,
                  ))
            } else {
              false
            };
            if !is_safe_assign {
              self.has_callable_prop_or_delete = true;
            }
          }
          MemberExprWriteKind::Delete => {
            self.has_callable_prop_or_delete = true;
            if matches!(name, "__esModule" | "default") {
              self.interop_usage |= OPAQUE_CJS_INTEROP;
            }
          }
        },
        _ => {
          self.interop_usage |= OPAQUE_CJS_INTEROP;
          self.has_callable_prop_or_delete = true;
        }
      }
      return;
    }
    match classify_cjs_value_use_in_path(
      self.ast_scopes,
      &self.visit_path,
      ident.node_id(),
      end,
      binding,
      false,
    ) {
      CjsValueUse::ReadOnly => {}
      CjsValueUse::SelfAliasProps(props) => {
        self.self_aliased_props.extend(props);
      }
      CjsValueUse::EscapingPropRead(prop) => {
        self.escaping_prop_reads.insert(prop);
      }
      CjsValueUse::LocalAlias(..) | CjsValueUse::Opaque => {
        self.interop_usage |= OPAQUE_CJS_INTEROP;
      }
    }
  }
}

#[derive(Debug, Clone, Copy)]
pub enum CjsGlobalAssignmentType {
  ModuleExportsAssignment,
  ExportsAssignment,
}

/// Namespace markers use a single data property.
fn marker_value<'a, 'ast>(desc: &'a ast::ObjectExpression<'ast>) -> Option<&'a Expression<'ast>> {
  let [ast::ObjectPropertyKind::ObjectProperty(prop)] = desc.properties.as_slice() else {
    return None;
  };
  prop.key.static_name().is_some_and(|name| name == "value").then_some(&prop.value)
}

/// Rolldown minifies the marker's `true` to `!0`. Match only these constant forms.
fn is_es_module_marker(desc: &ast::ObjectExpression<'_>) -> bool {
  match marker_value(desc) {
    Some(Expression::BooleanLiteral(value)) => value.value,
    Some(Expression::UnaryExpression(expr)) => {
      expr.operator == ast::UnaryOperator::LogicalNot && expr.argument.is_number_0()
    }
    _ => false,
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
    return Some(CommonJsAstType::DynamicWrite);
  };
  if string_lit.value != "__esModule" {
    let Some(name) = string_lit.value.as_str() else {
      return Some(CommonJsAstType::ExportsPropWrite("*".into()));
    };
    return Some(CommonJsAstType::ExportsPropWrite(name.into()));
  }
  let third = call_expr.arguments.get(2)?;
  if let ast::Argument::ObjectExpression(desc) = third
    && is_es_module_marker(desc)
  {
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
