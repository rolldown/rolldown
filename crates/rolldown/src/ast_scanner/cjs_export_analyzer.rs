use oxc::ast::{
  AstKind, MemberExpressionKind,
  ast::{self, AssignmentExpression, Expression, IdentifierReference, PropertyKey},
};
use oxc::ast_visit::VisitJs;
use oxc::semantic::{NodeId, ReferenceId, Scoping, SymbolId};
use oxc::span::Span;
use oxc_str::{CompactStr, JSStr};
use rolldown_common::{
  AstScopes, EcmaModuleAstUsage, StmtInfoIdx, StmtInfos, SymbolRef, SymbolRefFlags,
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

/// `__toESM` needs both an enabled marker and an own default property.
#[derive(Default)]
pub(super) struct CjsDefaultInterop {
  pub(super) has_unconditional_marker: bool,
  /// The scanner recognized a namespace header containing `Symbol.toStringTag`.
  has_to_string_tag: bool,
  pub(super) default_export: Option<SymbolRef>,
}

#[derive(Clone, Copy)]
enum CjsAliasOrigin {
  CjsExports,
  ImportSymbol(SymbolRef),
  MemberExpr(NodeId),
}

#[derive(Clone, Copy)]
enum CjsObjectUseKind<'ast> {
  Read,
  StaticCall(&'ast str),
  ComputedCall,
  DefaultMemberCall,
  Write,
  ObjectDestructure,
  Alias { target: SymbolId, also_escapes: bool },
  Escape,
}

bitflags::bitflags! {
  #[derive(Clone, Copy, Default)]
  struct CjsAliasUseFlags: u8 {
    const WRITE = 1 << 0;
    const COMPUTED_CALL = 1 << 1;
    const ESCAPE = 1 << 2;
    const OBJECT_DESTRUCTURE = 1 << 3;
    const DEFAULT_MEMBER_CALL = 1 << 4;
  }
}

#[derive(Default)]
struct CjsAliasState<'ast> {
  /// Pending read references of local bindings aliasing a CJS object expression.
  ref_to_symbol: FxHashMap<ReferenceId, SymbolId>,
  /// Direct uses classified for each tracked local alias symbol.
  uses: FxHashMap<SymbolId, CjsAliasUseFlags>,
  /// Static method calls `alias.foo()` on tracked local aliases.
  static_calls: FxHashMap<SymbolId, Vec<(StmtInfoIdx, NodeId, &'ast str)>>,
  /// Chained alias edges `source_alias -> target_alias` (e.g. `const b = a`).
  edges: FxHashMap<SymbolId, Vec<SymbolId>>,
  /// Origins bound to local aliases (`const alias = <origin>` or `alias = <origin>`).
  origins: Vec<(CjsAliasOrigin, SymbolId)>,
  /// Tracked alias symbols already registered in `ref_to_symbol`.
  tracked: FxHashSet<SymbolId>,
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
  /// The wrapper uses the object as a receiver or lets it escape.
  has_wrapper_receiver: bool,
  pub(super) interop: CjsDefaultInterop,
  /// Lazily allocated state for tracking local aliases of `exports` or imported CJS objects.
  aliases: Option<Box<CjsAliasState<'ast>>>,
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
      has_wrapper_receiver: false,
      interop: CjsDefaultInterop::default(),
      aliases: None,
    }
  }

  #[inline]
  pub(super) fn has_pending_alias_refs(&self) -> bool {
    self.aliases.as_ref().is_some_and(|aliases| !aliases.ref_to_symbol.is_empty())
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
    self.record_wrapper_access_at(self.current_stmt_idx, id, access);
  }

  fn record_wrapper_access_at(
    &mut self,
    stmt_idx: StmtInfoIdx,
    id: NodeId,
    access: CjsThisUsage<'ast>,
  ) {
    // A helper lookup such as `this.__awaiter` still needs the property,
    // but doesn't call any exported function with the object as its receiver.
    self.cjs.has_wrapper_receiver |= !matches!(access, CjsThisUsage::Read(_));
    self.cjs.function_exports.push((None, stmt_idx, CjsFunction::Wrapper(id)));
    self.cjs.this_usage.entry(id).or_default().push(access);
  }

  /// Attach descriptor dependencies to the statement that installs them. A getter
  /// called by `this.cfg` can itself read other exports through `this`.
  /// Returns true for a data descriptor. Accessors can receive the exports object
  /// even when a named import only reads the property.
  fn record_cjs_descriptor(&mut self, call: &ast::CallExpression<'_>) -> bool {
    let Some(ast::Argument::ObjectExpression(descriptor)) = call.arguments.get(2) else {
      self.cjs.function_exports.push((None, self.current_stmt_idx, CjsFunction::Unknown));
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
        self.cjs.function_exports.push((None, self.current_stmt_idx, CjsFunction::Unknown));
        return false;
      };
      // A descriptor can also replace an existing method with a data property.
      if key == "value" {
        has_value = true;
        if prop.as_property().is_some_and(|p| self.is_non_callable_cjs_value(&p.value)) {
          continue;
        }
      } else if key == "get" || key == "set" {
        has_accessor = true;
      } else {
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

  fn classify_cjs_object_use(
    &self,
    idx: usize,
    node: NodeId,
    write: bool,
  ) -> CjsObjectUseKind<'ast> {
    let mut parent_idx = idx;
    let mut child = node;
    while let Some(AstKind::ParenthesizedExpression(_) | AstKind::ChainExpression(_)) =
      self.visit_path[..parent_idx].last()
    {
      parent_idx -= 1;
      child = self.visit_path[parent_idx].node_id();
    }
    let Some(&parent) = self.visit_path[..parent_idx].last() else {
      return CjsObjectUseKind::Read;
    };
    if let Some(member) = parent.as_member_expression_kind()
      && member.object().node_id() == child
    {
      let member_idx = parent_idx - 1;
      if write || self.member_expr_write_kind(member_idx).is_some() {
        return CjsObjectUseKind::Write;
      }
      if self.member_expr_is_called(member_idx) {
        return match member.static_property_name().and_then(JSStr::as_str) {
          Some(name) => CjsObjectUseKind::StaticCall(name),
          None => CjsObjectUseKind::ComputedCall,
        };
      }
      // For a namespace alias (`const alias = barrel.lib` where `barrel.lib` is `export * as lib`),
      // `alias.default.hook()` invokes a method with `alias.default` as its receiver.
      if member.static_property_name().is_some_and(|name| name == "default")
        && let Some(grandparent) = self.visit_path[..member_idx].last()
        && let Some(outer_member) = grandparent.as_member_expression_kind()
        && outer_member.object().node_id() == parent.node_id()
        && self.member_expr_is_called(member_idx - 1)
      {
        return CjsObjectUseKind::DefaultMemberCall;
      }
      return CjsObjectUseKind::Read;
    }
    match parent {
      AstKind::CallExpression(call) => {
        if call.callee.node_id() == child {
          return CjsObjectUseKind::Read;
        }
        if let Some(callee) = call.callee.as_member_expression()
          && let Expression::Identifier(id) = callee.object()
          && let Some(name) = callee.static_property_name().and_then(JSStr::as_str)
        {
          let is_first_arg = call.arguments.first().is_some_and(|arg| arg.node_id() == child);
          if is_first_arg
            && matches!(id.name.as_str(), "Object" | "Reflect")
            && matches!(
              name,
              "assign"
                | "defineProperty"
                | "defineProperties"
                | "setPrototypeOf"
                | "set"
                | "deleteProperty"
            )
          {
            return CjsObjectUseKind::Write;
          }
          if id.name == "Object"
            && self.is_global_builtin(id)
            && ((!is_first_arg && name == "assign")
              || matches!(
                name,
                "keys"
                  | "values"
                  | "entries"
                  | "getOwnPropertyNames"
                  | "getOwnPropertySymbols"
                  | "getOwnPropertyDescriptor"
                  | "getOwnPropertyDescriptors"
                  | "getPrototypeOf"
                  | "hasOwn"
              ))
          {
            return CjsObjectUseKind::Read;
          }
        }
        CjsObjectUseKind::Escape
      }
      AstKind::VariableDeclarator(decl)
        if decl.init.as_ref().is_some_and(|init| init.node_id() == child) =>
      {
        match &decl.id {
          ast::BindingPattern::BindingIdentifier(id) => {
            CjsObjectUseKind::Alias { target: id.symbol_id(), also_escapes: false }
          }
          ast::BindingPattern::ObjectPattern(_) => CjsObjectUseKind::ObjectDestructure,
          _ => CjsObjectUseKind::Escape,
        }
      }
      AstKind::AssignmentExpression(assign)
        if assign.operator == ast::AssignmentOperator::Assign
          && assign.right.node_id() == child =>
      {
        if let ast::AssignmentTarget::AssignmentTargetIdentifier(id) = &assign.left
          && let Some(target) = self.resolve_symbol_from_reference(id)
        {
          let also_escapes = !self.expr_result_is_unused(parent_idx - 1, parent.node_id());
          CjsObjectUseKind::Alias { target, also_escapes }
        } else {
          CjsObjectUseKind::Escape
        }
      }
      AstKind::UnaryExpression(_)
      | AstKind::BinaryExpression(_)
      | AstKind::ExpressionStatement(_) => CjsObjectUseKind::Read,
      AstKind::IfStatement(stmt) if stmt.test.node_id() == child => CjsObjectUseKind::Read,
      AstKind::WhileStatement(stmt) if stmt.test.node_id() == child => CjsObjectUseKind::Read,
      AstKind::DoWhileStatement(stmt) if stmt.test.node_id() == child => CjsObjectUseKind::Read,
      AstKind::ConditionalExpression(expr) if expr.test.node_id() == child => {
        CjsObjectUseKind::Read
      }
      AstKind::LogicalExpression(expr)
        if expr.operator == ast::LogicalOperator::And && expr.left.node_id() == child =>
      {
        CjsObjectUseKind::Read
      }
      AstKind::SequenceExpression(seq)
        if seq.expressions.last().is_some_and(|last| last.node_id() != child) =>
      {
        CjsObjectUseKind::Read
      }
      AstKind::ForStatement(stmt)
        if stmt.test.as_ref().is_some_and(|test| test.node_id() == child)
          || stmt
            .init
            .as_ref()
            .and_then(ast::ForStatementInit::as_expression)
            .is_some_and(|init| init.node_id() == child)
          || stmt.update.as_ref().is_some_and(|update| update.node_id() == child) =>
      {
        CjsObjectUseKind::Read
      }
      _ => CjsObjectUseKind::Escape,
    }
  }

  fn register_cjs_alias_symbol(&mut self, target: SymbolId) {
    let aliases = self.cjs.aliases.get_or_insert_default();
    if !aliases.tracked.insert(target) {
      return;
    }
    let scoping = self.result.symbol_ref_db.scoping();
    for &ref_id in scoping.get_resolved_reference_ids(target) {
      if scoping.get_reference(ref_id).is_read() {
        aliases.ref_to_symbol.insert(ref_id, target);
      }
    }
  }

  fn track_cjs_alias(&mut self, origin: CjsAliasOrigin, target: SymbolId) {
    self.cjs.aliases.get_or_insert_default().origins.push((origin, target));
    self.register_cjs_alias_symbol(target);
  }

  fn classify_and_record_alias_ref(
    &mut self,
    symbol: SymbolId,
    ident: &IdentifierReference<'ast>,
    stmt_idx: StmtInfoIdx,
  ) {
    let write = self.is_member_write_target(ident);
    let kind = self.classify_cjs_object_use(self.visit_path.len(), ident.node_id(), write);
    let aliases = self.cjs.aliases.get_or_insert_default();
    match kind {
      CjsObjectUseKind::Read => {}
      CjsObjectUseKind::StaticCall(name) => {
        aliases.static_calls.entry(symbol).or_default().push((stmt_idx, ident.node_id(), name));
      }
      CjsObjectUseKind::ComputedCall => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::COMPUTED_CALL;
      }
      CjsObjectUseKind::DefaultMemberCall => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::DEFAULT_MEMBER_CALL;
      }
      CjsObjectUseKind::Write => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::WRITE;
      }
      CjsObjectUseKind::ObjectDestructure => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::OBJECT_DESTRUCTURE;
      }
      CjsObjectUseKind::Alias { target, also_escapes } => {
        if also_escapes {
          *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::ESCAPE;
        }
        aliases.edges.entry(symbol).or_default().push(target);
        self.register_cjs_alias_symbol(target);
      }
      CjsObjectUseKind::Escape => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::ESCAPE;
      }
    }
  }

  pub(super) fn record_cjs_alias_reference(&mut self, ident: &IdentifierReference<'ast>) {
    let Some(symbol) = self
      .cjs
      .aliases
      .as_mut()
      .and_then(|aliases| aliases.ref_to_symbol.remove(&ident.reference_id()))
    else {
      return;
    };
    self.classify_and_record_alias_ref(symbol, ident, self.current_stmt_idx);
  }

  fn direct_cjs_object_flag(
    &mut self,
    origin: CjsAliasOrigin,
    idx: usize,
    node: NodeId,
    write: bool,
  ) -> Option<SymbolRefFlags> {
    match self.classify_cjs_object_use(idx, node, write) {
      CjsObjectUseKind::Read => None,
      CjsObjectUseKind::StaticCall(_)
      | CjsObjectUseKind::ComputedCall
      | CjsObjectUseKind::DefaultMemberCall => Some(SymbolRefFlags::HasComputedMemberCall),
      CjsObjectUseKind::Write => Some(SymbolRefFlags::HasComputedMemberWrite),
      CjsObjectUseKind::ObjectDestructure | CjsObjectUseKind::Escape => {
        Some(SymbolRefFlags::CjsObjectEscapes)
      }
      CjsObjectUseKind::Alias { target, also_escapes } => {
        self.track_cjs_alias(origin, target);
        also_escapes.then_some(SymbolRefFlags::CjsObjectEscapes)
      }
    }
  }

  pub(super) fn record_cjs_object_use(
    &mut self,
    symbol: SymbolRef,
    idx: usize,
    node: NodeId,
    write: bool,
  ) {
    if let Some(flag) =
      self.direct_cjs_object_flag(CjsAliasOrigin::ImportSymbol(symbol), idx, node, write)
    {
      symbol.flags_mut(&mut self.result.symbol_ref_db).insert(flag);
    }
  }

  pub(super) fn record_member_cjs_object_use(&mut self, idx: usize, node: NodeId, write: bool) {
    if let Some(flag) =
      self.direct_cjs_object_flag(CjsAliasOrigin::MemberExpr(node), idx, node, write)
    {
      *self
        .result
        .stmt_infos
        .cjs_receiver_refs
        .get_or_insert_default()
        .member_uses
        .entry(node)
        .or_insert(SymbolRefFlags::empty()) |= flag;
    }
  }

  pub(super) fn finish_cjs_aliases(&mut self, program: &ast::Program<'ast>, is_commonjs: bool) {
    if self.cjs.aliases.is_none() {
      return;
    }

    // References to an alias can appear before its initializer (e.g. inside a hoisted function).
    // Classify any remaining references with a targeted walk over the program.
    while self.cjs.has_pending_alias_refs() {
      let pending = std::mem::take(&mut self.cjs.aliases.as_mut().unwrap().ref_to_symbol);
      let mut visitor =
        CjsAliasRefVisitor { scanner: self, pending, stmt_idx: StmtInfos::NAMESPACE_STMT_IDX };
      visitor.visit_program(program);
      for (ref_id, symbol) in visitor.pending {
        let flag = if visitor
          .scanner
          .result
          .symbol_ref_db
          .scoping()
          .get_reference(ref_id)
          .flags()
          .is_member_write_target()
        {
          CjsAliasUseFlags::WRITE
        } else {
          CjsAliasUseFlags::ESCAPE
        };
        *visitor.scanner.cjs.aliases.as_mut().unwrap().uses.entry(symbol).or_default() |= flag;
      }
    }

    let Some(aliases) = self.cjs.aliases.take() else { return };
    let mut visited = FxHashSet::default();
    let mut stack = SmallVec::<[SymbolId; 4]>::new();
    let mut static_calls = Vec::new();
    for (origin, root) in aliases.origins {
      if matches!(origin, CjsAliasOrigin::CjsExports) && !is_commonjs {
        continue;
      }
      visited.clear();
      stack.clear();
      static_calls.clear();
      stack.push(root);
      let mut use_flags = CjsAliasUseFlags::empty();
      let mut has_static_calls = false;
      while let Some(sym) = stack.pop() {
        if !visited.insert(sym) {
          continue;
        }
        if let Some(&usage) = aliases.uses.get(&sym) {
          use_flags |= usage;
        }
        if let Some(calls) = aliases.static_calls.get(&sym) {
          has_static_calls = true;
          if matches!(origin, CjsAliasOrigin::CjsExports) {
            static_calls.extend_from_slice(calls);
          }
        }
        if self.result.named_exports.values().any(|export| export.referenced.symbol == sym) {
          use_flags |= CjsAliasUseFlags::ESCAPE;
        }
        if let Some(next) = aliases.edges.get(&sym) {
          stack.extend_from_slice(next);
        }
      }
      match origin {
        CjsAliasOrigin::CjsExports => {
          if use_flags.intersects(
            CjsAliasUseFlags::WRITE | CjsAliasUseFlags::COMPUTED_CALL | CjsAliasUseFlags::ESCAPE,
          ) {
            self.cjs.has_unknown_writes = true;
            self.result.ast_usage.remove(EcmaModuleAstUsage::AllStaticExportPropertyAccess);
          }
          for &(stmt_idx, node_id, name) in &static_calls {
            self.record_wrapper_access_at(stmt_idx, node_id, CjsThisUsage::Call(name));
          }
        }
        CjsAliasOrigin::ImportSymbol(symbol) => {
          let mut flags = to_importer_cjs_flags(use_flags, has_static_calls);
          // An alias of a deferred namespace rejects writes. Its `ns.default` can
          // still refer to the mutable exports object.
          if self.result.import_records[self.result.named_imports[&symbol].record_idx]
            .is_defer_phase()
            && flags.contains(SymbolRefFlags::HasComputedMemberWrite)
          {
            flags.remove(SymbolRefFlags::HasComputedMemberWrite);
            flags.insert(SymbolRefFlags::CjsObjectEscapes);
          }
          if !flags.is_empty() {
            symbol.flags_mut(&mut self.result.symbol_ref_db).insert(flags);
          }
        }
        CjsAliasOrigin::MemberExpr(node_id) => {
          let flags = to_importer_cjs_flags(use_flags, has_static_calls);
          if !flags.is_empty() {
            *self
              .result
              .stmt_infos
              .cjs_receiver_refs
              .get_or_insert_default()
              .member_uses
              .entry(node_id)
              .or_insert(SymbolRefFlags::empty()) |= flags;
          }
        }
      }
    }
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
    let mut calls = Vec::new();
    let mut writes = Vec::new();
    let mut deferred_unknown_writes = false;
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
      let defer = only_static_writes && !matches!(target, CjsFunction::Wrapper(_));
      let mut keep_all = false;
      for &access in accesses {
        let name = match access {
          CjsThisUsage::DynamicRead => {
            keep_all = true;
            continue;
          }
          CjsThisUsage::Unknown => {
            if defer {
              deferred_unknown_writes = true;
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
          CjsThisUsage::Read(name) | CjsThisUsage::Write(name) => name,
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
    self.record_cjs_default_interop(only_static_writes && !deferred_unknown_writes);
  }

  // __toESM needs both a truthy marker and an own default (#10360).
  // See internal-docs/linking/commonjs-import-calls/implementation.md.
  fn record_cjs_default_interop(&mut self, only_static_writes: bool) {
    if !self.result.commonjs_exports.contains_key("default") {
      return;
    }
    // A logical assignment can enable the marker without a plain `= true`.
    // A helper declared before the marker can clear it after initialization.
    let marker_written = self.cjs.named_exports_usage["__esModule"].write != 0;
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
          match parent_parent_kind {
            parent_parent_kind if parent_parent_kind.is_member_expression_kind() => {
              let parent_parent = parent_parent_kind.as_member_expression_kind().unwrap();
              let parent = self.visit_path.get(cursor - 2)?;
              // `module.exports.hook = fn` can replace `exports.hook`.
              // This form has no facade symbol to carry receiver dependencies.
              if let AstKind::AssignmentExpression(assign) = parent
                && parent_parent.is_assigned_to_in_parent(parent)
                && !self.is_non_callable_cjs_value(&assign.right)
              {
                self.cjs.has_unknown_writes = true;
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
            _ => {
              if let CjsObjectUseKind::Alias { target, also_escapes } =
                self.classify_cjs_object_use(cursor, parent.node_id(), false)
              {
                self.track_cjs_alias(CjsAliasOrigin::CjsExports, target);
                return also_escapes.then_some(CommonJsAstType::DynamicWrite);
              }
              if let AstKind::AssignmentExpression(assignment_expr) = parent_parent_kind {
                self.check_assignment_is_cjs_reexport(assignment_expr)
              } else {
                None
              }
            }
          }
        }
        CjsGlobalAssignmentType::ExportsAssignment => {
          let member_expr = kind.as_member_expression_kind().unwrap();
          self.classify_cjs_property(&member_expr, cursor, ident_ref.node_id())
        }
      },
      AstKind::CallExpression(call_expr)
        if call_expr.arguments.first().is_some_and(|arg| arg.node_id() == ident_ref.node_id()) =>
      {
        // one scenario:
        // 1. Object.defineProperty(exports, "__esModule", { value: true });
        self.check_object_define_property(call_expr)
      }
      _ if matches!(ty, CjsGlobalAssignmentType::ExportsAssignment) => {
        if let CjsObjectUseKind::Alias { target, also_escapes } =
          self.classify_cjs_object_use(self.visit_path.len(), ident_ref.node_id(), false)
        {
          self.track_cjs_alias(CjsAliasOrigin::CjsExports, target);
          also_escapes.then_some(CommonJsAstType::DynamicWrite)
        } else {
          None
        }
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

struct CjsAliasRefVisitor<'a, 'me, 'ast> {
  scanner: &'a mut AstScanner<'me, 'ast>,
  pending: FxHashMap<ReferenceId, SymbolId>,
  stmt_idx: StmtInfoIdx,
}

impl<'me, 'ast: 'me> VisitJs<'ast> for CjsAliasRefVisitor<'_, 'me, 'ast> {
  fn enter_node(&mut self, kind: AstKind<'ast>) {
    self.scanner.visit_path.push(kind);
  }

  fn leave_node(&mut self, _: AstKind<'ast>) {
    self.scanner.visit_path.pop();
  }

  fn visit_program(&mut self, program: &ast::Program<'ast>) {
    for stmt in &program.body {
      for source in StmtInfoSource::iter(stmt) {
        if self.pending.is_empty() {
          return;
        }
        self.stmt_idx = StmtInfoIdx::new(self.stmt_idx.index() + 1);
        source.visit(self);
      }
    }
  }

  fn visit_identifier_reference(&mut self, ident: &IdentifierReference<'ast>) {
    if let Some(symbol) = self.pending.remove(&ident.reference_id()) {
      self.scanner.classify_and_record_alias_ref(symbol, ident, self.stmt_idx);
    }
  }
}

#[derive(Debug, Clone, Copy)]
pub enum CjsGlobalAssignmentType {
  ModuleExportsAssignment,
  ExportsAssignment,
}

fn to_importer_cjs_flags(use_flags: CjsAliasUseFlags, has_static_calls: bool) -> SymbolRefFlags {
  let mut flags = SymbolRefFlags::empty();
  if use_flags.contains(CjsAliasUseFlags::WRITE) {
    flags.insert(SymbolRefFlags::HasComputedMemberWrite);
  }
  if has_static_calls
    || use_flags.intersects(CjsAliasUseFlags::COMPUTED_CALL | CjsAliasUseFlags::DEFAULT_MEMBER_CALL)
  {
    flags.insert(SymbolRefFlags::HasComputedMemberCall);
  }
  if use_flags.intersects(CjsAliasUseFlags::ESCAPE | CjsAliasUseFlags::OBJECT_DESTRUCTURE) {
    flags.insert(SymbolRefFlags::CjsObjectEscapes);
  }
  flags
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
