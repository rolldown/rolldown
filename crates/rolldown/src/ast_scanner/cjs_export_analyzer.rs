use std::cell::RefCell;

use oxc::ast::{
  AstKind, MemberExpressionKind,
  ast::{self, AssignmentExpression, Expression, IdentifierReference, PropertyKey},
};
use oxc::ast_visit::VisitJs;
use oxc::semantic::{NodeId, ReferenceId, Scoping, SymbolId};
use oxc::span::Span;
use oxc_str::{CompactStr, JSStr};
use rolldown_common::{
  AstScopes, CjsMemberUseFlags, EcmaModuleAstUsage, Specifier, StmtInfoIdx, StmtInfos, SymbolRef,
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

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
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
  Write,
  DefaultWrite { is_computed: bool },
  DefaultCall(Option<&'ast str>),
  DefaultEscape,
  DefaultAlias { target: SymbolId, also_escapes: bool, is_computed: bool },
  NamedPropAlias { target: SymbolId },
  ObjectDestructure,
  ObjectAssignSource,
  Alias { target: SymbolId, also_escapes: bool, decl_idx: Option<usize> },
  Escape,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CjsAliasEdgeKind {
  Direct,
  Default,
  Computed,
  NamedProperty,
}

bitflags::bitflags! {
  #[derive(Clone, Copy, Default)]
  struct CjsAliasUseFlags: u16 {
    const WRITE = 1 << 0;
    const STATIC_CALL = 1 << 1;
    const COMPUTED_CALL = 1 << 2;
    const ESCAPE = 1 << 3;
    const OBJECT_DESTRUCTURE = 1 << 4;
    const OBJECT_ASSIGN_SOURCE = 1 << 5;
    const DEFAULT_WRITE = 1 << 6;
    const DEFAULT_CALL = 1 << 7;
    const DEFAULT_ESCAPE = 1 << 8;
    const COMPUTED_MEMBER_WRITE = 1 << 9;
  }
}

/// Maximum distinct static method call names retained per alias SCC before falling back to a
/// computed-call summary, keeping SCC propagation strictly linear in graph size.
const MAX_STATIC_ALIAS_CALL_NAMES: usize = 16;

#[derive(Clone, Copy)]
struct AliasRebindInfo<'ast> {
  /// Enclosing `BlockStatement`/`FunctionBody` `NodeId`, or `NodeId::DUMMY` for module top-level.
  decl_block_id: NodeId,
  /// Count of enclosing `Function` / `ArrowFunctionExpression` / `ClassBody` ancestors.
  decl_fn_depth: u32,
  /// End byte offset of the declarator.
  decl_end: u32,
  /// End byte offset of the single unconditional fresh-value rebind statement in `decl_block_id`.
  rebind_end: Option<u32>,
  /// Fresh plain literal expression assigned by the single unconditional rebind.
  rebind_expr: Option<&'ast Expression<'ast>>,
  /// Whether at least one post-rebind reference was already skipped using this rebind.
  had_skipped_ref: bool,
}

#[derive(Default)]
struct CjsAliasState<'ast> {
  /// Pending read references of local bindings aliasing a CJS object expression.
  ref_to_symbol: FxHashMap<ReferenceId, SymbolId>,
  /// Direct uses classified for each tracked local alias symbol.
  uses: FxHashMap<SymbolId, CjsAliasUseFlags>,
  /// Static method call sites `alias.foo()` on tracked local aliases in CommonJS modules.
  static_calls: FxHashMap<SymbolId, Vec<(StmtInfoIdx, NodeId, &'ast str)>>,
  /// Distinct static method names called on tracked local aliases (`alias.foo()` / `alias.default.foo()`).
  static_call_names: FxHashMap<SymbolId, Vec<&'ast str>>,
  /// Chained alias edges `source_alias -> (target_alias, edge_kind)`.
  edges: FxHashMap<SymbolId, Vec<(SymbolId, CjsAliasEdgeKind)>>,
  /// Deduplicated origins bound to local aliases (`const alias = <origin>` or `alias = <origin>`).
  origins: Vec<(CjsAliasOrigin, SymbolId, CjsAliasEdgeKind)>,
  seen_origins: FxHashSet<(CjsAliasOrigin, SymbolId, CjsAliasEdgeKind)>,
  /// Tracked alias symbols already registered in `ref_to_symbol`.
  tracked: FxHashSet<SymbolId>,
  /// Single-write `let`/`var` aliases eligible for unconditional fresh-value rebind killing.
  rebind_info: FxHashMap<SymbolId, AliasRebindInfo<'ast>>,
  /// Symbols bound by more than one CJS origin (ineligible for rebind killing).
  multi_origin_aliases: FxHashSet<SymbolId>,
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
  /// Cached first non-spread argument `NodeId` for spread-prefixed `Object.*`/`Reflect.*` calls.
  call_first_non_spread_arg: RefCell<FxHashMap<NodeId, Option<NodeId>>>,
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
      call_first_non_spread_arg: RefCell::new(FxHashMap::default()),
    }
  }

  #[inline]
  pub(super) fn has_pending_alias_refs(&self) -> bool {
    self.aliases.as_ref().is_some_and(|aliases| !aliases.ref_to_symbol.is_empty())
  }

  #[inline]
  pub(super) fn has_rebind_candidates(&self) -> bool {
    self.aliases.as_ref().is_some_and(|aliases| !aliases.rebind_info.is_empty())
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

  fn cjs_alias_fn_depth(&self) -> u32 {
    u32::try_from(
      self
        .visit_path
        .iter()
        .filter(|kind| {
          matches!(
            kind,
            AstKind::Function(_) | AstKind::ArrowFunctionExpression(_) | AstKind::ClassBody(_)
          )
        })
        .count(),
    )
    .unwrap_or(u32::MAX)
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
      return if write { CjsObjectUseKind::Write } else { CjsObjectUseKind::Read };
    };
    if let Some(member) = parent.as_member_expression_kind()
      && member.object().node_id() == child
    {
      let member_idx = parent_idx - 1;
      if self.member_expr_write_kind(member_idx).is_some() {
        return CjsObjectUseKind::Write;
      }
      if !write && self.member_expr_is_called(member_idx) {
        return match member.static_property_name().and_then(JSStr::as_str) {
          Some(name) => CjsObjectUseKind::StaticCall(name),
          None => CjsObjectUseKind::ComputedCall,
        };
      }
      // For a namespace alias (`export * as lib` or `import * as ns`), direct writes to `alias.n`
      // or `alias[key] = 2` fail on the getter-only namespace, while operations on `alias.default`
      // — or a computed lookup `alias[key]` that can select `"default"` — reach the mutable
      // exports object. Classify the member expression recursively so both are distinguished.
      if member.static_property_name().is_none_or(|name| name == "default") {
        let is_computed = member.static_property_name().is_none();
        return match self.classify_cjs_object_use(member_idx, parent.node_id(), write) {
          CjsObjectUseKind::Read => CjsObjectUseKind::Read,
          CjsObjectUseKind::Write | CjsObjectUseKind::DefaultWrite { .. } => {
            CjsObjectUseKind::DefaultWrite { is_computed }
          }
          CjsObjectUseKind::StaticCall(name) | CjsObjectUseKind::DefaultCall(Some(name)) => {
            CjsObjectUseKind::DefaultCall(Some(name))
          }
          CjsObjectUseKind::ComputedCall | CjsObjectUseKind::DefaultCall(None) => {
            CjsObjectUseKind::DefaultCall(None)
          }
          CjsObjectUseKind::Alias { target, also_escapes, .. }
          | CjsObjectUseKind::DefaultAlias { target, also_escapes, .. } => {
            CjsObjectUseKind::DefaultAlias { target, also_escapes, is_computed }
          }
          CjsObjectUseKind::NamedPropAlias { target } => {
            CjsObjectUseKind::NamedPropAlias { target }
          }
          CjsObjectUseKind::ObjectDestructure
          | CjsObjectUseKind::ObjectAssignSource
          | CjsObjectUseKind::Escape
          | CjsObjectUseKind::DefaultEscape => CjsObjectUseKind::DefaultEscape,
        };
      }
      // A nested write through a statically named property (`alias.api.n = 2`,
      // `Object.assign(alias.api, ...)`, `const x = alias.api; x.n = 2`) mutates the exported
      // object rather than the namespace's own binding (`alias.api = ...`, handled above).
      return match self.classify_cjs_object_use(member_idx, parent.node_id(), write) {
        CjsObjectUseKind::Write | CjsObjectUseKind::DefaultWrite { .. } => {
          CjsObjectUseKind::DefaultWrite { is_computed: true }
        }
        CjsObjectUseKind::Alias { target, .. }
        | CjsObjectUseKind::DefaultAlias { target, .. }
        | CjsObjectUseKind::NamedPropAlias { target } => {
          CjsObjectUseKind::NamedPropAlias { target }
        }
        _ if write => CjsObjectUseKind::DefaultWrite { is_computed: true },
        _ => CjsObjectUseKind::Read,
      };
    }
    // Honor semantic member-write targets reached through wrappers such as
    // `(cond ? lib : {}).n = 2`, `(lib || {}).n = 2`, or `delete (cond ? lib : {}).n`.
    if write {
      return CjsObjectUseKind::Write;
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
          let is_target_arg = self.is_potential_first_arg(call, child);
          if is_target_arg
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
          // `Object.assign({}, self)` reads `self` without mutating it when `self` has no
          // custom getters. Importer-side calls still treat this as escaping.
          if !is_target_arg && id.name == "Object" && name == "assign" && self.is_global_builtin(id)
          {
            return CjsObjectUseKind::ObjectAssignSource;
          }
        }
        CjsObjectUseKind::Escape
      }
      AstKind::VariableDeclarator(decl)
        if decl.init.as_ref().is_some_and(|init| init.node_id() == child) =>
      {
        match &decl.id {
          ast::BindingPattern::BindingIdentifier(id) => CjsObjectUseKind::Alias {
            target: id.symbol_id(),
            also_escapes: false,
            decl_idx: Some(parent_idx - 1),
          },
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
          CjsObjectUseKind::Alias { target, also_escapes, decl_idx: None }
        } else {
          CjsObjectUseKind::Escape
        }
      }
      // Only unary and binary operators that never invoke `ToPrimitive` / `valueOf` / `toString`
      // or user hooks (`Symbol.hasInstance`) are pure reads.
      AstKind::UnaryExpression(expr)
        if matches!(
          expr.operator,
          ast::UnaryOperator::LogicalNot
            | ast::UnaryOperator::Typeof
            | ast::UnaryOperator::Void
            | ast::UnaryOperator::Delete
        ) =>
      {
        CjsObjectUseKind::Read
      }
      AstKind::BinaryExpression(expr)
        if matches!(
          expr.operator,
          ast::BinaryOperator::StrictEquality | ast::BinaryOperator::StrictInequality
        ) || (expr.operator == ast::BinaryOperator::In && expr.right.node_id() == child) =>
      {
        CjsObjectUseKind::Read
      }
      AstKind::ExpressionStatement(_) => CjsObjectUseKind::Read,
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

  /// Returns true if `child` is argument 0 or every preceding argument is a spread element
  /// (which could expand to zero elements at runtime). Cached per spread-prefixed call in O(N).
  fn is_potential_first_arg(&self, call: &ast::CallExpression<'_>, child: NodeId) -> bool {
    let Some(first) = call.arguments.first() else { return false };
    if first.node_id() == child {
      return true;
    }
    if !matches!(first, ast::Argument::SpreadElement(_)) {
      return false;
    }
    let first_non_spread =
      *self.cjs.call_first_non_spread_arg.borrow_mut().entry(call.node_id()).or_insert_with(|| {
        call
          .arguments
          .iter()
          .find(|arg| !matches!(arg, ast::Argument::SpreadElement(_)))
          .map(ast::Argument::node_id)
      });
    first_non_spread == Some(child)
  }

  fn register_rebind_candidate(&mut self, target: SymbolId, decl_idx: usize) {
    let scoping = self.result.symbol_ref_db.scoping();
    if scoping.scope_flags(scoping.symbol_scope_id(target)).contains_direct_eval()
      || !scoping.symbol_redeclarations(target).is_empty()
    {
      return;
    }
    let write_count = scoping
      .get_resolved_reference_ids(target)
      .iter()
      .filter(|&&ref_id| scoping.get_reference(ref_id).is_write())
      .count();
    if write_count != 1 {
      return;
    }
    let Some(AstKind::VariableDeclarator(decl)) = self.visit_path.get(decl_idx) else { return };
    if !decl_idx
      .checked_sub(1)
      .and_then(|i| self.visit_path.get(i))
      .is_some_and(|k| matches!(k, AstKind::VariableDeclaration(_)))
    {
      return;
    }
    let decl_block_id = match decl_idx.checked_sub(2).and_then(|i| self.visit_path.get(i)) {
      None => NodeId::DUMMY,
      Some(AstKind::BlockStatement(_) | AstKind::FunctionBody(_)) => {
        self.visit_path[decl_idx - 2].node_id()
      }
      Some(_) => return,
    };
    let info = AliasRebindInfo {
      decl_block_id,
      decl_fn_depth: self.cjs_alias_fn_depth(),
      decl_end: decl.span.end,
      rebind_end: None,
      rebind_expr: None,
      had_skipped_ref: false,
    };
    let aliases = self.cjs.aliases.get_or_insert_default();
    if !aliases.multi_origin_aliases.contains(&target) {
      aliases.rebind_info.insert(target, info);
    }
  }

  pub(super) fn record_cjs_alias_rebind(&mut self, assign: &ast::AssignmentExpression<'ast>) {
    if assign.operator != ast::AssignmentOperator::Assign
      || fresh_container_depth(&assign.right, 0).is_none()
    {
      return;
    }
    let ast::AssignmentTarget::AssignmentTargetIdentifier(id) = &assign.left else { return };
    let Some(sym) = self.resolve_symbol_from_reference(id) else { return };
    let Some(info) =
      self.cjs.aliases.as_ref().and_then(|aliases| aliases.rebind_info.get(&sym).copied())
    else {
      return;
    };
    if info.rebind_end.is_some() || assign.span.start < info.decl_end {
      return;
    }
    let mut stmt_idx = self.visit_path.len();
    while let Some(AstKind::ParenthesizedExpression(_)) = self.visit_path[..stmt_idx].last() {
      stmt_idx -= 1;
    }
    let Some(AstKind::ExpressionStatement(expr_stmt)) = self.visit_path[..stmt_idx].last() else {
      return;
    };
    let Expression::AssignmentExpression(stmt_assign) = expr_stmt.expression.get_inner_expression()
    else {
      return;
    };
    let block_matches = match self.visit_path[..stmt_idx - 1].last() {
      None => info.decl_block_id == NodeId::DUMMY,
      Some(kind) => kind.node_id() == info.decl_block_id,
    };
    if !block_matches || self.cjs_alias_fn_depth() != info.decl_fn_depth {
      return;
    }
    if let Some(entry) = self.cjs.aliases.as_mut().and_then(|a| a.rebind_info.get_mut(&sym)) {
      entry.rebind_end = Some(expr_stmt.span.end);
      entry.rebind_expr = Some(&stmt_assign.right);
    }
  }

  fn track_cjs_alias(
    &mut self,
    origin: CjsAliasOrigin,
    target: SymbolId,
    decl_idx: Option<usize>,
    edge_kind: CjsAliasEdgeKind,
  ) {
    let aliases = self.cjs.aliases.get_or_insert_default();
    if matches!(origin, CjsAliasOrigin::MemberExpr(_))
      || aliases.seen_origins.insert((origin, target, edge_kind))
    {
      aliases.origins.push((origin, target, edge_kind));
    }
    if aliases.tracked.contains(&target) {
      // A second CJS binding to the same variable invalidates any single-rebind kill.
      aliases.rebind_info.remove(&target);
      aliases.multi_origin_aliases.insert(target);
    } else if let Some(decl_idx) = decl_idx {
      self.register_rebind_candidate(target, decl_idx);
    }
    self.register_cjs_alias_symbol(target);
  }

  fn post_rebind_expr(
    &self,
    symbol: SymbolId,
    ident: &IdentifierReference<'ast>,
  ) -> Option<&'ast Expression<'ast>> {
    let info = self.cjs.aliases.as_ref()?.rebind_info.get(&symbol)?;
    let rebind_end = info.rebind_end?;
    (ident.span.start >= rebind_end
      && self.cjs_alias_fn_depth() == info.decl_fn_depth
      && (info.decl_block_id == NodeId::DUMMY
        || self.visit_path.iter().any(|kind| kind.node_id() == info.decl_block_id)))
    .then_some(info.rebind_expr)
    .flatten()
  }

  /// Returns true if a post-rebind use of `alias` (currently bound to fresh plain literal
  /// `rebind_expr`) preserves that invariant without leaking `alias` or any nested container,
  /// without reading or writing through prototype properties, and without storing any object.
  fn is_safe_post_rebind_use(
    &self,
    ident: &IdentifierReference<'ast>,
    write: bool,
    rebind_expr: &'ast Expression<'ast>,
  ) -> bool {
    let mut parent_idx = self.visit_path.len();
    let mut child = ident.node_id();
    let mut cur_expr = Some(rebind_expr.get_inner_expression());
    let mut member_hops = 0u8;
    loop {
      while let Some(AstKind::ParenthesizedExpression(_) | AstKind::ChainExpression(_)) =
        self.visit_path[..parent_idx].last()
      {
        parent_idx -= 1;
        child = self.visit_path[parent_idx].node_id();
      }
      let Some(&parent) = self.visit_path[..parent_idx].last() else {
        return !write && cur_expr.is_some_and(is_fresh_primitive);
      };
      if let Some(member) = parent.as_member_expression_kind()
        && member.object().node_id() == child
      {
        let Some(name) =
          member.static_property_name().and_then(JSStr::as_str).filter(|&k| k != "__proto__")
        else {
          return false;
        };
        let member_idx = parent_idx - 1;
        member_hops = member_hops.saturating_add(1);
        if self.member_expr_write_kind(member_idx).is_some() {
          // The target property must already be an own primitive data property of the fresh
          // literal container; otherwise writing it can invoke an inherited setter (e.g. on
          // `Object.prototype`), truncate an array via `.length`, or replace a nested container
          // with a primitive whose prototype could have setters.
          if !cur_expr
            .and_then(|expr| fresh_own_property_value(expr, name))
            .is_some_and(is_fresh_primitive)
          {
            return false;
          }
          return match self.visit_path[..member_idx].last() {
            Some(AstKind::AssignmentExpression(assign)) => match assign.operator {
              ast::AssignmentOperator::Assign => is_fresh_primitive(&assign.right),
              ast::AssignmentOperator::LogicalAnd
              | ast::AssignmentOperator::LogicalOr
              | ast::AssignmentOperator::LogicalNullish => false,
              _ => true,
            },
            Some(AstKind::UpdateExpression(_)) => true,
            _ => false,
          };
        }
        if self.member_expr_is_called(member_idx) {
          return false;
        }
        cur_expr = cur_expr.and_then(|expr| fresh_own_property_value(expr, name));
        parent_idx = member_idx;
        child = parent.node_id();
        continue;
      }
      if write {
        return false;
      }
      if cur_expr.is_some_and(is_fresh_primitive) {
        return true;
      }
      if member_hops > 0 {
        return matches!(
          self.classify_cjs_object_use(parent_idx, child, false),
          CjsObjectUseKind::Read
        );
      }
      if let Some(target_expr) = cur_expr
        && matches!(target_expr, Expression::ObjectExpression(_) | Expression::ArrayExpression(_))
        && let AstKind::CallExpression(call) = parent
        && call.arguments.first().is_some_and(|arg| arg.node_id() == child)
        && let Some(callee) = call.callee.as_member_expression()
        && let Expression::Identifier(id) = callee.object()
        && id.name == "Object"
        && callee.static_property_name().is_some_and(|name| name == "assign")
        && self.is_global_builtin(id)
        && self.call_result_is_unused(call.node_id())
        && call.arguments[1..].iter().all(|arg| {
          arg.as_expression().is_some_and(|expr| is_safe_assign_source_for(expr, target_expr))
        })
      {
        return true;
      }
      return matches!(
        self.classify_cjs_object_use(self.visit_path.len(), ident.node_id(), false),
        CjsObjectUseKind::Read
      );
    }
  }

  fn poison_cjs_alias_rebind(&mut self, symbol: SymbolId) {
    if let Some(aliases) = self.cjs.aliases.as_mut()
      && let Some(info) = aliases.rebind_info.remove(&symbol)
      && info.had_skipped_ref
    {
      *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::WRITE;
    }
  }

  fn classify_and_record_alias_ref(
    &mut self,
    symbol: SymbolId,
    ident: &IdentifierReference<'ast>,
    stmt_idx: StmtInfoIdx,
    register_new_aliases: bool,
    record_static_call_sites: bool,
  ) {
    let write = self.is_member_write_target(ident);
    if let Some(rebind_expr) = self.post_rebind_expr(symbol, ident) {
      if self.is_safe_post_rebind_use(ident, write, rebind_expr) {
        if let Some(info) =
          self.cjs.aliases.as_mut().and_then(|aliases| aliases.rebind_info.get_mut(&symbol))
        {
          info.had_skipped_ref = true;
        }
        return;
      }
      self.poison_cjs_alias_rebind(symbol);
    }
    let kind = self.classify_cjs_object_use(self.visit_path.len(), ident.node_id(), write);
    if !matches!(kind, CjsObjectUseKind::Read)
      && self.cjs.aliases.as_ref().is_some_and(|aliases| aliases.rebind_info.contains_key(&symbol))
    {
      self.poison_cjs_alias_rebind(symbol);
    }
    let aliases = self.cjs.aliases.get_or_insert_default();
    match kind {
      CjsObjectUseKind::Read => {}
      CjsObjectUseKind::StaticCall(name) => {
        let flags = aliases.uses.entry(symbol).or_default();
        if !flags.contains(CjsAliasUseFlags::COMPUTED_CALL) {
          let names = aliases.static_call_names.entry(symbol).or_default();
          if !names.contains(&name) {
            if names.len() >= MAX_STATIC_ALIAS_CALL_NAMES {
              names.clear();
              *flags |= CjsAliasUseFlags::COMPUTED_CALL;
            } else {
              names.push(name);
              *flags |= CjsAliasUseFlags::STATIC_CALL;
            }
          }
        }
        if record_static_call_sites {
          aliases.static_calls.entry(symbol).or_default().push((stmt_idx, ident.node_id(), name));
        }
      }
      CjsObjectUseKind::ComputedCall => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::COMPUTED_CALL;
      }
      CjsObjectUseKind::DefaultCall(Some(name)) => {
        let flags = aliases.uses.entry(symbol).or_default();
        if !flags.intersects(CjsAliasUseFlags::COMPUTED_CALL | CjsAliasUseFlags::DEFAULT_CALL) {
          let names = aliases.static_call_names.entry(symbol).or_default();
          if !names.contains(&name) {
            if names.len() >= MAX_STATIC_ALIAS_CALL_NAMES {
              names.clear();
              *flags |= CjsAliasUseFlags::DEFAULT_CALL;
            } else {
              names.push(name);
              *flags |= CjsAliasUseFlags::STATIC_CALL;
            }
          }
        }
      }
      CjsObjectUseKind::DefaultCall(None) => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::DEFAULT_CALL;
      }
      CjsObjectUseKind::Write => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::WRITE;
      }
      CjsObjectUseKind::DefaultWrite { is_computed } => {
        *aliases.uses.entry(symbol).or_default() |= if is_computed {
          CjsAliasUseFlags::COMPUTED_MEMBER_WRITE
        } else {
          CjsAliasUseFlags::DEFAULT_WRITE
        };
      }
      CjsObjectUseKind::ObjectDestructure => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::OBJECT_DESTRUCTURE;
      }
      CjsObjectUseKind::ObjectAssignSource => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::OBJECT_ASSIGN_SOURCE;
      }
      CjsObjectUseKind::Alias { target, also_escapes, decl_idx } => {
        if also_escapes {
          *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::ESCAPE;
        }
        aliases.edges.entry(symbol).or_default().push((target, CjsAliasEdgeKind::Direct));
        if register_new_aliases {
          if let Some(decl_idx) = decl_idx
            && !aliases.tracked.contains(&target)
          {
            self.register_rebind_candidate(target, decl_idx);
          }
          self.register_cjs_alias_symbol(target);
        }
      }
      CjsObjectUseKind::DefaultAlias { target, also_escapes, is_computed } => {
        if also_escapes {
          *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::DEFAULT_ESCAPE;
        }
        let edge_kind =
          if is_computed { CjsAliasEdgeKind::Computed } else { CjsAliasEdgeKind::Default };
        aliases.edges.entry(symbol).or_default().push((target, edge_kind));
        if register_new_aliases {
          self.register_cjs_alias_symbol(target);
        }
      }
      CjsObjectUseKind::NamedPropAlias { target } => {
        aliases.edges.entry(symbol).or_default().push((target, CjsAliasEdgeKind::NamedProperty));
        if register_new_aliases {
          self.register_cjs_alias_symbol(target);
        }
      }
      CjsObjectUseKind::Escape => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::ESCAPE;
      }
      CjsObjectUseKind::DefaultEscape => {
        *aliases.uses.entry(symbol).or_default() |= CjsAliasUseFlags::DEFAULT_ESCAPE;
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
    let record_static_call_sites =
      self.result.ast_usage.intersects(EcmaModuleAstUsage::ModuleOrExports);
    self.classify_and_record_alias_ref(
      symbol,
      ident,
      self.current_stmt_idx,
      true,
      record_static_call_sites,
    );
  }

  pub(super) fn record_cjs_object_use(
    &mut self,
    symbol: SymbolRef,
    idx: usize,
    node: NodeId,
    write: bool,
  ) {
    let flag = match self.classify_cjs_object_use(idx, node, write) {
      CjsObjectUseKind::Read => return,
      CjsObjectUseKind::StaticCall(name) | CjsObjectUseKind::DefaultCall(Some(name)) => {
        let names = self
          .result
          .stmt_infos
          .cjs_receiver_refs
          .get_or_insert_default()
          .alias_symbol_calls
          .entry(symbol)
          .or_default();
        if !names.iter().any(|existing| existing == name) {
          names.push(CompactStr::from(name));
        }
        return;
      }
      CjsObjectUseKind::ComputedCall | CjsObjectUseKind::DefaultCall(None) => {
        SymbolRefFlags::HasComputedMemberCall
      }
      CjsObjectUseKind::Write => SymbolRefFlags::HasComputedMemberWrite,
      CjsObjectUseKind::DefaultWrite { is_computed } => {
        if is_computed
          && self
            .result
            .named_imports
            .get(&symbol)
            .is_some_and(|import| matches!(import.imported, Specifier::Star))
        {
          self
            .result
            .stmt_infos
            .cjs_receiver_refs
            .get_or_insert_default()
            .non_default_ns_writes
            .insert(symbol);
        }
        SymbolRefFlags::HasComputedMemberWrite
      }
      CjsObjectUseKind::ObjectDestructure
      | CjsObjectUseKind::ObjectAssignSource
      | CjsObjectUseKind::Escape => SymbolRefFlags::CjsObjectEscapes,
      CjsObjectUseKind::DefaultEscape => {
        if self
          .result
          .named_imports
          .get(&symbol)
          .is_some_and(|import| matches!(import.imported, Specifier::Star))
        {
          SymbolRefFlags::CjsObjectEscapes
        } else {
          return;
        }
      }
      CjsObjectUseKind::Alias { target, also_escapes, decl_idx } => {
        self.track_cjs_alias(
          CjsAliasOrigin::ImportSymbol(symbol),
          target,
          decl_idx,
          CjsAliasEdgeKind::Direct,
        );
        if also_escapes {
          SymbolRefFlags::CjsObjectEscapes
        } else {
          return;
        }
      }
      CjsObjectUseKind::DefaultAlias { target, also_escapes, is_computed } => {
        let edge_kind =
          if is_computed { CjsAliasEdgeKind::Computed } else { CjsAliasEdgeKind::Default };
        self.track_cjs_alias(CjsAliasOrigin::ImportSymbol(symbol), target, None, edge_kind);
        if also_escapes
          && self
            .result
            .named_imports
            .get(&symbol)
            .is_some_and(|import| matches!(import.imported, Specifier::Star))
        {
          SymbolRefFlags::CjsObjectEscapes
        } else {
          return;
        }
      }
      CjsObjectUseKind::NamedPropAlias { target } => {
        self.track_cjs_alias(
          CjsAliasOrigin::ImportSymbol(symbol),
          target,
          None,
          CjsAliasEdgeKind::NamedProperty,
        );
        return;
      }
    };
    symbol.flags_mut(&mut self.result.symbol_ref_db).insert(flag);
  }

  pub(super) fn record_member_cjs_object_use(&mut self, idx: usize, node: NodeId, write: bool) {
    let flag = match self.classify_cjs_object_use(idx, node, write) {
      CjsObjectUseKind::Read => return,
      CjsObjectUseKind::StaticCall(name) | CjsObjectUseKind::DefaultCall(Some(name)) => {
        let names = self
          .result
          .stmt_infos
          .cjs_receiver_refs
          .get_or_insert_default()
          .alias_member_calls
          .entry(node)
          .or_default();
        if !names.iter().any(|existing| existing == name) {
          names.push(CompactStr::from(name));
        }
        return;
      }
      CjsObjectUseKind::ComputedCall | CjsObjectUseKind::DefaultCall(None) => {
        CjsMemberUseFlags::CALL
      }
      CjsObjectUseKind::Write => CjsMemberUseFlags::WRITE,
      CjsObjectUseKind::DefaultWrite { is_computed } => {
        if is_computed {
          CjsMemberUseFlags::COMPUTED_MEMBER_WRITE
        } else {
          CjsMemberUseFlags::DEFAULT_WRITE
        }
      }
      CjsObjectUseKind::ObjectDestructure
      | CjsObjectUseKind::ObjectAssignSource
      | CjsObjectUseKind::Escape => CjsMemberUseFlags::ESCAPE,
      CjsObjectUseKind::DefaultEscape => CjsMemberUseFlags::DEFAULT_ESCAPE,
      CjsObjectUseKind::Alias { target, also_escapes, decl_idx } => {
        self.track_cjs_alias(
          CjsAliasOrigin::MemberExpr(node),
          target,
          decl_idx,
          CjsAliasEdgeKind::Direct,
        );
        if also_escapes {
          CjsMemberUseFlags::ESCAPE
        } else {
          return;
        }
      }
      CjsObjectUseKind::DefaultAlias { target, also_escapes, is_computed } => {
        let edge_kind =
          if is_computed { CjsAliasEdgeKind::Computed } else { CjsAliasEdgeKind::Default };
        self.track_cjs_alias(CjsAliasOrigin::MemberExpr(node), target, None, edge_kind);
        if also_escapes {
          CjsMemberUseFlags::DEFAULT_ESCAPE
        } else {
          return;
        }
      }
      CjsObjectUseKind::NamedPropAlias { target } => {
        self.track_cjs_alias(
          CjsAliasOrigin::MemberExpr(node),
          target,
          None,
          CjsAliasEdgeKind::NamedProperty,
        );
        return;
      }
    };
    *self
      .result
      .stmt_infos
      .cjs_receiver_refs
      .get_or_insert_default()
      .member_uses
      .entry(node)
      .or_default() |= flag;
  }

  pub(super) fn finish_cjs_aliases(&mut self, program: &ast::Program<'ast>, is_commonjs: bool) {
    if self.cjs.aliases.is_none() {
      return;
    }

    // If any tracked alias had a reference visited before its initializer (e.g. inside a hoisted
    // function), run a single AST walk to classify all local-symbol read references in O(AST).
    if self.cjs.has_pending_alias_refs() {
      {
        let aliases = self.cjs.aliases.as_mut().unwrap();
        aliases.ref_to_symbol.clear();
        aliases.uses.clear();
        aliases.static_calls.clear();
        aliases.static_call_names.clear();
        aliases.edges.clear();
        for info in aliases.rebind_info.values_mut() {
          info.had_skipped_ref = false;
        }
      }
      let mut visitor = CjsAliasFallbackVisitor {
        scanner: self,
        stmt_idx: StmtInfos::NAMESPACE_STMT_IDX,
        is_commonjs,
      };
      visitor.visit_program(program);
    }

    let Some(aliases) = self.cjs.aliases.take() else { return };
    let exported_symbols: FxHashSet<SymbolId> = if self.result.named_exports.is_empty() {
      FxHashSet::default()
    } else {
      self.result.named_exports.values().map(|export| export.referenced.symbol).collect()
    };
    let has_direct_eval =
      self.result.symbol_ref_db.scoping().root_scope_flags().contains_direct_eval();

    // Fast path: when there are no chained aliases (`const b = a`), each origin only needs its
    // root symbol's direct flags with zero graph traversal or summary map allocations.
    let (summaries, call_summaries) = if aliases.edges.is_empty() {
      (None, None)
    } else {
      let (flag_map, call_map) = compute_alias_summaries(
        &aliases,
        &exported_symbols,
        self.result.symbol_ref_db.scoping(),
        has_direct_eval,
        is_commonjs,
      );
      (Some(flag_map), call_map)
    };

    let mut cjs_exports_roots = Vec::new();
    for &(origin, root, edge_kind) in &aliases.origins {
      let raw_flags = match &summaries {
        Some(summaries) => summaries.get(&root).copied().unwrap_or_default(),
        None => direct_alias_flags(
          &aliases,
          &exported_symbols,
          self.result.symbol_ref_db.scoping(),
          has_direct_eval,
          is_commonjs,
          root,
        ),
      };
      let use_flags = promote_edge_flags(raw_flags, edge_kind);
      let static_names: &[&'ast str] = match &call_summaries {
        Some(calls) => calls.get(&root).map_or(&[][..], Vec::as_slice),
        None => aliases.static_call_names.get(&root).map_or(&[][..], Vec::as_slice),
      };
      match origin {
        CjsAliasOrigin::CjsExports => {
          if !is_commonjs {
            continue;
          }
          cjs_exports_roots.push(root);
          let bad = CjsAliasUseFlags::WRITE
            | CjsAliasUseFlags::DEFAULT_WRITE
            | CjsAliasUseFlags::COMPUTED_MEMBER_WRITE
            | CjsAliasUseFlags::COMPUTED_CALL
            | CjsAliasUseFlags::ESCAPE;
          if use_flags.intersects(bad) {
            self.cjs.has_unknown_writes = true;
            self.result.ast_usage.remove(EcmaModuleAstUsage::AllStaticExportPropertyAccess);
          }
        }
        CjsAliasOrigin::ImportSymbol(symbol) => {
          // A namespace import (`import * as ns` / `import defer * as ns`) rejects direct writes;
          // only writes through `.default` (or computed lookups that may select `"default"` or
          // another exported object) can mutate the underlying CommonJS exports object.
          let is_namespace = matches!(self.result.named_imports[&symbol].imported, Specifier::Star);
          let flags = to_importer_symbol_flags(use_flags, is_namespace);
          if !flags.is_empty() {
            symbol.flags_mut(&mut self.result.symbol_ref_db).insert(flags);
          }
          if is_namespace && use_flags.contains(CjsAliasUseFlags::COMPUTED_MEMBER_WRITE) {
            self
              .result
              .stmt_infos
              .cjs_receiver_refs
              .get_or_insert_default()
              .non_default_ns_writes
              .insert(symbol);
          }
          if !flags.contains(SymbolRefFlags::HasComputedMemberCall) && !static_names.is_empty() {
            let entry = self
              .result
              .stmt_infos
              .cjs_receiver_refs
              .get_or_insert_default()
              .alias_symbol_calls
              .entry(symbol)
              .or_default();
            for &name in static_names {
              if !entry.iter().any(|existing| existing == name) {
                entry.push(CompactStr::from(name));
              }
            }
          }
        }
        CjsAliasOrigin::MemberExpr(node_id) => {
          let flags = to_member_cjs_flags(use_flags);
          if !flags.is_empty() {
            *self
              .result
              .stmt_infos
              .cjs_receiver_refs
              .get_or_insert_default()
              .member_uses
              .entry(node_id)
              .or_default() |= flags;
          }
          if !flags.contains(CjsMemberUseFlags::CALL) && !static_names.is_empty() {
            let entry = self
              .result
              .stmt_infos
              .cjs_receiver_refs
              .get_or_insert_default()
              .alias_member_calls
              .entry(node_id)
              .or_default();
            for &name in static_names {
              if !entry.iter().any(|existing| existing == name) {
                entry.push(CompactStr::from(name));
              }
            }
          }
        }
      }
    }

    // Attach static method calls (`self.hook()`) reachable from `exports`/`module.exports` aliases
    // in one shared O(V+E) traversal across all CJS export alias roots.
    if !cjs_exports_roots.is_empty() && !aliases.static_calls.is_empty() {
      let mut visited = FxHashSet::default();
      while let Some(sym) = cjs_exports_roots.pop() {
        if !visited.insert(sym) {
          continue;
        }
        if let Some(calls) = aliases.static_calls.get(&sym) {
          for &(stmt_idx, node_id, name) in calls {
            self.record_wrapper_access_at(stmt_idx, node_id, CjsThisUsage::Call(name));
          }
        }
        if let Some(next) = aliases.edges.get(&sym) {
          for &(target, edge_kind) in next {
            if edge_kind == CjsAliasEdgeKind::Direct {
              cjs_exports_roots.push(target);
            }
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
              if let AstKind::AssignmentExpression(assignment_expr) = parent_parent_kind
                && assignment_expr.left.node_id() == parent.node_id()
              {
                return self.check_assignment_is_cjs_reexport(assignment_expr);
              }
              match self.classify_cjs_object_use(cursor, parent.node_id(), false) {
                CjsObjectUseKind::Alias { target, also_escapes, decl_idx } => {
                  self.track_cjs_alias(
                    CjsAliasOrigin::CjsExports,
                    target,
                    decl_idx,
                    CjsAliasEdgeKind::Direct,
                  );
                  also_escapes.then_some(CommonJsAstType::DynamicWrite)
                }
                CjsObjectUseKind::Read
                | CjsObjectUseKind::ObjectAssignSource
                | CjsObjectUseKind::ObjectDestructure => None,
                _ => Some(CommonJsAstType::DynamicWrite),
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
        match self.classify_cjs_object_use(self.visit_path.len(), ident_ref.node_id(), false) {
          CjsObjectUseKind::Alias { target, also_escapes, decl_idx } => {
            self.track_cjs_alias(
              CjsAliasOrigin::CjsExports,
              target,
              decl_idx,
              CjsAliasEdgeKind::Direct,
            );
            also_escapes.then_some(CommonJsAstType::DynamicWrite)
          }
          CjsObjectUseKind::Read
          | CjsObjectUseKind::ObjectAssignSource
          | CjsObjectUseKind::ObjectDestructure => None,
          _ => Some(CommonJsAstType::DynamicWrite),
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

struct CjsAliasFallbackVisitor<'a, 'me, 'ast> {
  scanner: &'a mut AstScanner<'me, 'ast>,
  stmt_idx: StmtInfoIdx,
  is_commonjs: bool,
}

impl<'me, 'ast: 'me> VisitJs<'ast> for CjsAliasFallbackVisitor<'_, 'me, 'ast> {
  fn enter_node(&mut self, kind: AstKind<'ast>) {
    self.scanner.visit_path.push(kind);
  }

  fn leave_node(&mut self, _: AstKind<'ast>) {
    self.scanner.visit_path.pop();
  }

  fn visit_program(&mut self, program: &ast::Program<'ast>) {
    for stmt in &program.body {
      for source in StmtInfoSource::iter(stmt) {
        self.stmt_idx = StmtInfoIdx::new(self.stmt_idx.index() + 1);
        source.visit(self);
      }
    }
  }

  fn visit_identifier_reference(&mut self, ident: &IdentifierReference<'ast>) {
    let reference = self.scanner.result.symbol_ref_db.scoping().get_reference(ident.reference_id());
    if reference.is_read()
      && let Some(symbol) = reference.symbol_id()
    {
      self.scanner.classify_and_record_alias_ref(
        symbol,
        ident,
        self.stmt_idx,
        false,
        self.is_commonjs,
      );
    }
  }
}

#[derive(Debug, Clone, Copy)]
pub enum CjsGlobalAssignmentType {
  ModuleExportsAssignment,
  ExportsAssignment,
}

/// Returns true if `expr` always evaluates to a JavaScript primitive value (never an object).
fn is_fresh_primitive(expr: &Expression<'_>) -> bool {
  matches!(
    expr.get_inner_expression(),
    Expression::BooleanLiteral(_)
      | Expression::NullLiteral(_)
      | Expression::NumericLiteral(_)
      | Expression::BigIntLiteral(_)
      | Expression::StringLiteral(_)
      | Expression::TemplateLiteral(_)
      | Expression::UnaryExpression(_)
      | Expression::BinaryExpression(_)
  )
}

/// Returns the nesting depth (`0` for primitives, `1` for `{ n: 0 }`, `2` for `{ a: { n: 0 } }`)
/// if `expr` recursively evaluates to a fresh plain value (primitives, plain object literals
/// without spreads/methods/accessors/`__proto__`, or plain array literals without spreads).
fn fresh_container_depth(expr: &Expression<'_>, depth: u8) -> Option<u8> {
  if depth > 8 {
    return None;
  }
  match expr.get_inner_expression() {
    Expression::ObjectExpression(obj) => {
      let mut max_child = 0u8;
      for prop in &obj.properties {
        let ast::ObjectPropertyKind::ObjectProperty(prop) = prop else { return None };
        if !prop.key.static_name().is_some_and(|k| k != "__proto__") {
          return None;
        }
        max_child = max_child.max(fresh_container_depth(&prop.value, depth + 1)?);
      }
      Some(max_child + 1)
    }
    Expression::ArrayExpression(arr) => {
      let mut max_child = 0u8;
      for elem in &arr.elements {
        match elem {
          ast::ArrayExpressionElement::Elision(_) => {}
          ast::ArrayExpressionElement::SpreadElement(_) => return None,
          elem => {
            max_child = max_child.max(fresh_container_depth(elem.as_expression()?, depth + 1)?);
          }
        }
      }
      Some(max_child + 1)
    }
    expr if is_fresh_primitive(expr) => Some(0),
    _ => None,
  }
}

/// Parses a canonical ECMAScript array index (`"0"`, `"1"`, ..., `"4294967294"`).
/// Noncanonical keys like `"00"`, `"+0"`, or `"length"` return `None`.
fn parse_canonical_array_index(name: &str) -> Option<usize> {
  if name == "0" {
    return Some(0);
  }
  let first = *name.as_bytes().first()?;
  if !matches!(first, b'1'..=b'9') || !name.bytes().all(|b| b.is_ascii_digit()) {
    return None;
  }
  let idx = name.parse::<u32>().ok()?;
  (idx < u32::MAX).then(|| usize::try_from(idx).ok()).flatten()
}

/// Looks up an own data property/element on a fresh plain object or array literal.
fn fresh_own_property_value<'ast>(
  expr: &'ast Expression<'ast>,
  name: &str,
) -> Option<&'ast Expression<'ast>> {
  match expr.get_inner_expression() {
    Expression::ObjectExpression(obj) => obj.properties.iter().rev().find_map(|prop| {
      let ast::ObjectPropertyKind::ObjectProperty(prop) = prop else { return None };
      prop.key.static_name().is_some_and(|k| k == name).then(|| prop.value.get_inner_expression())
    }),
    Expression::ArrayExpression(arr) => {
      let idx = parse_canonical_array_index(name)?;
      arr.elements.get(idx)?.as_expression().map(Expression::get_inner_expression)
    }
    _ => None,
  }
}

/// Returns true if `Object.assign(target, source)` can only copy primitive values onto existing
/// own data properties of `target` (never invoking an inherited setter or storing an object).
fn is_safe_assign_source_for(source: &Expression<'_>, target: &Expression<'_>) -> bool {
  match source.get_inner_expression() {
    Expression::ObjectExpression(obj) => obj.properties.iter().all(|prop| {
      let ast::ObjectPropertyKind::ObjectProperty(prop) = prop else { return false };
      prop.key.static_name().is_some_and(|k| {
        k.as_str().is_some_and(|name| {
          name != "__proto__"
            && fresh_own_property_value(target, name).is_some_and(is_fresh_primitive)
        })
      }) && is_fresh_primitive(&prop.value)
    }),
    Expression::NullLiteral(_)
    | Expression::BooleanLiteral(_)
    | Expression::NumericLiteral(_)
    | Expression::BigIntLiteral(_) => true,
    _ => false,
  }
}

/// Returns true if `expr` evaluates to a fresh primitive or a flat plain object/array literal
/// whose own properties/elements are all primitives (no spreads, methods, accessors, nested
/// objects/arrays, or `__proto__`), so no property read can yield a mutable object.
pub(super) fn is_fresh_flat_container(expr: &Expression<'_>) -> bool {
  fresh_container_depth(expr, 0).is_some_and(|depth| depth <= 1)
}

fn promote_edge_flags(flags: CjsAliasUseFlags, edge_kind: CjsAliasEdgeKind) -> CjsAliasUseFlags {
  if edge_kind == CjsAliasEdgeKind::Direct {
    return flags;
  }
  let mut out = CjsAliasUseFlags::empty();
  if flags.intersects(
    CjsAliasUseFlags::WRITE
      | CjsAliasUseFlags::DEFAULT_WRITE
      | CjsAliasUseFlags::COMPUTED_MEMBER_WRITE,
  ) {
    out |= match edge_kind {
      CjsAliasEdgeKind::Computed | CjsAliasEdgeKind::NamedProperty => {
        CjsAliasUseFlags::COMPUTED_MEMBER_WRITE
      }
      CjsAliasEdgeKind::Default => CjsAliasUseFlags::DEFAULT_WRITE,
      CjsAliasEdgeKind::Direct => unreachable!(),
    };
  }
  if edge_kind == CjsAliasEdgeKind::NamedProperty {
    return out;
  }
  if flags.contains(CjsAliasUseFlags::STATIC_CALL) {
    out |= CjsAliasUseFlags::STATIC_CALL;
  }
  if flags.intersects(CjsAliasUseFlags::COMPUTED_CALL | CjsAliasUseFlags::DEFAULT_CALL) {
    out |= CjsAliasUseFlags::DEFAULT_CALL;
  }
  if flags.intersects(
    CjsAliasUseFlags::ESCAPE
      | CjsAliasUseFlags::DEFAULT_ESCAPE
      | CjsAliasUseFlags::OBJECT_DESTRUCTURE
      | CjsAliasUseFlags::OBJECT_ASSIGN_SOURCE,
  ) {
    out |= CjsAliasUseFlags::DEFAULT_ESCAPE;
  }
  out
}

fn direct_alias_flags(
  aliases: &CjsAliasState<'_>,
  exported_symbols: &FxHashSet<SymbolId>,
  scoping: &Scoping,
  has_direct_eval: bool,
  is_commonjs: bool,
  sym: SymbolId,
) -> CjsAliasUseFlags {
  let mut flags = aliases.uses.get(&sym).copied().unwrap_or_default();
  if exported_symbols.contains(&sym) {
    flags |= CjsAliasUseFlags::ESCAPE;
  }
  if has_direct_eval && scoping.scope_flags(scoping.symbol_scope_id(sym)).contains_direct_eval() {
    flags |= CjsAliasUseFlags::ESCAPE;
  }
  if is_commonjs && aliases.static_calls.contains_key(&sym) {
    flags |= CjsAliasUseFlags::STATIC_CALL;
  }
  flags
}

#[expect(clippy::type_complexity)]
fn compute_alias_summaries<'ast>(
  aliases: &CjsAliasState<'ast>,
  exported_symbols: &FxHashSet<SymbolId>,
  scoping: &Scoping,
  has_direct_eval: bool,
  is_commonjs: bool,
) -> (FxHashMap<SymbolId, CjsAliasUseFlags>, Option<FxHashMap<SymbolId, Vec<&'ast str>>>) {
  struct Frame {
    node: SymbolId,
    edge_idx: usize,
  }

  let mut summaries = FxHashMap::<SymbolId, CjsAliasUseFlags>::default();
  let mut call_summaries =
    (!aliases.static_call_names.is_empty()).then(FxHashMap::<SymbolId, Vec<&'ast str>>::default);
  let mut index = FxHashMap::<SymbolId, u32>::default();
  let mut lowlink = FxHashMap::<SymbolId, u32>::default();
  let mut on_stack = FxHashSet::<SymbolId>::default();
  let mut tarjan_stack = Vec::<SymbolId>::new();
  let mut dfs_stack = Vec::<Frame>::new();
  let mut next_index = 0u32;

  for &(_, root, _) in &aliases.origins {
    if summaries.contains_key(&root) {
      continue;
    }
    index.insert(root, next_index);
    lowlink.insert(root, next_index);
    next_index += 1;
    tarjan_stack.push(root);
    on_stack.insert(root);
    dfs_stack.push(Frame { node: root, edge_idx: 0 });

    while let Some(frame) = dfs_stack.last_mut() {
      let v = frame.node;
      let edges = aliases.edges.get(&v).map_or(&[][..], Vec::as_slice);
      if frame.edge_idx < edges.len() {
        let (w, _) = edges[frame.edge_idx];
        frame.edge_idx += 1;
        if let Some(&w_idx) = index.get(&w) {
          if on_stack.contains(&w) {
            let v_low = lowlink.get_mut(&v).unwrap();
            *v_low = (*v_low).min(w_idx);
          }
        } else {
          index.insert(w, next_index);
          lowlink.insert(w, next_index);
          next_index += 1;
          tarjan_stack.push(w);
          on_stack.insert(w);
          dfs_stack.push(Frame { node: w, edge_idx: 0 });
        }
      } else {
        dfs_stack.pop();
        let v_low = lowlink[&v];
        if let Some(parent) = dfs_stack.last() {
          let p_low = lowlink.get_mut(&parent.node).unwrap();
          *p_low = (*p_low).min(v_low);
        }
        if v_low == index[&v] {
          let mut scc = Vec::new();
          while let Some(w) = tarjan_stack.pop() {
            on_stack.remove(&w);
            scc.push(w);
            if w == v {
              break;
            }
          }
          let mut scc_flags = CjsAliasUseFlags::empty();
          let mut has_internal_default_edge = false;
          let mut has_internal_computed_edge = false;
          let mut has_internal_named_prop_edge = false;
          for &u in &scc {
            scc_flags |= direct_alias_flags(
              aliases,
              exported_symbols,
              scoping,
              has_direct_eval,
              is_commonjs,
              u,
            );
          }
          for &u in &scc {
            for &(w, edge_kind) in aliases.edges.get(&u).map_or(&[][..], Vec::as_slice) {
              if let Some(&child_flags) = summaries.get(&w) {
                scc_flags |= promote_edge_flags(child_flags, edge_kind);
              } else {
                match edge_kind {
                  CjsAliasEdgeKind::Direct => {}
                  CjsAliasEdgeKind::Default => has_internal_default_edge = true,
                  CjsAliasEdgeKind::Computed => has_internal_computed_edge = true,
                  CjsAliasEdgeKind::NamedProperty => has_internal_named_prop_edge = true,
                }
              }
            }
          }
          if has_internal_default_edge {
            scc_flags |= promote_edge_flags(scc_flags, CjsAliasEdgeKind::Default);
          }
          if has_internal_computed_edge {
            scc_flags |= promote_edge_flags(scc_flags, CjsAliasEdgeKind::Computed);
          }
          if has_internal_named_prop_edge {
            scc_flags |= promote_edge_flags(scc_flags, CjsAliasEdgeKind::NamedProperty);
          }
          if let Some(calls) = &mut call_summaries
            && scc_flags.contains(CjsAliasUseFlags::STATIC_CALL)
            && !scc_flags
              .intersects(CjsAliasUseFlags::COMPUTED_CALL | CjsAliasUseFlags::DEFAULT_CALL)
          {
            let mut scc_calls = Vec::<&'ast str>::new();
            let mut overflowed = false;
            let mut push_names = |names: &[&'ast str]| -> bool {
              for &name in names {
                if !scc_calls.contains(&name) {
                  if scc_calls.len() >= MAX_STATIC_ALIAS_CALL_NAMES {
                    return true;
                  }
                  scc_calls.push(name);
                }
              }
              false
            };
            'scc_calls: for &u in &scc {
              if let Some(direct) = aliases.static_call_names.get(&u)
                && push_names(direct)
              {
                overflowed = true;
                break;
              }
              for &(w, _) in aliases.edges.get(&u).map_or(&[][..], Vec::as_slice) {
                if let Some(child_calls) = calls.get(&w)
                  && push_names(child_calls)
                {
                  overflowed = true;
                  break 'scc_calls;
                }
              }
            }
            if overflowed {
              scc_flags |= CjsAliasUseFlags::COMPUTED_CALL;
            } else if !scc_calls.is_empty() {
              if scc.len() == 1 {
                calls.insert(scc[0], scc_calls);
              } else {
                for &u in &scc {
                  calls.insert(u, scc_calls.clone());
                }
              }
            }
          }
          for u in scc {
            summaries.insert(u, scc_flags);
          }
        }
      }
    }
  }
  (summaries, call_summaries)
}

fn to_importer_symbol_flags(use_flags: CjsAliasUseFlags, is_namespace: bool) -> SymbolRefFlags {
  let mut flags = SymbolRefFlags::empty();
  let has_write = if is_namespace {
    use_flags.intersects(CjsAliasUseFlags::DEFAULT_WRITE | CjsAliasUseFlags::COMPUTED_MEMBER_WRITE)
  } else {
    use_flags.intersects(
      CjsAliasUseFlags::WRITE
        | CjsAliasUseFlags::DEFAULT_WRITE
        | CjsAliasUseFlags::COMPUTED_MEMBER_WRITE,
    )
  };
  if has_write {
    flags.insert(SymbolRefFlags::HasComputedMemberWrite);
  }
  if use_flags.intersects(CjsAliasUseFlags::COMPUTED_CALL | CjsAliasUseFlags::DEFAULT_CALL) {
    flags.insert(SymbolRefFlags::HasComputedMemberCall);
  }
  let has_escape = if is_namespace {
    use_flags.intersects(
      CjsAliasUseFlags::ESCAPE
        | CjsAliasUseFlags::DEFAULT_ESCAPE
        | CjsAliasUseFlags::OBJECT_DESTRUCTURE
        | CjsAliasUseFlags::OBJECT_ASSIGN_SOURCE,
    )
  } else {
    use_flags.intersects(
      CjsAliasUseFlags::ESCAPE
        | CjsAliasUseFlags::OBJECT_DESTRUCTURE
        | CjsAliasUseFlags::OBJECT_ASSIGN_SOURCE,
    )
  };
  if has_escape {
    flags.insert(SymbolRefFlags::CjsObjectEscapes);
  }
  flags
}

fn to_member_cjs_flags(use_flags: CjsAliasUseFlags) -> CjsMemberUseFlags {
  let mut flags = CjsMemberUseFlags::empty();
  if use_flags.contains(CjsAliasUseFlags::WRITE) {
    flags.insert(CjsMemberUseFlags::WRITE);
  }
  if use_flags.contains(CjsAliasUseFlags::DEFAULT_WRITE) {
    flags.insert(CjsMemberUseFlags::DEFAULT_WRITE);
  }
  if use_flags.contains(CjsAliasUseFlags::COMPUTED_MEMBER_WRITE) {
    flags.insert(CjsMemberUseFlags::COMPUTED_MEMBER_WRITE);
  }
  if use_flags.intersects(CjsAliasUseFlags::COMPUTED_CALL | CjsAliasUseFlags::DEFAULT_CALL) {
    flags.insert(CjsMemberUseFlags::CALL);
  }
  if use_flags.intersects(
    CjsAliasUseFlags::ESCAPE
      | CjsAliasUseFlags::OBJECT_DESTRUCTURE
      | CjsAliasUseFlags::OBJECT_ASSIGN_SOURCE,
  ) {
    flags.insert(CjsMemberUseFlags::ESCAPE);
  }
  if use_flags.contains(CjsAliasUseFlags::DEFAULT_ESCAPE) {
    flags.insert(CjsMemberUseFlags::DEFAULT_ESCAPE);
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
