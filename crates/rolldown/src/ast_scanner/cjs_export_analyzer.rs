use oxc::ast::{
  AstKind, MemberExpressionKind,
  ast::{self, AssignmentExpression, Expression, IdentifierReference, PropertyKey},
};
use oxc::ast_visit::VisitJs;
use oxc::semantic::{NodeId, Scoping, SymbolId};
use oxc::span::Span;
use oxc_str::{CompactStr, JSStr};
use rolldown_common::{
  AstScopes, EcmaModuleAstUsage, MemberExprCjsUse, StmtInfoIdx, SymbolOrMemberExprRef, SymbolRef,
  SymbolRefFlags,
};
use rolldown_ecmascript_utils::ExpressionExt;
use rustc_hash::{FxHashMap, FxHashSet};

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
pub(super) enum CjsAliasTarget {
  Symbol(SymbolRef),
  MemberExpr(StmtInfoIdx, usize),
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
  /// Local aliases of CJS imports or member chains that may be mutated later in the module.
  alias_targets: Vec<(SymbolId, CjsAliasTarget)>,
  /// Local bindings mutated by `Object.assign(alias, ...)` or a chained member write.
  mutated_aliases: FxHashSet<SymbolId>,
  /// Chained local aliases `(to, from)` from `const to = from`.
  alias_edges: Vec<(SymbolId, SymbolId)>,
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
      has_wrapper_receiver: false,
      alias_targets: Vec::new(),
      mutated_aliases: FxHashSet::default(),
      alias_edges: Vec::new(),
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

  /// Unwrap transparent `ParenthesizedExpression` ancestors starting below `visit_path[..idx]`.
  fn unwrap_parenthesized_parent(
    &self,
    mut idx: usize,
    mut node: NodeId,
  ) -> (usize, Option<AstKind<'ast>>, NodeId) {
    while let Some(next_idx) = idx.checked_sub(1) {
      let kind = self.visit_path[next_idx];
      if matches!(kind, AstKind::ParenthesizedExpression(_)) {
        node = kind.node_id();
        idx = next_idx;
        continue;
      }
      return (next_idx, Some(kind), node);
    }
    (0, None, node)
  }

  pub(super) fn classify_cjs_object_use(
    &self,
    idx: usize,
    node: NodeId,
    write: bool,
    allow_alias_write: bool,
  ) -> (MemberExprCjsUse, Option<SymbolId>) {
    let (parent_idx, parent, current_node) = self.unwrap_parenthesized_parent(idx, node);
    let alias_write =
      allow_alias_write && parent.is_some_and(|kind| self.cjs_alias_has_member_write(&kind));
    if write || alias_write {
      return (MemberExprCjsUse::ComputedWrite, None);
    }
    let Some(parent) = parent else {
      return (MemberExprCjsUse::None, None);
    };
    if let AstKind::ComputedMemberExpression(expr) = parent
      && expr.object.node_id() == current_node
    {
      if self.member_expr_write_kind(parent_idx).is_some() {
        return (MemberExprCjsUse::ComputedWrite, None);
      }
      if self.member_expr_is_called(parent_idx) {
        return (MemberExprCjsUse::ComputedCall, None);
      }
      if self.visit_path[..parent_idx].last().is_some_and(|gp| self.cjs_alias_has_member_write(gp))
      {
        return (MemberExprCjsUse::ComputedWrite, None);
      }
      return (MemberExprCjsUse::None, None);
    }
    if let AstKind::CallExpression(call) = parent {
      if call.callee.node_id() == current_node {
        return (MemberExprCjsUse::None, None);
      }
      if is_mutating_object_call(parent, current_node) {
        return (MemberExprCjsUse::ComputedWrite, None);
      }
    }
    if !cjs_value_escapes(parent, current_node) {
      return (MemberExprCjsUse::None, None);
    }
    let alias_sym = allow_alias_write
      .then(|| match parent {
        AstKind::VariableDeclarator(decl)
          if decl.init.as_ref().is_some_and(|init| init.node_id() == current_node) =>
        {
          match &decl.id {
            ast::BindingPattern::BindingIdentifier(id) => Some(id.symbol_id()),
            _ => None,
          }
        }
        _ => None,
      })
      .flatten();
    (MemberExprCjsUse::Escapes, alias_sym)
  }

  pub(super) fn record_cjs_alias_target(&mut self, alias_sym: SymbolId, target: CjsAliasTarget) {
    self.cjs.alias_targets.push((alias_sym, target));
  }

  pub(super) fn record_local_cjs_alias_use(&mut self, symbol: SymbolId, node: NodeId) {
    let (_, Some(parent), current_node) =
      self.unwrap_parenthesized_parent(self.visit_path.len(), node)
    else {
      return;
    };
    if is_mutating_object_call(parent, current_node) {
      self.cjs.mutated_aliases.insert(symbol);
    } else if let AstKind::VariableDeclarator(decl) = parent
      && let ast::BindingPattern::BindingIdentifier(id) = &decl.id
      && decl.init.as_ref().is_some_and(|init| init.node_id() == current_node)
    {
      if self
        .result
        .symbol_ref_db
        .scoping()
        .get_resolved_references(id.symbol_id())
        .any(|reference| reference.flags().is_member_write_target())
      {
        self.cjs.mutated_aliases.insert(symbol);
      } else {
        self.cjs.alias_edges.push((id.symbol_id(), symbol));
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
    // An alias of a deferred namespace rejects writes. Its `ns.default` can
    // still refer to the mutable exports object.
    let allow_alias_write = idx < self.visit_path.len()
      || !self.result.import_records[self.result.named_imports[&symbol].record_idx]
        .is_defer_phase();
    let (use_kind, alias_sym) = self.classify_cjs_object_use(idx, node, write, allow_alias_write);
    if let Some(alias_sym) = alias_sym {
      self.record_cjs_alias_target(alias_sym, CjsAliasTarget::Symbol(symbol));
    }
    let flag = match use_kind {
      MemberExprCjsUse::None => return,
      MemberExprCjsUse::ComputedWrite => SymbolRefFlags::HasComputedMemberWrite,
      MemberExprCjsUse::ComputedCall => SymbolRefFlags::HasComputedMemberCall,
      MemberExprCjsUse::Escapes => SymbolRefFlags::CjsObjectEscapes,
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

  pub(super) fn apply_cjs_alias_mutations(&mut self) {
    if self.cjs.alias_targets.is_empty() || self.cjs.mutated_aliases.is_empty() {
      return;
    }
    let mut changed = true;
    while changed {
      changed = false;
      for &(to, from) in &self.cjs.alias_edges {
        if self.cjs.mutated_aliases.contains(&to) && self.cjs.mutated_aliases.insert(from) {
          changed = true;
        }
      }
    }
    for &(alias_sym, target) in &self.cjs.alias_targets {
      if self.cjs.mutated_aliases.contains(&alias_sym) {
        match target {
          CjsAliasTarget::Symbol(symbol) => {
            symbol
              .flags_mut(&mut self.result.symbol_ref_db)
              .insert(SymbolRefFlags::HasComputedMemberWrite);
          }
          CjsAliasTarget::MemberExpr(stmt_idx, ref_idx) => {
            if let Some(SymbolOrMemberExprRef::MemberExpr(member_expr_ref)) =
              self.result.stmt_infos[stmt_idx].referenced_symbols.get_mut(ref_idx)
            {
              member_expr_ref.cjs_object_use = MemberExprCjsUse::ComputedWrite;
            }
          }
        }
      }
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
    let (cursor, Some(parent), current_node) =
      self.unwrap_parenthesized_parent(self.visit_path.len(), ident_ref.node_id())
    else {
      return None;
    };
    match ty {
      // two scenarios:
      // 1. module.exports.__esModule = true;
      // 2. Object.defineProperty(module.exports, "__esModule", { value: true });
      CjsGlobalAssignmentType::ModuleExportsAssignment => {
        let member_expr = parent.as_member_expression_kind()?;
        if member_expr.object().node_id() != current_node {
          return None;
        }
        let property_name = member_expr.static_property_name()?;
        if property_name != "exports" {
          return None;
        }
        let (parent_parent_idx, Some(parent_parent_kind), exports_node) =
          self.unwrap_parenthesized_parent(cursor, parent.node_id())
        else {
          return None;
        };
        match parent_parent_kind {
          parent_parent_kind
            if parent_parent_kind
              .as_member_expression_kind()
              .is_some_and(|member| member.object().node_id() == exports_node) =>
          {
            let parent_parent = parent_parent_kind.as_member_expression_kind().unwrap();
            let grand_parent = self.visit_path.get(parent_parent_idx.checked_sub(1)?)?;
            // `module.exports.hook = fn` can replace `exports.hook`.
            // This form has no facade symbol to carry receiver dependencies.
            if let AstKind::AssignmentExpression(assign) = grand_parent
              && parent_parent.is_assigned_to_in_parent(grand_parent)
              && !self.is_non_callable_cjs_value(&assign.right)
            {
              self.cjs.has_unknown_writes = true;
            }
            self.classify_cjs_property(&parent_parent, parent_parent_idx, exports_node)
          }
          AstKind::CallExpression(call_expr)
            if call_expr.arguments.first().is_some_and(|arg| arg.node_id() == exports_node) =>
          {
            self.check_object_define_property(call_expr)
          }
          AstKind::AssignmentExpression(assignment_expr)
            if assignment_expr.left.node_id() == exports_node =>
          {
            self.check_assignment_is_cjs_reexport(assignment_expr)
          }
          _ if cjs_value_escapes(parent_parent_kind, exports_node) => {
            Some(CommonJsAstType::DynamicWrite)
          }
          _ => None,
        }
      }
      CjsGlobalAssignmentType::ExportsAssignment => match parent {
        kind
          if kind
            .as_member_expression_kind()
            .is_some_and(|member| member.object().node_id() == current_node) =>
        {
          let member_expr = kind.as_member_expression_kind().unwrap();
          self.classify_cjs_property(&member_expr, cursor, current_node)
        }
        AstKind::CallExpression(call_expr)
          if call_expr.arguments.first().is_some_and(|arg| arg.node_id() == current_node) =>
        {
          // one scenario:
          // 1. Object.defineProperty(exports, "__esModule", { value: true });
          self.check_object_define_property(call_expr)
        }
        _ if cjs_value_escapes(parent, current_node) => Some(CommonJsAstType::DynamicWrite),
        _ => None,
      },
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

#[derive(Debug, Clone, Copy)]
pub enum CjsGlobalAssignmentType {
  ModuleExportsAssignment,
  ExportsAssignment,
}

fn is_mutating_object_call(parent: AstKind<'_>, node: NodeId) -> bool {
  let AstKind::CallExpression(call) = parent else { return false };
  call.arguments.first().is_some_and(|arg| arg.node_id() == node)
    && call.callee.as_member_expression().is_some_and(|callee| {
      matches!(callee.object(), Expression::Identifier(id) if id.name == "Object" || id.name == "Reflect")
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
    })
}

/// Whether `node` can expose an object reference to its parent context (as opposed to only being
/// tested for truthiness, compared, discarded, or checked with `typeof`/`in`).
fn cjs_value_escapes(parent: AstKind<'_>, node: NodeId) -> bool {
  !match parent {
    AstKind::ExpressionStatement(_) | AstKind::BinaryExpression(_) => true,
    AstKind::UnaryExpression(unary) => unary.operator != ast::UnaryOperator::Delete,
    AstKind::LogicalExpression(expr) => {
      expr.operator == ast::LogicalOperator::And && expr.left.node_id() == node
    }
    AstKind::ConditionalExpression(expr) => expr.test.node_id() == node,
    AstKind::IfStatement(stmt) => stmt.test.node_id() == node,
    AstKind::WhileStatement(stmt) => stmt.test.node_id() == node,
    AstKind::DoWhileStatement(stmt) => stmt.test.node_id() == node,
    AstKind::ForStatement(stmt) => stmt.test.as_ref().is_some_and(|test| test.node_id() == node),
    AstKind::SequenceExpression(seq) => {
      seq.expressions.last().is_some_and(|last| last.node_id() != node)
    }
    _ => false,
  }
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
