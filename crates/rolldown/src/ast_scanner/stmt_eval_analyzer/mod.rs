use std::cell::Cell;
use std::ops::{BitOr, BitOrAssign};

use bitflags::bitflags;
use oxc::allocator::Allocator;
use oxc::ast::ast::{
  self, Argument, AssignmentTarget, BinaryOperator, BindingPattern, CallExpression, ChainElement,
  Expression, IdentifierReference, LogicalOperator, SpreadElement, UnaryOperator,
  VariableDeclarationKind,
};
use oxc::ast::builder::AstBuilder;
use oxc::ast::match_member_expression;
use oxc::ast_visit::{VisitJs, walk_js};
use oxc::semantic::{NodeId, ReferenceId, ScopeFlags, SymbolId};
use oxc::span::SPAN;
use oxc::transformer::EngineTargets;
use oxc_ecmascript::side_effects::{
  MayHaveSideEffects, MayHaveSideEffectsContext, PropertyReadSideEffects,
};
use oxc_ecmascript::{DetermineValueType, GlobalContext, ToBoolean, ValueType};
use rolldown_common::{
  AstScopes, ConstExportMeta, ConstantValue, FlatOptions, SharedNormalizedBundlerOptions,
  StmtEvalFlags,
};
use rolldown_ecmascript_utils::ExpressionExt;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::utils;

mod unused_require_result;

pub use unused_require_result::retain_require_callees_with_unused_result;

bitflags! {
    #[derive(Debug, PartialEq, Eq, Clone, Copy, Default)]
    /// Reasons that make an otherwise side-effect-free statement sensitive to execution order.
    struct StmtOrderSensitiveReasons: u8 {
        /// Reads from an unresolved global or a member chain rooted at one.
        const GlobalVarAccess = 1;
        /// A call/new/tagged-template expression was treated as pure by an annotation or
        /// cross-module analysis. Only the strict top-level statement walk additionally sets it
        /// for `manualPureFunctions` forms; the regular analyzer and the class-mode collector
        /// deliberately do not.
        const PureAnnotation = 1 << 1;
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, Default)]
/// Evaluation facts for a statement.
///
/// `tree_shaking_flags` answers whether the statement must be retained. `is_order_sensitive`
/// combines unknown tree-shaking side effects with order-sensitive reasons to answer whether the
/// statement's relative execution timing matters.
pub struct StmtEvalFacts {
  tree_shaking_flags: StmtEvalFlags,
  order_sensitive_reasons: StmtOrderSensitiveReasons,
}

impl StmtEvalFacts {
  #[inline]
  fn from_tree_shaking_flags(tree_shaking_flags: StmtEvalFlags) -> Self {
    Self { tree_shaking_flags, order_sensitive_reasons: StmtOrderSensitiveReasons::empty() }
  }

  #[inline]
  fn from_tree_shaking_side_effect(has_side_effect: bool) -> Self {
    Self::from_tree_shaking_flags(has_side_effect.into())
  }

  #[inline]
  fn from_unknown_side_effect() -> Self {
    Self::from_tree_shaking_flags(StmtEvalFlags::UnknownSideEffect)
  }

  #[inline]
  pub fn tree_shaking_flags(&self) -> StmtEvalFlags {
    self.tree_shaking_flags
  }

  #[inline]
  fn set_order_sensitive_reason(&mut self, reason: StmtOrderSensitiveReasons, value: bool) {
    self.order_sensitive_reasons.set(reason, value);
  }

  #[inline]
  fn has_order_sensitive_reason(&self, reason: StmtOrderSensitiveReasons) -> bool {
    self.order_sensitive_reasons.contains(reason)
  }

  #[inline]
  fn without_unknown_side_effect(mut self) -> Self {
    self.tree_shaking_flags.remove(StmtEvalFlags::UnknownSideEffect);
    self
  }

  #[inline]
  fn has_side_effect_for_tree_shaking(&self) -> bool {
    self.tree_shaking_flags.has_side_effect_for_tree_shaking()
  }

  /// Whether the statement is kept even when nothing uses it. Tree shaking can drop a statement
  /// whose only flag is `PureCjs` with an unused CommonJS export, so the analysis stops looking
  /// for more side effects only at `UnknownSideEffect`.
  #[inline]
  fn has_unknown_side_effect(&self) -> bool {
    self.tree_shaking_flags.contains(StmtEvalFlags::UnknownSideEffect)
  }

  #[inline]
  pub fn is_order_sensitive(&self) -> bool {
    // `UnknownSideEffect` is stored in the tree-shaking channel, but unknown runtime work is
    // inherently order-sensitive. `PureCjs` remains tree-shaking-only.
    self.tree_shaking_flags.contains(StmtEvalFlags::UnknownSideEffect)
      || !self.order_sensitive_reasons.is_empty()
  }
}

impl BitOr for StmtEvalFacts {
  type Output = Self;

  fn bitor(self, rhs: Self) -> Self::Output {
    Self {
      tree_shaking_flags: self.tree_shaking_flags | rhs.tree_shaking_flags,
      order_sensitive_reasons: self.order_sensitive_reasons | rhs.order_sensitive_reasons,
    }
  }
}

impl BitOrAssign for StmtEvalFacts {
  fn bitor_assign(&mut self, rhs: Self) {
    self.tree_shaking_flags |= rhs.tree_shaking_flags;
    self.order_sensitive_reasons |= rhs.order_sensitive_reasons;
  }
}

/// The constant value behind a symbol, for oxc's value and type hooks.
///
/// Without it, oxc treats every identifier as `Undetermined`, so `60 * SECOND` and `` `${NAME}` ``
/// stay possible `valueOf()` or `toString()` calls even when `SECOND` and `NAME` are constants
/// (#10817).
///
/// The value must hold when the analyzed statement runs. The analyzer asks only for `const` and
/// import bindings: direct `eval` can change a `let` or `var`, and a hoisted `var` initializer does
/// not always run. An implementation must also refuse a `const` that is still in its TDZ.
pub trait ConstantSymbolLookup {
  fn constant_value(&self, symbol_id: SymbolId) -> Option<&ConstantValue>;
}

/// The scanner adds its module-local constants in statement order, so a statement sees only the
/// constants declared before it.
impl ConstantSymbolLookup for FxHashMap<SymbolId, ConstExportMeta> {
  fn constant_value(&self, symbol_id: SymbolId) -> Option<&ConstantValue> {
    self.get(&symbol_id).map(|meta| &meta.value)
  }
}

/// Collect facts about evaluating a statement.
///
/// The returned facts keep tree-shaking side effects separate from order-sensitive reasons.
pub struct StmtEvalAnalyzer<'a> {
  scope: &'a AstScopes,
  options: &'a SharedNormalizedBundlerOptions,
  flat_options: FlatOptions,
  /// Cross-module optimization: node IDs of call expressions to known-pure functions.
  side_effect_free_call_expr_node_ids: Option<&'a FxHashSet<NodeId>>,
  pure_callee_node_ids: Option<&'a FxHashSet<NodeId>>,
  /// Symbol IDs of namespace imports (`import * as ns from '...'`).
  /// Property reads on ES module namespace objects are guaranteed side-effect-free
  /// because namespace objects are frozen/sealed by spec with no getters.
  namespace_object_symbol_ids: Option<&'a FxHashSet<SymbolId>>,
  /// The namespaces of `import defer * as ns`, when a property read of them is not pure: the read
  /// evaluates the deferred module. See [`Self::with_deferred_namespaces`].
  deferred_namespace_symbol_ids: Option<&'a FxHashSet<SymbolId>>,
  /// The constant values of bindings. See [`ConstantSymbolLookup`].
  constant_symbols: Option<&'a dyn ConstantSymbolLookup>,
  /// Node IDs of the `require` callees of the calls that have an import record. See
  /// [`Self::with_resolved_require_callees`].
  resolved_require_callee_ids: &'a [NodeId],
  /// Whether the analysis of the current statement read a value from `constant_symbols`.
  read_constant: Cell<bool>,
  /// `false` while [`Self::analyze_stmt`] analyzes a statement again without constants.
  use_constants: Cell<bool>,
  /// Whether a top-level `return` ends the module, as it does in CommonJS. `false` for an ES module:
  /// the parser accepts a top-level `return` there, but an output chunk that keeps one fails to parse.
  top_level_return_ends_module: bool,
}

impl<'a> StmtEvalAnalyzer<'a> {
  pub fn new(
    scope: &'a AstScopes,
    flat_options: FlatOptions,
    options: &'a SharedNormalizedBundlerOptions,
    side_effect_free_call_expr_node_ids: Option<&'a FxHashSet<NodeId>>,
    namespace_object_symbol_ids: Option<&'a FxHashSet<SymbolId>>,
    constant_symbols: Option<&'a dyn ConstantSymbolLookup>,
  ) -> Self {
    Self {
      scope,
      options,
      flat_options,
      side_effect_free_call_expr_node_ids,
      pure_callee_node_ids: None,
      namespace_object_symbol_ids,
      deferred_namespace_symbol_ids: None,
      constant_symbols,
      resolved_require_callee_ids: &[],
      read_constant: Cell::new(false),
      use_constants: Cell::new(true),
      top_level_return_ends_module: true,
    }
  }

  /// Treats each `require()` call whose callee is in `callee_ids` as side-effect free. Such a call
  /// runs the required module, and the link stage keeps the statement when that module has side
  /// effects. Oxc asks [`MayHaveSideEffectsContext::manual_pure_functions`] about each callee, so
  /// a call inside a member read or a sequence is side-effect free too.
  /// See internal-docs/commonjs-require-tracking/implementation.md.
  #[must_use]
  pub fn with_resolved_require_callees(mut self, callee_ids: &'a [NodeId]) -> Self {
    self.resolved_require_callee_ids = callee_ids;
    self
  }

  #[must_use]
  pub fn with_top_level_return_ends_module(mut self, value: bool) -> Self {
    self.top_level_return_ends_module = value;
    self
  }

  #[must_use]
  pub fn with_pure_callees(mut self, node_ids: &'a FxHashSet<NodeId>) -> Self {
    self.pure_callee_node_ids = Some(node_ids);
    self
  }

  /// A property read of one of these namespaces is not pure, also when the namespace is in
  /// `namespace_object_symbol_ids`. Use it for the namespaces of `import defer * as ns` in a build
  /// that keeps the deferral.
  #[must_use]
  pub fn with_deferred_namespaces(mut self, ids: &'a FxHashSet<SymbolId>) -> Self {
    self.deferred_namespace_symbol_ids = Some(ids);
    self
  }

  fn constant_value_for_reference_id(
    &self,
    reference_id: ReferenceId,
  ) -> Option<&'a ConstantValue> {
    if !self.use_constants.get() {
      return None;
    }
    let symbol_id = self.scope.symbol_id_for(reference_id)?;
    // Only a `const` cannot change behind the static analysis. The lookup checks the canonical
    // declaration of an import.
    let flags = self.scope.scoping().symbol_flags(symbol_id);
    if !(flags.is_const_variable() || flags.is_import()) {
      return None;
    }
    let value = self.constant_symbols?.constant_value(symbol_id);
    if value.is_some() {
      self.read_constant.set(true);
    }
    value
  }

  /// The truthiness of a test that reads a constant from `constant_symbols`, as in `if (DEV)` or
  /// `!DEV && warn()`. The analysis then skips the branch that never runs, like Rollup's
  /// `IfStatement.hasEffects`.
  fn known_truthiness(&self, test: &Expression) -> Option<bool> {
    match test.without_parentheses() {
      Expression::Identifier(ident) => {
        let value = self.constant_value_for_reference_id(ident.reference_id.get()?)?;
        oxc_ecmascript::ConstantValue::from(value).to_boolean(self)
      }
      Expression::UnaryExpression(unary) if unary.operator == UnaryOperator::LogicalNot => {
        self.known_truthiness(&unary.argument).map(|value| !value)
      }
      _ => None,
    }
  }

  /// Check if a call expression has been marked pure by cross-module optimization.
  fn is_call_expr_marked_pure(&self, expr: &CallExpression) -> bool {
    self.side_effect_free_call_expr_node_ids.is_some_and(|set| set.contains(&expr.node_id()))
  }

  #[inline]
  fn is_unresolved_reference(&self, ident_ref: &IdentifierReference) -> bool {
    ident_ref.reference_id.get().is_some_and(|ref_id| self.scope.is_unresolved(ref_id))
  }

  /// Walk a member expression chain to find whether the root is an unresolved global.
  fn is_member_expr_root_global(&self, expr: &ast::MemberExpression) -> bool {
    let mut cur = expr.object();
    loop {
      match cur.get_inner_expression() {
        Expression::StaticMemberExpression(e) => cur = &e.object,
        Expression::ComputedMemberExpression(e) => cur = &e.object,
        Expression::ChainExpression(chain) => match &chain.expression {
          ChainElement::StaticMemberExpression(e) => cur = &e.object,
          ChainElement::ComputedMemberExpression(e) => cur = &e.object,
          _ => return false,
        },
        Expression::Identifier(ident) => return self.is_unresolved_reference(ident),
        _ => return false,
      }
    }
  }

  /// Whether `callee` is a global or a member of one, such as `Uint8Array` or `String.raw`.
  fn is_global_callee(&self, callee: &Expression) -> bool {
    match callee.get_inner_expression() {
      Expression::Identifier(ident) => self.is_unresolved_reference(ident),
      expr @ match_member_expression!(Expression) => {
        self.is_member_expr_root_global(expr.to_member_expression())
      }
      _ => false,
    }
  }

  /// Static property name of a member expression (`a.b`, `a['b']`, `` a[`b`] ``), matching Oxc's
  /// static-property rules. Excludes private fields (`#b`) and dynamic computed keys (`a[expr]`).
  fn static_member_property_name<'b>(
    member_expr: &'b ast::MemberExpression<'b>,
  ) -> Option<&'b str> {
    match member_expr {
      ast::MemberExpression::StaticMemberExpression(e) => Some(e.property.name.as_str()),
      ast::MemberExpression::ComputedMemberExpression(e) => match &e.expression {
        Expression::StringLiteral(s) => s.value.as_str(),
        Expression::TemplateLiteral(t) => t.single_quasi().and_then(oxc_str::JSStr::as_str),
        _ => None,
      },
      ast::MemberExpression::PrivateFieldExpression(_) => None,
    }
  }

  /// Whether `expr` refers to the unresolved global object `globalThis` (or `globalThis.globalThis...`).
  fn is_unresolved_global_this(&self, expr: &Expression) -> bool {
    match expr.get_inner_expression() {
      Expression::Identifier(ident) => {
        ident.name == "globalThis" && self.is_unresolved_reference(ident)
      }
      expr @ match_member_expression!(Expression) => {
        let member = expr.to_member_expression();
        Self::static_member_property_name(member) == Some("globalThis")
          && self.is_unresolved_global_this(member.object())
      }
      Expression::ChainExpression(chain) => match &chain.expression {
        match_member_expression!(ChainElement) => {
          let member = chain.expression.to_member_expression();
          Self::static_member_property_name(member) == Some("globalThis")
            && self.is_unresolved_global_this(member.object())
        }
        _ => false,
      },
      _ => false,
    }
  }

  /// Whether `member_expr` reads a known global identifier or known global property through the
  /// unresolved `globalThis` object (e.g. `globalThis.File`, `globalThis.Array.isArray`,
  /// `globalThis.Object.prototype.hasOwnProperty`).
  ///
  /// Delegates to Oxc's own `MayHaveSideEffects` tables after peeling leading `globalThis.` so
  /// this stays in sync with bare global lookups (`File`, `Array.isArray`, ...) while keeping
  /// unknown properties such as `globalThis.customGetter` conservatively side-effectful.
  fn is_known_global_this_member_access(&self, member_expr: &ast::MemberExpression) -> bool {
    let Some(prop) = Self::static_member_property_name(member_expr) else {
      return false;
    };
    let obj = member_expr.object().get_inner_expression();

    // 1-level: `globalThis.File`, `globalThis.RegExp`, `globalThis.undefined`, ...
    if self.is_unresolved_global_this(obj) {
      let allocator = Allocator::default();
      let ast_builder = AstBuilder::new(&allocator);
      let ident = IdentifierReference::new(SPAN, prop, &ast_builder);
      return !ident.may_have_side_effects(&KnownGlobalProbeContext);
    }

    // 2-level: `globalThis.Array.isArray`, `globalThis.Math.PI`, `globalThis.Number.MAX_SAFE_INTEGER`, ...
    let Some(parent_member) = obj.as_member_expression() else {
      return false;
    };
    let Some(parent_prop) = Self::static_member_property_name(parent_member) else {
      return false;
    };
    let parent_obj = parent_member.object().get_inner_expression();
    if self.is_unresolved_global_this(parent_obj) {
      let allocator = Allocator::with_capacity(256);
      let ast_builder = AstBuilder::new(&allocator);
      let member = ast::StaticMemberExpression::new(
        SPAN,
        Expression::new_identifier(SPAN, parent_prop, &ast_builder),
        ast::IdentifierName::new(SPAN, prop, &ast_builder),
        false,
        &ast_builder,
      );
      return !member.may_have_side_effects(&KnownGlobalProbeContext);
    }

    // 3-level: `globalThis.Object.prototype.hasOwnProperty`, `globalThis.Array.prototype.indexOf`, ...
    let Some(grandparent_member) = parent_obj.as_member_expression() else {
      return false;
    };
    let Some(grandparent_prop) = Self::static_member_property_name(grandparent_member) else {
      return false;
    };
    if self.is_unresolved_global_this(grandparent_member.object()) {
      let allocator = Allocator::with_capacity(256);
      let ast_builder = AstBuilder::new(&allocator);
      let inner = Expression::new_static_member_expression(
        SPAN,
        Expression::new_identifier(SPAN, grandparent_prop, &ast_builder),
        ast::IdentifierName::new(SPAN, parent_prop, &ast_builder),
        false,
        &ast_builder,
      );
      let member = ast::StaticMemberExpression::new(
        SPAN,
        inner,
        ast::IdentifierName::new(SPAN, prop, &ast_builder),
        false,
        &ast_builder,
      );
      return !member.may_have_side_effects(&KnownGlobalProbeContext);
    }

    false
  }

  /// Check if the member expression's direct object is an ES module namespace import.
  /// ES module namespace objects are frozen/sealed by spec — property reads on them
  /// can never have side effects (no getters possible).
  fn is_namespace_member_access(&self, member_expr: &ast::MemberExpression) -> Option<bool> {
    if matches!(member_expr, ast::MemberExpression::PrivateFieldExpression(_)) {
      return Some(false);
    }
    let namespace_ids = self.namespace_object_symbol_ids?;
    let ident = member_expr.object().get_inner_expression().as_identifier()?;
    let ref_id = ident.reference_id.get()?;
    let symbol_id = self.scope.symbol_id_for(ref_id)?;
    Some(
      namespace_ids.contains(&symbol_id)
        && !self.deferred_namespace_symbol_ids.is_some_and(|ids| ids.contains(&symbol_id)),
    )
  }

  /// `import.meta.url` is a spec-defined side-effect-free property read, and
  /// `import.meta.ROLLDOWN_FILE_URL_<referenceId>` is a placeholder the finalizer rewrites into a
  /// `new URL(...)` expression. Other accesses like `import.meta.hot.accept()` may have side effects.
  fn is_side_effect_free_import_meta_access(member_expr: &ast::MemberExpression) -> bool {
    let Expression::ImportMeta(_) = member_expr.object() else {
      return false;
    };
    member_expr.static_property_name().is_some_and(|name| {
      name == "url" || name.as_str().is_some_and(utils::file_url::starts_with_file_url_prefix)
    })
  }

  fn analyze_member_expr(&self, member_expr: &ast::MemberExpression) -> StmtEvalFacts {
    if self.is_expr_manual_pure_functions(member_expr.object()) {
      let mut facts = self.analyze_eager_chain_children(member_expr.object());
      if let ast::MemberExpression::ComputedMemberExpression(expr) = member_expr {
        facts |= self.analyze_expr(&expr.expression);
      }
      return facts;
    }
    // ES module namespace objects are frozen/sealed by spec — property reads
    // on them are guaranteed side-effect-free. A computed key is still evaluated,
    // though, and may have its own side effects (e.g. `ns[foo()]`).
    if self.is_namespace_member_access(member_expr) == Some(true) {
      return match member_expr {
        ast::MemberExpression::ComputedMemberExpression(e) => self.analyze_expr(&e.expression),
        _ => StmtEvalFacts::default(),
      };
    }
    if Self::is_side_effect_free_import_meta_access(member_expr) {
      return StmtEvalFacts::default();
    }
    let is_global = self.is_member_expr_root_global(member_expr);
    let has_side_effect = member_expr.may_have_side_effects(self)
      && !(is_global && self.is_known_global_this_member_access(member_expr));
    let mut facts = StmtEvalFacts::from_tree_shaking_side_effect(has_side_effect);
    facts.set_order_sensitive_reason(StmtOrderSensitiveReasons::GlobalVarAccess, is_global);
    facts
  }

  fn analyze_eager_chain_children(&self, expr: &Expression) -> StmtEvalFacts {
    let mut facts = StmtEvalFacts::default();
    for_each_eager_chain_child(expr, |child| {
      facts |= match child {
        EagerChild::Expr(expr) => self.analyze_expr(expr),
        EagerChild::Spread(spread) => self.analyze_spread_argument(spread),
      };
    });
    facts
  }

  /// Analyze a `...operand` spread argument with its runtime semantics: `operand` is evaluated and
  /// then iterated. Iterating an array, string, or template literal runs only built-in iterators,
  /// so the only effects are those of evaluating `operand` — which [`Self::analyze_expr`], gated on
  /// oxc, already captures (including a nested spread such as `...[...x]`). Any other operand may
  /// run a user-defined `Symbol.iterator` when spread, so it stays conservatively unknown. Mirrors
  /// oxc's `Argument::may_have_side_effects` spread handling.
  fn analyze_spread_argument(&self, spread: &SpreadElement) -> StmtEvalFacts {
    match &spread.argument {
      Expression::ArrayExpression(_)
      | Expression::StringLiteral(_)
      | Expression::TemplateLiteral(_) => self.analyze_expr(&spread.argument),
      _ => StmtEvalFacts::from_unknown_side_effect(),
    }
  }

  /// Analyze a member-like write target after Oxc has determined the full write is side-effect-free.
  /// Writing to a property of an unresolved global still mutates shared state for tree shaking.
  fn analyze_side_effect_free_write_target(
    &self,
    target: &ast::SimpleAssignmentTarget,
  ) -> StmtEvalFacts {
    let object_detail = match target {
      ast::SimpleAssignmentTarget::StaticMemberExpression(e) => self.analyze_expr(&e.object),
      ast::SimpleAssignmentTarget::ComputedMemberExpression(e) => {
        self.analyze_expr(&e.object) | self.analyze_expr(&e.expression)
      }
      ast::SimpleAssignmentTarget::PrivateFieldExpression(e) => self.analyze_expr(&e.object),
      _ => return StmtEvalFacts::default(),
    };
    if object_detail.has_order_sensitive_reason(StmtOrderSensitiveReasons::GlobalVarAccess) {
      object_detail | StmtEvalFacts::from_unknown_side_effect()
    } else {
      object_detail
    }
  }

  fn analyze_call_expr(&self, expr: &CallExpression) -> StmtEvalFacts {
    let is_pure_annotated =
      !self.flat_options.ignore_annotations() && (expr.pure || self.is_call_expr_marked_pure(expr));

    // For pure-annotated calls, the call itself is side-effect-free.
    // We check args via Rolldown's analyzer (not Oxc's) because Rolldown has
    // bundler-specific overrides (e.g. namespace reads, `import.meta.url`,
    // `globalThis.<KnownGlobal>`). Oxc's pure-call handling would still check
    // args via its own `may_have_side_effects`, which doesn't know about them.
    let has_side_effect = if is_pure_annotated { false } else { expr.may_have_side_effects(self) };

    let is_global_call = !has_side_effect
      && matches!(&expr.callee, Expression::Identifier(id) if self.is_unresolved_reference(id));

    let mut facts = StmtEvalFacts::from_tree_shaking_side_effect(has_side_effect);
    facts.set_order_sensitive_reason(StmtOrderSensitiveReasons::PureAnnotation, is_pure_annotated);
    facts.set_order_sensitive_reason(StmtOrderSensitiveReasons::GlobalVarAccess, is_global_call);

    if !has_side_effect {
      // The call itself is known pure/safe; keep the callee's order-sensitive reasons while
      // discarding its unknown side-effect marker.
      facts |= self.analyze_expr(&expr.callee).without_unknown_side_effect();

      if is_pure_annotated {
        for arg in &expr.arguments {
          facts |= match arg {
            Argument::SpreadElement(spread) => self.analyze_spread_argument(spread),
            _ => self.analyze_expr(arg.to_expression()),
          };
          if facts.has_unknown_side_effect() {
            break;
          }
        }
      } else {
        // Oxc already verified args are side-effect-free; keep their order-sensitive reasons while
        // discarding unknown side-effect markers from this side-effect-free call.
        for arg in &expr.arguments {
          if let Argument::SpreadElement(_) = arg {
            break;
          }
          facts |= self.analyze_expr(arg.to_expression()).without_unknown_side_effect();
        }
      }
    }
    facts
  }

  fn is_expr_manual_pure_functions(&self, expr: &Expression) -> bool {
    if self.flat_options.is_manual_pure_functions_empty() {
      return false;
    }
    let manual_pure_functions = self.options.treeshake.manual_pure_functions().unwrap();
    chain_root_ident(expr).is_some_and(|first| manual_pure_functions.contains(first))
  }

  /// Analyze an object literal directly through Rolldown's analyzer so bundler-specific
  /// side-effect-free subexpressions (ESM namespace reads, `import.meta.url`,
  /// `globalThis.<KnownGlobal>`, cross-module pure calls) are preserved inside nested objects
  /// while keeping Oxc's exact semantics for computed keys, getters, and object spreads.
  fn analyze_object_expr(
    &self,
    obj: &ast::ObjectExpression,
    reject_getters: bool,
  ) -> StmtEvalFacts {
    let mut facts = StmtEvalFacts::default();
    for prop in &obj.properties {
      facts |= match prop {
        ast::ObjectPropertyKind::ObjectProperty(p) => {
          let mut prop_facts =
            p.key.as_expression().map(|key| self.analyze_expr(key)).unwrap_or_default();
          if !prop_facts.has_unknown_side_effect() {
            prop_facts |= self.analyze_expr(&p.value);
          }
          prop_facts
        }
        ast::ObjectPropertyKind::MethodProperty(m) => {
          if reject_getters && m.kind == ast::ObjectMethodKind::Get {
            StmtEvalFacts::from_unknown_side_effect()
          } else {
            m.key.as_expression().map(|key| self.analyze_expr(key)).unwrap_or_default()
          }
        }
        ast::ObjectPropertyKind::SpreadProperty(s) => self.analyze_object_spread(s),
      };
      if facts.has_unknown_side_effect() {
        break;
      }
    }
    facts
  }

  /// Analyze `{ ...operand }`, matching Oxc's `ObjectPropertyKind::SpreadProperty` rules while
  /// routing safe subexpressions through [`Self::analyze_expr`].
  fn analyze_object_spread(&self, spread: &SpreadElement) -> StmtEvalFacts {
    if !self.flat_options.property_read_side_effects() {
      return self.analyze_expr(&spread.argument);
    }
    match spread.argument.get_inner_expression() {
      Expression::ArrayExpression(_) | Expression::TemplateLiteral(_) => {
        self.analyze_expr(&spread.argument)
      }
      Expression::StringLiteral(_) => StmtEvalFacts::default(),
      Expression::ObjectExpression(obj) => self.analyze_object_expr(obj, true),
      _ => StmtEvalFacts::from_unknown_side_effect(),
    }
  }

  fn analyze_array_expr(&self, arr: &ast::ArrayExpression) -> StmtEvalFacts {
    let mut facts = StmtEvalFacts::default();
    for elem in &arr.elements {
      facts |= match elem {
        ast::ArrayExpressionElement::Elision(_) => continue,
        ast::ArrayExpressionElement::SpreadElement(s) => self.analyze_spread_argument(s),
        e => self.analyze_expr(e.to_expression()),
      };
      if facts.has_unknown_side_effect() {
        break;
      }
    }
    facts
  }

  fn analyze_sequence_expr(&self, seq: &ast::SequenceExpression) -> StmtEvalFacts {
    let mut facts = StmtEvalFacts::default();
    for expr in &seq.expressions {
      facts |= self.analyze_expr(expr);
      if facts.has_unknown_side_effect() {
        break;
      }
    }
    facts
  }

  fn analyze_expr(&self, expr: &Expression) -> StmtEvalFacts {
    // Peel transparent wrappers (`(x)`, `x as T`, `x satisfies T`, `x!`, `<T>x`, `x<T>`)
    // — they add no runtime semantics, so we recurse into the inner expression.
    let expr = expr.get_inner_expression();
    match expr {
      // --- Bundler-specific overrides (order-sensitive reasons or custom logic) ---
      oxc::ast::match_member_expression!(Expression) => {
        self.analyze_member_expr(expr.to_member_expression())
      }
      Expression::Identifier(ident) => self.analyze_identifier(ident),
      Expression::AssignmentExpression(assign_expr) => {
        // Bundler-specific: CJS `exports.foo = ...` must be checked before Oxc,
        // because Oxc would see a write to an unresolved global and return true.
        // A compound operator such as `+=` converts the old value and the new value, and a
        // conversion can call `valueOf` or `toString`. A logical operator converts nothing.
        if (assign_expr.operator.is_assign() || assign_expr.operator.is_logical())
          && let Some(write) = check_pure_cjs_export(self.scope, &assign_expr.left)
        {
          let mut facts = StmtEvalFacts::from_tree_shaking_flags(StmtEvalFlags::PureCjs)
            | self.analyze_expr(&assign_expr.right);
          if write == CjsExportWrite::ModuleExports {
            // The write reads the global `module`. The reason keeps the statement
            // order-sensitive, as it was when the write was an unknown side effect.
            facts.set_order_sensitive_reason(StmtOrderSensitiveReasons::GlobalVarAccess, true);
          }
          return facts;
        }
        if assign_expr.may_have_side_effects(self) {
          return StmtEvalFacts::from_unknown_side_effect();
        }
        self.analyze_side_effect_free_write_target(assign_expr.left.to_simple_assignment_target())
      }

      Expression::ChainExpression(chain_expr) => match &chain_expr.expression {
        ChainElement::CallExpression(call_expr) => self.analyze_call_expr(call_expr),
        ChainElement::TSNonNullExpression(ts_expr) => self.analyze_expr(&ts_expr.expression),
        match_member_expression!(ChainElement) => {
          self.analyze_member_expr(chain_expr.expression.to_member_expression())
        }
      },
      Expression::UpdateExpression(update_expr) => {
        if update_expr.may_have_side_effects(self) {
          return StmtEvalFacts::from_unknown_side_effect();
        }
        self.analyze_side_effect_free_write_target(&update_expr.argument)
      }
      Expression::NewExpression(expr) => {
        // Order sensitivity: marked with /*@__PURE__*/
        let is_pure_annotated = !self.flat_options.ignore_annotations() && expr.pure;

        let has_side_effect =
          if is_pure_annotated { false } else { expr.may_have_side_effects(self) };

        // Order sensitivity: constructor is a known global
        let is_global_constructor = !has_side_effect
          && matches!(&expr.callee, Expression::Identifier(id) if self.is_unresolved_reference(id));

        let mut facts = StmtEvalFacts::from_tree_shaking_side_effect(has_side_effect);
        facts.set_order_sensitive_reason(
          StmtOrderSensitiveReasons::GlobalVarAccess,
          is_global_constructor,
        );
        facts
          .set_order_sensitive_reason(StmtOrderSensitiveReasons::PureAnnotation, is_pure_annotated);

        if !has_side_effect {
          if is_pure_annotated {
            facts |= self.analyze_expr(&expr.callee).without_unknown_side_effect();
            for arg in &expr.arguments {
              facts |= match arg {
                Argument::SpreadElement(spread) => self.analyze_spread_argument(spread),
                _ => self.analyze_expr(arg.to_expression()),
              };
              if facts.has_unknown_side_effect() {
                break;
              }
            }
          } else {
            // Oxc already verified args are side-effect-free; keep their order-sensitive reasons while
            // discarding unknown side-effect markers from this side-effect-free constructor.
            for arg in &expr.arguments {
              if let Argument::SpreadElement(_) = arg {
                break;
              }
              facts |= self.analyze_expr(arg.to_expression()).without_unknown_side_effect();
            }
          }
        }
        facts
      }
      Expression::CallExpression(expr) => self.analyze_call_expr(expr),

      // Compound expressions whose own evaluation adds no extra side effects beyond their
      // children: analyze directly through `self` so bundler-specific overrides (namespace reads,
      // `import.meta.url`, `globalThis.<KnownGlobal>`, cross-module pure calls) and order-sensitive
      // reasons (`PureAnnotation`, `GlobalVarAccess`, see rolldown/rolldown#9425) both propagate.
      Expression::ObjectExpression(obj) => self.analyze_object_expr(obj, false),
      Expression::ArrayExpression(arr) => self.analyze_array_expr(arr),
      Expression::SequenceExpression(s) => self.analyze_sequence_expr(s),
      Expression::TemplateLiteral(t) => self.fold_compound(expr, &t.expressions),
      Expression::ConditionalExpression(c) => match self.known_truthiness(&c.test) {
        Some(true) => self.analyze_expr(&c.test) | self.analyze_expr(&c.consequent),
        Some(false) => self.analyze_expr(&c.test) | self.analyze_expr(&c.alternate),
        None => {
          let test = self.analyze_expr(&c.test);
          if test.has_unknown_side_effect() {
            return test;
          }
          let combined = test | self.analyze_expr(&c.consequent) | self.analyze_expr(&c.alternate);
          // Preserve Oxc's `typeof x === 'undefined' ? fallback : x` guard recognition.
          if combined.has_unknown_side_effect() && !expr.may_have_side_effects(self) {
            combined.without_unknown_side_effect()
          } else {
            combined
          }
        }
      },
      Expression::LogicalExpression(e) => {
        let short_circuits = match e.operator {
          LogicalOperator::And => self.known_truthiness(&e.left) == Some(false),
          LogicalOperator::Or => self.known_truthiness(&e.left) == Some(true),
          LogicalOperator::Coalesce => false,
        };
        if short_circuits {
          self.analyze_expr(&e.left)
        } else {
          let left = self.analyze_expr(&e.left);
          if left.has_unknown_side_effect() {
            return left;
          }
          let combined = left | self.analyze_expr(&e.right);
          // Preserve Oxc's `typeof x !== 'undefined' && x` / `typeof x === 'undefined' || x` guard.
          if combined.has_unknown_side_effect() && !expr.may_have_side_effects(self) {
            combined.without_unknown_side_effect()
          } else {
            combined
          }
        }
      }
      Expression::BinaryExpression(e) => match e.operator {
        BinaryOperator::Equality
        | BinaryOperator::Inequality
        | BinaryOperator::StrictEquality
        | BinaryOperator::StrictInequality
        | BinaryOperator::LessThan
        | BinaryOperator::LessEqualThan
        | BinaryOperator::GreaterThan
        | BinaryOperator::GreaterEqualThan => {
          let left = self.analyze_expr(&e.left);
          if left.has_unknown_side_effect() { left } else { left | self.analyze_expr(&e.right) }
        }
        _ => self.fold_compound(expr, [&e.left, &e.right]),
      },
      Expression::UnaryExpression(e) => match e.operator {
        UnaryOperator::Delete => StmtEvalFacts::from_unknown_side_effect(),
        UnaryOperator::Void | UnaryOperator::LogicalNot => self.analyze_expr(&e.argument),
        UnaryOperator::Typeof => {
          if matches!(&e.argument, Expression::Identifier(_)) {
            self.analyze_expr(&e.argument).without_unknown_side_effect()
          } else {
            self.analyze_expr(&e.argument)
          }
        }
        UnaryOperator::UnaryPlus | UnaryOperator::UnaryNegation | UnaryOperator::BitwiseNot => {
          self.fold_compound(expr, [&e.argument])
        }
      },

      // Class expressions: same definition-time order-sensitivity as class declarations (heritage,
      // computed keys, static initializers, static blocks, decorators). Method/instance bodies are
      // not evaluated here.
      Expression::ClassExpression(class) => {
        self.analyze_class_definition(expr.may_have_side_effects(self), class)
      }

      // Everything else: delegate entirely to Oxc.
      // Covers literals, function/arrow expressions (bodies not evaluated
      // here), await/import/yield (inherently side-effectful), tagged-template
      // (handled like a call by oxc; no `pure` flag), JSX, V8 intrinsics, etc.
      _ => StmtEvalFacts::from_tree_shaking_side_effect(expr.may_have_side_effects(self)),
    }
  }

  /// Gate-then-fold helper for transparent compound expressions: ask oxc
  /// whether the whole expression has any side effect (fast path, covers
  /// computed keys / spread reads / etc.), and if not, fold order-sensitive reasons
  /// (`PureAnnotation`, `GlobalVarAccess`) from the child expressions.
  ///
  /// Removing `UnknownSideEffect` is load-bearing: rolldown's analyzer can be
  /// more conservative than oxc for some sub-expressions (e.g. CJS-export
  /// assignments via [`check_pure_cjs_export`], or future bundler-specific
  /// overrides). Once oxc has certified the parent side-effect-free at the
  /// gate, we trust that judgment for the parent and strip any `UnknownSideEffect`
  /// that a child contributed; order-sensitive reasons should still propagate.
  fn fold_compound<'e>(
    &self,
    expr: &Expression,
    children: impl IntoIterator<Item = &'e Expression<'e>>,
  ) -> StmtEvalFacts {
    if expr.may_have_side_effects(self) {
      return StmtEvalFacts::from_unknown_side_effect();
    }
    let mut facts = StmtEvalFacts::default();
    for child in children {
      facts |= self.analyze_expr(child);
      if facts.has_side_effect_for_tree_shaking() {
        break;
      }
    }
    facts.without_unknown_side_effect()
  }

  fn analyze_var_decl(&self, var_decl: &ast::VariableDeclaration) -> StmtEvalFacts {
    match var_decl.kind {
      VariableDeclarationKind::AwaitUsing => StmtEvalFacts::from_unknown_side_effect(),
      VariableDeclarationKind::Using => self.analyze_using_declarators(&var_decl.declarations),
      _ => {
        let mut facts = StmtEvalFacts::default();
        for declarator in &var_decl.declarations {
          facts |= match &declarator.id {
            // Default values and computed keys run code even when property reads don't.
            BindingPattern::ObjectPattern(_) if declarator.id.may_have_side_effects(self) => {
              StmtEvalFacts::from_unknown_side_effect()
            }
            BindingPattern::ArrayPattern(pat)
              if pat.elements.iter().any(|p| {
                !matches!(
                  p,
                  ast::ArrayPatternElement::Elision(_)
                    | ast::ArrayPatternElement::BindingIdentifier(_)
                )
              }) || pat
                .rest
                .as_ref()
                .is_some_and(|rest| !matches!(rest.argument, BindingPattern::BindingIdentifier(_)))
                // Destructuring calls the iterator of the value, which can be any code. Only the
                // iterator of an array literal is known to be side-effect free.
                || (self.flat_options.property_read_side_effects()
                  && !matches!(declarator.init, Some(Expression::ArrayExpression(_)))) =>
            {
              StmtEvalFacts::from_unknown_side_effect()
            }
            _ => declarator.init.as_ref().map(|init| self.analyze_expr(init)).unwrap_or_default(),
          };
        }
        facts
      }
    }
  }

  /// Base facts for a `class` declaration/expression, plus its definition-time order-sensitive
  /// reasons. `has_side_effect` must be the caller's existing whole-class
  /// `may_have_side_effects` judgment so the tree-shaking channel stays byte-identical to what the
  /// delegate arms produced before; only when oxc certified the class side-effect-free do we look
  /// deeper, and then only to grow `order_sensitive_reasons`.
  fn analyze_class_definition(&self, has_side_effect: bool, class: &ast::Class) -> StmtEvalFacts {
    let mut facts = StmtEvalFacts::from_tree_shaking_side_effect(has_side_effect);
    if !has_side_effect {
      facts.order_sensitive_reasons |=
        EagerEvaluationOrderReasonCollector::collect_class(self, class);
    }
    facts
  }

  /// Add order-only facts from every expression that may run while evaluating this top-level
  /// statement. This deliberately does not reuse the tree-shaking walk: that walk may stop as soon
  /// as Oxc proves a surrounding call/member/binding operation pure, while strict order analysis
  /// still needs reads hidden behind that operation.
  ///
  /// The scanner only calls this for strict builds whose regular facts are not already
  /// order-sensitive. Keeping the entry point separate leaves the non-strict hot path,
  /// cross-module tree-shaking re-analysis, and `tree_shaking_flags` unchanged.
  pub(crate) fn add_top_level_eager_order_reasons(
    &self,
    stmt: &ast::Statement,
    facts: &mut StmtEvalFacts,
  ) {
    debug_assert!(!facts.is_order_sensitive());
    facts.order_sensitive_reasons |=
      EagerEvaluationOrderReasonCollector::collect_statement(self, stmt);
  }

  fn analyze_decl(&self, decl: &ast::Declaration) -> StmtEvalFacts {
    match decl {
      ast::Declaration::VariableDeclaration(var_decl) => self.analyze_var_decl(var_decl),
      // Class definition-time positions (heritage, computed keys, static initializers, static
      // blocks, decorators) can read a whitelisted global or carry a pure annotation, which makes
      // the class order-sensitive even when oxc reports no tree-shaking side effect. The delegate
      // catch-all below drops those reasons.
      ast::Declaration::ClassDeclaration(class) => {
        self.analyze_class_definition(decl.may_have_side_effects(self), class)
      }
      _ => StmtEvalFacts::from_tree_shaking_side_effect(decl.may_have_side_effects(self)),
    }
  }

  fn analyze_using_declarators(&self, declarators: &[ast::VariableDeclarator]) -> StmtEvalFacts {
    let mut facts = StmtEvalFacts::default();
    for decl in declarators {
      facts |= decl
        .init
        .as_ref()
        .map(|init| match init {
          Expression::NullLiteral(_) => StmtEvalFacts::default(),
          // Side effect detection of identifier is different with other position when as initialization of using declaration.
          // Global variable `undefined` is considered as side effect free.
          Expression::Identifier(id) => StmtEvalFacts::from_tree_shaking_side_effect(
            !(id.name == "undefined" && self.is_unresolved_reference(id)),
          ),
          Expression::UnaryExpression(expr) if matches!(expr.operator, UnaryOperator::Void) => {
            self.analyze_expr(&expr.argument)
          }
          _ => StmtEvalFacts::from_unknown_side_effect(),
        })
        .unwrap_or_default();
      if facts.has_unknown_side_effect() {
        break;
      }
    }
    facts
  }

  fn analyze_identifier(&self, ident_ref: &IdentifierReference) -> StmtEvalFacts {
    let is_global = self.is_unresolved_reference(ident_ref);
    // Delegate side-effect bool to Oxc (checks known globals, unknown_global_side_effects)
    let has_side_effect = ident_ref.may_have_side_effects(self);
    let mut facts = StmtEvalFacts::from_tree_shaking_side_effect(has_side_effect);
    facts.set_order_sensitive_reason(StmtOrderSensitiveReasons::GlobalVarAccess, is_global);
    facts
  }

  /// Bundler-specific: module declarations like import/export are treated
  /// differently than in generic JS analysis.
  /// - import/export-all/re-export: side-effect-free (bundler handles them)
  /// - export default: recurse into declaration
  /// - export named with source: side-effect-free
  fn analyze_module_declaration(&self, decl: &ast::ModuleDeclaration) -> StmtEvalFacts {
    match decl {
      ast::ModuleDeclaration::ExportAllDeclaration(_)
      | ast::ModuleDeclaration::ExportFromDeclaration(_)
      | ast::ModuleDeclaration::ExportNamedDeclaration(_)
      | ast::ModuleDeclaration::ImportDeclaration(_) => {
        // We consider `import ...` has no side effect. However, `import ...` might be rewritten to other statements by the bundler.
        // In that case, we will mark the statement as having side effect in link stage.
        StmtEvalFacts::default()
      }
      ast::ModuleDeclaration::ExportDefaultDeclaration(default_decl) => {
        use oxc::ast::ast::ExportDefaultDeclarationKind;
        match &default_decl.declaration {
          decl @ oxc::ast::match_expression!(ExportDefaultDeclarationKind) => {
            self.analyze_expr(decl.to_expression())
          }
          ast::ExportDefaultDeclarationKind::FunctionDeclaration(_) => StmtEvalFacts::default(),
          ast::ExportDefaultDeclarationKind::ClassDeclaration(class) => {
            // Same definition-time order-sensitivity as a plain class declaration.
            self.analyze_class_definition(class.may_have_side_effects(self), class)
          }
          ast::ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => {
            StmtEvalFacts::from_unknown_side_effect()
          }
        }
      }
      ast::ModuleDeclaration::ExportDeclaration(export_decl) => {
        self.analyze_decl(&export_decl.declaration)
      }
      ast::ModuleDeclaration::TSExportAssignment(_)
      | ast::ModuleDeclaration::TSNamespaceExportDeclaration(_) => {
        StmtEvalFacts::from_unknown_side_effect()
      }
    }
  }

  /// Collect facts about evaluating `stmt`.
  ///
  /// Some oxc rules trust a known type further than a coercion (see [`ConstantTrustFinder`]). If a
  /// constant made `stmt` side-effect free and `stmt` has such a construct, the facts come from a
  /// second analysis without constants.
  pub fn analyze_stmt(&self, stmt: &ast::Statement) -> StmtEvalFacts {
    self.read_constant.set(false);
    let facts = self.analyze_stmt_inner(stmt);
    if !self.read_constant.get()
      || facts.has_unknown_side_effect()
      || !ConstantTrustFinder::find(self, stmt)
    {
      return facts;
    }
    self.use_constants.set(false);
    let facts = self.analyze_stmt_inner(stmt);
    self.use_constants.set(true);
    facts
  }

  fn analyze_stmt_inner(&self, stmt: &ast::Statement) -> StmtEvalFacts {
    use oxc::ast::ast::Statement;
    match stmt {
      // Bundler-specific: module declarations
      oxc::ast::match_module_declaration!(Statement) => {
        self.analyze_module_declaration(stmt.to_module_declaration())
      }
      // Language-level: everything else
      oxc::ast::match_declaration!(Statement) => self.analyze_decl(stmt.to_declaration()),
      Statement::ExpressionStatement(expr) => self.analyze_expr(&expr.expression),
      Statement::BlockStatement(block) => self.analyze_block(block),
      Statement::DoWhileStatement(do_while) => {
        self.analyze_stmt_inner(&do_while.body) | self.analyze_expr(&do_while.test)
      }
      Statement::WhileStatement(while_stmt) => {
        self.analyze_expr(&while_stmt.test) | self.analyze_stmt_inner(&while_stmt.body)
      }
      Statement::IfStatement(if_stmt) => {
        let test = self.analyze_expr(&if_stmt.test);
        let consequent = || self.analyze_stmt_inner(&if_stmt.consequent);
        let alternate =
          || if_stmt.alternate.as_ref().map(|s| self.analyze_stmt_inner(s)).unwrap_or_default();
        match self.known_truthiness(&if_stmt.test) {
          Some(true) => test | consequent(),
          Some(false) => test | alternate(),
          None => test | consequent() | alternate(),
        }
      }
      // This walk never enters a function body, so every `return` here is a top-level `return`.
      // Dropping one that ends the module would run the statements after it.
      Statement::ReturnStatement(ret_stmt) => {
        ret_stmt.argument.as_ref().map(|expr| self.analyze_expr(expr)).unwrap_or_default()
          | StmtEvalFacts::from_tree_shaking_side_effect(self.top_level_return_ends_module)
      }
      Statement::LabeledStatement(labeled_stmt) => self.analyze_stmt_inner(&labeled_stmt.body),
      Statement::TryStatement(try_stmt) => {
        let mut facts = self.analyze_block(&try_stmt.block);
        facts |= try_stmt
          .handler
          .as_ref()
          .map(|handler| self.analyze_block(&handler.body))
          .unwrap_or_default();
        facts |= try_stmt
          .finalizer
          .as_ref()
          .map(|finalizer| self.analyze_block(finalizer))
          .unwrap_or_default();
        facts
      }
      Statement::SwitchStatement(switch_stmt) => {
        let mut facts = self.analyze_expr(&switch_stmt.discriminant);
        if facts.has_unknown_side_effect() {
          return facts;
        }
        'outer: for case in &switch_stmt.cases {
          facts |= case.test.as_ref().map(|expr| self.analyze_expr(expr)).unwrap_or_default();
          for stmt in &case.consequent {
            facts |= self.analyze_stmt_inner(stmt);
            if facts.has_unknown_side_effect() {
              break 'outer;
            }
          }
        }
        facts
      }
      // Everything else: delegate to Oxc.
      // This covers Empty, Continue, Break, Debugger, For/ForIn/ForOf, Throw, With.
      _ => StmtEvalFacts::from_tree_shaking_side_effect(stmt.may_have_side_effects(self)),
    }
  }

  fn analyze_block(&self, block: &ast::BlockStatement) -> StmtEvalFacts {
    let mut facts = StmtEvalFacts::default();
    for stmt in &block.body {
      facts |= self.analyze_stmt_inner(stmt);
      if facts.has_unknown_side_effect() {
        break;
      }
    }
    facts
  }
}

/// Collects order-sensitive reasons from expressions that run while a top-level statement is
/// evaluated. This is intentionally independent from `StmtEvalAnalyzer`'s tree-shaking walk: a
/// tree-shaking flag is enough for that walk to stop, but it must not hide a later global read or
/// pure call from order analysis. Function/method bodies and instance initializers remain deferred;
/// a directly invoked function literal is entered explicitly below.
struct EagerEvaluationOrderReasonCollector<'analyzer, 'ctx> {
  analyzer: &'analyzer StmtEvalAnalyzer<'ctx>,
  reasons: StmtOrderSensitiveReasons,
  extended_top_level_reasons: bool,
}

impl<'analyzer, 'ctx> EagerEvaluationOrderReasonCollector<'analyzer, 'ctx> {
  fn new(analyzer: &'analyzer StmtEvalAnalyzer<'ctx>, extended_top_level_reasons: bool) -> Self {
    Self { analyzer, reasons: StmtOrderSensitiveReasons::empty(), extended_top_level_reasons }
  }

  fn collect_statement(
    analyzer: &'analyzer StmtEvalAnalyzer<'ctx>,
    stmt: &ast::Statement,
  ) -> StmtOrderSensitiveReasons {
    let mut collector = Self::new(analyzer, true);
    collector.visit_statement(stmt);
    collector.reasons
  }

  fn collect_class(
    analyzer: &'analyzer StmtEvalAnalyzer<'ctx>,
    class: &ast::Class,
  ) -> StmtOrderSensitiveReasons {
    // Preserve the original class-definition collector outside the strict top-level statement
    // walk. The extended statement-level cases below are order metadata for strict builds only and
    // must not perturb non-strict analysis.
    let mut collector = Self::new(analyzer, false);
    collector.visit_class(class);
    collector.reasons
  }

  fn add_reason_if(&mut self, reason: StmtOrderSensitiveReasons, value: bool) {
    if value {
      self.reasons.insert(reason);
    }
  }

  /// Function and arrow bodies are normally deferred until call time. A directly invoked function
  /// literal is different: its parameters and non-generator body run immediately.
  fn visit_immediately_invoked_function(&mut self, callee: &Expression<'_>) {
    match callee.get_inner_expression() {
      Expression::FunctionExpression(function) => {
        self.visit_formal_parameters(&function.params);
        if !function.generator
          && let Some(body) = &function.body
        {
          self.visit_function_body(body);
        }
      }
      Expression::ArrowFunctionExpression(arrow) => {
        self.visit_formal_parameters(&arrow.params);
        self.visit_arrow_function_body(&arrow.body);
      }
      Expression::SequenceExpression(sequence) => {
        if let Some(last) = sequence.expressions.last() {
          self.visit_immediately_invoked_function(last);
        }
      }
      Expression::ConditionalExpression(conditional) if self.extended_top_level_reasons => {
        self.visit_immediately_invoked_function(&conditional.consequent);
        self.visit_immediately_invoked_function(&conditional.alternate);
      }
      Expression::LogicalExpression(logical) if self.extended_top_level_reasons => {
        self.visit_immediately_invoked_function(&logical.left);
        self.visit_immediately_invoked_function(&logical.right);
      }
      Expression::AssignmentExpression(assignment) if self.extended_top_level_reasons => {
        // `(x = fn)()` and `(x ??= fn)()` evaluate to a value that may be the RHS, which the
        // surrounding call/new/tag then runs.
        self.visit_immediately_invoked_function(&assignment.right);
      }
      Expression::ClassExpression(class) if self.extended_top_level_reasons => {
        // `new class { ... }()` runs the construction-time positions immediately. The
        // definition-time positions were already collected by the ordinary class walk.
        self.visit_constructed_class_positions(class);
      }
      _ => {}
    }
  }

  /// Construction-time positions of a directly `new`ed class literal: constructor parameters and
  /// body, plus non-static field and accessor initializers. Static positions and computed keys
  /// run at definition time and are covered by `visit_class_definition`.
  fn visit_constructed_class_positions(&mut self, class: &ast::Class<'_>) {
    for element in &class.body.body {
      match element {
        ast::ClassElement::MethodDefinition(method)
          if matches!(method.kind, ast::MethodDefinitionKind::Constructor) =>
        {
          self.visit_formal_parameters(&method.value.params);
          if let Some(body) = &method.value.body {
            self.visit_function_body(body);
          }
        }
        ast::ClassElement::PropertyDefinition(property) if !property.r#static => {
          if let Some(value) = &property.value {
            self.visit_expression(value);
          }
        }
        ast::ClassElement::AccessorProperty(accessor) if !accessor.r#static => {
          if let Some(value) = &accessor.value {
            self.visit_expression(value);
          }
        }
        _ => {}
      }
    }
  }

  fn visit_class_definition(&mut self, class: &ast::Class<'_>) {
    // Decorator expressions and the heritage expression are evaluated when the class is defined.
    for decorator in &class.decorators {
      self.visit_expression(&decorator.expression);
    }
    if let Some(super_class) = class.heritage_expression() {
      self.visit_expression(super_class);
    }

    for element in &class.body.body {
      match element {
        ast::ClassElement::StaticBlock(block) => {
          for stmt in &block.body {
            self.visit_statement(stmt);
          }
        }
        ast::ClassElement::MethodDefinition(method) => {
          for decorator in &method.decorators {
            self.visit_expression(&decorator.expression);
          }
          if let Some(key) = method.key.as_expression() {
            self.visit_expression(key);
          }
          // Method/getter/setter bodies run when invoked, not at definition time.
        }
        ast::ClassElement::PropertyDefinition(property) => {
          for decorator in &property.decorators {
            self.visit_expression(&decorator.expression);
          }
          if let Some(key) = property.key.as_expression() {
            self.visit_expression(key);
          }
          // Instance initializers run during construction; static initializers run now.
          if property.r#static
            && let Some(value) = &property.value
          {
            self.visit_expression(value);
          }
        }
        ast::ClassElement::AccessorProperty(accessor) => {
          for decorator in &accessor.decorators {
            self.visit_expression(&decorator.expression);
          }
          if let Some(key) = accessor.key.as_expression() {
            self.visit_expression(key);
          }
          if accessor.r#static
            && let Some(value) = &accessor.value
          {
            self.visit_expression(value);
          }
        }
        // Type-level construct, no runtime evaluation.
        ast::ClassElement::TSIndexSignature(_) => {}
      }
    }
  }
}

impl<'ast> VisitJs<'ast> for EagerEvaluationOrderReasonCollector<'_, '_> {
  fn visit_identifier_reference(&mut self, ident: &IdentifierReference<'ast>) {
    let is_global_read = ident.reference_id.get().is_some_and(|reference_id| {
      let reference = self.analyzer.scope.scoping().get_reference(reference_id);
      reference.symbol_id().is_none() && reference.is_read()
    });
    self.add_reason_if(StmtOrderSensitiveReasons::GlobalVarAccess, is_global_read);
  }

  fn visit_assignment_expression(&mut self, assignment: &ast::AssignmentExpression<'ast>) {
    // A plain CJS export write is tree-shaking-only. Its target must not become a global-read
    // reason, but its RHS still runs and may contain one. The target of `module.exports = ...`
    // reads the global `module`, so the walk visits it.
    if check_pure_cjs_export(self.analyzer.scope, &assignment.left)
      == Some(CjsExportWrite::ExportsProperty)
    {
      self.visit_expression(&assignment.right);
    } else {
      walk_js::walk_assignment_expression(self, assignment);
    }
  }

  fn visit_call_expression(&mut self, call: &CallExpression<'ast>) {
    let is_pure_annotated = !self.analyzer.flat_options.ignore_annotations()
      && (call.pure || self.analyzer.is_call_expr_marked_pure(call));
    let is_manual_pure =
      self.extended_top_level_reasons && self.analyzer.is_expr_manual_pure_functions(&call.callee);
    self.add_reason_if(
      StmtOrderSensitiveReasons::PureAnnotation,
      is_pure_annotated || is_manual_pure,
    );

    walk_js::walk_call_expression(self, call);
    self.visit_immediately_invoked_function(&call.callee);
  }

  fn visit_new_expression(&mut self, new_expr: &ast::NewExpression<'ast>) {
    self.add_reason_if(
      StmtOrderSensitiveReasons::PureAnnotation,
      (!self.analyzer.flat_options.ignore_annotations() && new_expr.pure)
        || (self.extended_top_level_reasons
          && self.analyzer.is_expr_manual_pure_functions(&new_expr.callee)),
    );
    walk_js::walk_new_expression(self, new_expr);
    self.visit_immediately_invoked_function(&new_expr.callee);
  }

  fn visit_tagged_template_expression(&mut self, tagged: &ast::TaggedTemplateExpression<'ast>) {
    self.add_reason_if(
      StmtOrderSensitiveReasons::PureAnnotation,
      self.extended_top_level_reasons && self.analyzer.is_expr_manual_pure_functions(&tagged.tag),
    );
    walk_js::walk_tagged_template_expression(self, tagged);
    // Evaluating the template calls a literal tag immediately. Gated so the legacy class-mode
    // collector, which never entered tag bodies, stays byte-identical for ordinary builds.
    if self.extended_top_level_reasons {
      self.visit_immediately_invoked_function(&tagged.tag);
    }
  }

  // Merely creating a function does not run its parameters or body.
  fn visit_function(&mut self, _function: &ast::Function<'ast>, _flags: ScopeFlags) {}

  fn visit_arrow_function_expression(&mut self, _arrow: &ast::ArrowFunctionExpression<'ast>) {}

  // A nested class has the same definition-time/deferred split as the outer class.
  fn visit_class(&mut self, class: &ast::Class<'ast>) {
    self.visit_class_definition(class);
  }
}

/// A CJS export write that the analyzer gives `PureCjs` instead of `UnknownSideEffect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CjsExportWrite {
  /// `exports.staticProp = ...`
  ExportsProperty,
  /// `module.exports = ...`. It writes only the `exports` slot of the module object.
  ModuleExports,
}

/// Bundler-specific: detect the `exports.staticProp = ...` and `module.exports = ...` CJS export
/// patterns. `module.exports.foo = ...` does not match: `module.exports` can hold any value at that
/// point, and a setter of that value can run code.
fn check_pure_cjs_export(scope: &AstScopes, target: &AssignmentTarget) -> Option<CjsExportWrite> {
  match target {
    AssignmentTarget::ComputedMemberExpression(_) | AssignmentTarget::StaticMemberExpression(_) => {
      let member_expr = target.to_member_expression();
      let Expression::Identifier(ident) = member_expr.object() else {
        return None;
      };
      let property = member_expr.static_property_name()?;
      if !ident.reference_id.get().is_some_and(|ref_id| scope.is_unresolved(ref_id)) {
        return None;
      }
      match ident.name.as_str() {
        // `exports.__proto__ = …` sets the prototype of the exports object. A setter of the new
        // prototype runs for a later `exports.foo = …` write.
        "exports" if property != "__proto__" => Some(CjsExportWrite::ExportsProperty),
        "module" if property == "exports" => Some(CjsExportWrite::ModuleExports),
        _ => None,
      }
    }
    _ => None,
  }
}

/// An eagerly-evaluated subexpression surfaced by [`chain_root_visiting_eager_children`].
enum EagerChild<'a> {
  /// A computed member key or a non-spread call argument — evaluated as a plain expression.
  Expr(&'a Expression<'a>),
  /// A spread call argument (`...operand`) — evaluating `operand` and iterating it may both have
  /// effects, so it needs spread-aware analysis rather than plain expression analysis.
  Spread(&'a SpreadElement<'a>),
}

/// Descend a member-expression-like chain to its leftmost identifier, invoking `on_eager_child`
/// for every eagerly-evaluated subexpression on the way down — computed keys and call arguments
/// (see [`EagerChild`]). Returns the root identifier's name, or `None` when the chain doesn't
/// bottom out in a plain identifier.
///
/// This is the shared engine behind [`chain_root_ident`] and [`for_each_eager_chain_child`]; call
/// whichever of those fits instead of reading the return value and driving the visitor from the
/// same call site.
fn chain_root_visiting_eager_children<'a>(
  expr: &'a Expression,
  mut on_eager_child: impl FnMut(EagerChild<'a>),
) -> Option<&'a str> {
  fn visit_call_args<'a>(
    args: &'a [Argument<'a>],
    on_eager_child: &mut impl FnMut(EagerChild<'a>),
  ) {
    for arg in args {
      on_eager_child(match arg {
        Argument::SpreadElement(spread) => EagerChild::Spread(spread),
        _ => EagerChild::Expr(arg.to_expression()),
      });
    }
  }

  let mut cur = expr;
  loop {
    match cur {
      Expression::Identifier(ident) => break Some(ident.name.as_str()),
      Expression::ComputedMemberExpression(expr) => {
        on_eager_child(EagerChild::Expr(&expr.expression));
        cur = &expr.object;
      }
      Expression::StaticMemberExpression(expr) => {
        cur = &expr.object;
      }
      Expression::CallExpression(expr) => {
        visit_call_args(&expr.arguments, &mut on_eager_child);
        cur = &expr.callee;
      }
      Expression::ChainExpression(expr) => match expr.expression {
        ChainElement::CallExpression(ref call_expression) => {
          visit_call_args(&call_expression.arguments, &mut on_eager_child);
          cur = &call_expression.callee;
        }
        ChainElement::ComputedMemberExpression(ref computed_member_expression) => {
          on_eager_child(EagerChild::Expr(&computed_member_expression.expression));
          cur = &computed_member_expression.object;
        }
        ChainElement::StaticMemberExpression(ref static_member_expression) => {
          cur = &static_member_expression.object;
        }
        ChainElement::TSNonNullExpression(_) | ChainElement::PrivateFieldExpression(_) => {
          break None;
        }
      },
      _ => break None,
    }
  }
}

/// Finds a construct for which an oxc rule trusts a known operand type further than a coercion.
///
/// oxc then ignores the `RangeError` of a global function or constructor such as
/// `new Uint8Array(-1)`, and the size of a BigInt shift or power (#10817). The search also enters
/// function bodies, so it can report a construct that never runs.
struct ConstantTrustFinder<'s, 'a> {
  analyzer: &'s StmtEvalAnalyzer<'a>,
  found: bool,
}

impl ConstantTrustFinder<'_, '_> {
  fn find(analyzer: &StmtEvalAnalyzer, stmt: &ast::Statement) -> bool {
    let mut finder = ConstantTrustFinder { analyzer, found: false };
    finder.visit_statement(stmt);
    finder.found
  }
}

impl<'ast> VisitJs<'ast> for ConstantTrustFinder<'_, '_> {
  fn visit_expression(&mut self, it: &Expression<'ast>) {
    if !self.found {
      walk_js::walk_expression(self, it);
    }
  }

  fn visit_binary_expression(&mut self, it: &ast::BinaryExpression<'ast>) {
    self.found |= match it.operator {
      ast::BinaryOperator::ShiftLeft
      | ast::BinaryOperator::ShiftRight
      | ast::BinaryOperator::Exponential => {
        it.left.value_type(self.analyzer).is_bigint()
          || it.right.value_type(self.analyzer).is_bigint()
      }
      _ => false,
    };
    walk_js::walk_binary_expression(self, it);
  }

  fn visit_call_expression(&mut self, it: &CallExpression<'ast>) {
    self.found |= self.analyzer.is_global_callee(&it.callee);
    walk_js::walk_call_expression(self, it);
  }

  fn visit_new_expression(&mut self, it: &ast::NewExpression<'ast>) {
    self.found |= self.analyzer.is_global_callee(&it.callee);
    walk_js::walk_new_expression(self, it);
  }

  // The analysis skips a branch that never runs, so a construct there cannot have been trusted.
  fn visit_if_statement(&mut self, it: &ast::IfStatement<'ast>) {
    self.visit_expression(&it.test);
    let known = self.analyzer.known_truthiness(&it.test);
    if known != Some(false) {
      self.visit_statement(&it.consequent);
    }
    if let Some(alternate) = &it.alternate
      && known != Some(true)
    {
      self.visit_statement(alternate);
    }
  }

  fn visit_conditional_expression(&mut self, it: &ast::ConditionalExpression<'ast>) {
    self.visit_expression(&it.test);
    let known = self.analyzer.known_truthiness(&it.test);
    if known != Some(false) {
      self.visit_expression(&it.consequent);
    }
    if known != Some(true) {
      self.visit_expression(&it.alternate);
    }
  }

  fn visit_logical_expression(&mut self, it: &ast::LogicalExpression<'ast>) {
    let short_circuits = match it.operator {
      LogicalOperator::And => self.analyzer.known_truthiness(&it.left) == Some(false),
      LogicalOperator::Or => self.analyzer.known_truthiness(&it.left) == Some(true),
      LogicalOperator::Coalesce => false,
    };
    if short_circuits {
      self.visit_expression(&it.left);
    } else {
      walk_js::walk_logical_expression(self, it);
    }
  }
}

/// The leftmost identifier a member-expression-like chain reads from (`a` in `a.b().c[d]`), or
/// `None` when the chain doesn't bottom out in a plain identifier. `treeshake.manualPureFunctions`
/// matches calls by this identifier.
pub fn chain_root_ident<'a>(expr: &'a Expression) -> Option<&'a str> {
  chain_root_visiting_eager_children(expr, |_| {})
}

/// Invoke `visit` on every eagerly-evaluated subexpression of a member-expression-like chain —
/// computed keys and call arguments (see [`EagerChild`]).
fn for_each_eager_chain_child<'a>(expr: &'a Expression, visit: impl FnMut(EagerChild<'a>)) {
  let _ = chain_root_visiting_eager_children(expr, visit);
}

/// Minimal context used only to query Oxc's own known-global tables
/// (`KNOWN_GLOBAL_IDENTIFIERS`, `is_known_global_property`, `is_known_global_property_deep`)
/// after peeling a leading unresolved `globalThis.` chain.
struct KnownGlobalProbeContext;

impl<'ast> GlobalContext<'ast> for KnownGlobalProbeContext {
  fn is_global_reference(&self, _reference: &IdentifierReference<'ast>) -> bool {
    true
  }

  fn get_constant_value_for_reference_id(
    &self,
    _reference_id: ReferenceId,
  ) -> Option<oxc_ecmascript::ConstantValue<'ast>> {
    None
  }
}

impl MayHaveSideEffectsContext<'_> for KnownGlobalProbeContext {
  fn annotations(&self) -> bool {
    false
  }

  fn manual_pure_functions(&self, _callee: &Expression) -> bool {
    false
  }

  fn property_read_side_effects(&self) -> PropertyReadSideEffects {
    PropertyReadSideEffects::All
  }

  fn unknown_global_side_effects(&self) -> bool {
    true
  }
}

impl<'ast> GlobalContext<'ast> for StmtEvalAnalyzer<'ast> {
  fn is_global_reference(&self, reference: &IdentifierReference<'ast>) -> bool {
    self.is_unresolved_reference(reference)
  }

  fn get_constant_value_for_reference_id(
    &self,
    reference_id: ReferenceId,
  ) -> Option<oxc_ecmascript::ConstantValue<'ast>> {
    self.constant_value_for_reference_id(reference_id).map(oxc_ecmascript::ConstantValue::from)
  }

  fn value_type_for_reference_id(&self, reference_id: ReferenceId) -> Option<ValueType> {
    self.constant_value_for_reference_id(reference_id).map(ConstantValue::value_type)
  }
}

impl<'ast> MayHaveSideEffectsContext<'ast> for StmtEvalAnalyzer<'ast> {
  fn engine_targets(&self) -> Option<&EngineTargets> {
    Some(&self.options.transform_options.target)
  }

  fn annotations(&self) -> bool {
    !self.flat_options.ignore_annotations()
  }

  fn manual_pure_functions(&self, callee: &Expression) -> bool {
    if let Expression::Identifier(ident) = callee
      && self.resolved_require_callee_ids.contains(&ident.node_id())
    {
      return true;
    }
    // Match by callee node id so only calls the linker proved pure are affected;
    // Oxc also calls this hook for non-call forms.
    (self.annotations()
      && self.pure_callee_node_ids.is_some_and(|ids| ids.contains(&callee.node_id())))
      || (self.is_expr_manual_pure_functions(callee)
        && !self.analyze_eager_chain_children(callee).has_side_effect_for_tree_shaking())
  }

  fn property_read_side_effects(&self) -> PropertyReadSideEffects {
    if self.flat_options.property_read_side_effects() {
      PropertyReadSideEffects::All
    } else {
      PropertyReadSideEffects::None
    }
  }

  fn unknown_global_side_effects(&self) -> bool {
    self.options.treeshake.unknown_global_side_effects()
  }

  fn property_write_side_effects(&self) -> bool {
    self.flat_options.property_write_side_effects()
  }
}

#[cfg(test)]
mod test {
  use std::sync::Arc;

  use itertools::Itertools;
  use oxc::{
    ast::ast::{Argument, CallExpression, Expression},
    ast_visit::{VisitJs, walk_js},
    parser::Parser,
    semantic::NodeId,
    span::SourceType,
  };
  use rolldown_common::{
    AstScopes, ConstExportMeta, ConstantValue, ExperimentalOptions, InnerOptions,
    NormalizedBundlerOptions, PropertyReadSideEffects, PropertyWriteSideEffects, StmtEvalFlags,
  };
  use rolldown_ecmascript::{EcmaAst, EcmaCompiler};
  use rustc_hash::FxHashMap;

  use super::{StmtEvalAnalyzer, retain_require_callees_with_unused_result};
  use rolldown_common::FlatOptions;

  fn has_side_effect_for_tree_shaking(code: &str) -> bool {
    let source_type = SourceType::tsx();
    let mut ast = EcmaCompiler::parse("<Noop>", code, source_type).unwrap();
    let program = ast.program();
    let semantic = EcmaAst::make_semantic(program);
    let scoping = semantic.into_scoping();
    let ast_scopes = AstScopes::new(scoping);

    let options = Arc::new(NormalizedBundlerOptions::default());
    let flags = FlatOptions::from_shared_options(&options);
    program.body.iter().any(|stmt| {
      StmtEvalAnalyzer::new(&ast_scopes, flags, &options, None, None, None)
        .analyze_stmt(stmt)
        .has_side_effect_for_tree_shaking()
    })
  }

  fn has_side_effect_for_tree_shaking_with_target(code: &str, target: &str) -> bool {
    let source_type = SourceType::tsx();
    let mut ast = EcmaCompiler::parse("<Noop>", code, source_type).unwrap();
    let program = ast.program();
    let semantic = EcmaAst::make_semantic(program);
    let scoping = semantic.into_scoping();
    let ast_scopes = AstScopes::new(scoping);

    let mut options = NormalizedBundlerOptions::default();
    options.transform_options.target =
      oxc::transformer::EngineTargets::from_target(target).expect("valid target");
    let options = Arc::new(options);
    let flags = FlatOptions::from_shared_options(&options);
    program.body.iter().any(|stmt| {
      StmtEvalAnalyzer::new(&ast_scopes, flags, &options, None, None, None)
        .analyze_stmt(stmt)
        .has_side_effect_for_tree_shaking()
    })
  }

  fn get_stmt_eval_flags(code: &str) -> Vec<StmtEvalFlags> {
    let source_type = SourceType::tsx();
    let mut ast = EcmaCompiler::parse("<Noop>", code, source_type).unwrap();
    let program = ast.program();
    let semantic = EcmaAst::make_semantic(program);
    let scoping = semantic.into_scoping();
    let ast_scopes = AstScopes::new(scoping);

    let options = Arc::new(NormalizedBundlerOptions::default());
    let flags = FlatOptions::from_shared_options(&options);
    program
      .body
      .iter()
      .map(|stmt| {
        StmtEvalAnalyzer::new(&ast_scopes, flags, &options, None, None, None)
          .analyze_stmt(stmt)
          .tree_shaking_flags()
      })
      .collect_vec()
  }

  /// Like `get_stmt_eval_flags`, but the named root bindings hold `constants`.
  fn get_stmt_eval_flags_with_constants(
    code: &str,
    constants: &[(&str, ConstantValue)],
  ) -> Vec<StmtEvalFlags> {
    let source_type = SourceType::tsx();
    let mut ast = EcmaCompiler::parse("<Noop>", code, source_type).unwrap();
    let program = ast.program();
    let semantic = EcmaAst::make_semantic(program);
    let scoping = semantic.into_scoping();
    let ast_scopes = AstScopes::new(scoping);
    let constant_map: FxHashMap<_, _> = constants
      .iter()
      .map(|(name, value)| {
        let symbol_id = ast_scopes
          .scoping()
          .get_root_binding((*name).into())
          .unwrap_or_else(|| panic!("`{name}` should be a root binding of {code:?}"));
        (symbol_id, ConstExportMeta::new(value.clone(), false))
      })
      .collect();

    let options = Arc::new(NormalizedBundlerOptions::default());
    let flags = FlatOptions::from_shared_options(&options);
    program
      .body
      .iter()
      .map(|stmt| {
        StmtEvalAnalyzer::new(&ast_scopes, flags, &options, None, None, Some(&constant_map))
          .analyze_stmt(stmt)
          .tree_shaking_flags()
      })
      .collect_vec()
  }

  fn get_stmt_order_sensitivity(code: &str) -> Vec<bool> {
    let source_type = SourceType::tsx();
    let mut ast = EcmaCompiler::parse("<Noop>", code, source_type).unwrap();
    let program = ast.program();
    let semantic = EcmaAst::make_semantic(program);
    let scoping = semantic.into_scoping();
    let ast_scopes = AstScopes::new(scoping);

    let options = Arc::new(NormalizedBundlerOptions::default());
    let flags = FlatOptions::from_shared_options(&options);
    program
      .body
      .iter()
      .map(|stmt| {
        StmtEvalAnalyzer::new(&ast_scopes, flags, &options, None, None, None)
          .analyze_stmt(stmt)
          .is_order_sensitive()
      })
      .collect_vec()
  }

  fn get_stmt_eval_with_options(
    code: &str,
    options: &Arc<NormalizedBundlerOptions>,
  ) -> Vec<(StmtEvalFlags, bool)> {
    let source_type = SourceType::tsx();
    let mut ast = EcmaCompiler::parse("<Noop>", code, source_type).unwrap();
    let program = ast.program();
    let semantic = EcmaAst::make_semantic(program);
    let scoping = semantic.into_scoping();
    let ast_scopes = AstScopes::new(scoping);

    let flags = FlatOptions::from_shared_options(options);
    program
      .body
      .iter()
      .map(|stmt| {
        let facts =
          StmtEvalAnalyzer::new(&ast_scopes, flags, options, None, None, None).analyze_stmt(stmt);
        (facts.tree_shaking_flags(), facts.is_order_sensitive())
      })
      .collect_vec()
  }

  /// Like `get_stmt_eval_with_options`, but each `require('...')` call has an import record, as
  /// the scanner gives it to `with_resolved_require_callees`.
  fn get_stmt_eval_flags_with_resolved_requires(
    code: &str,
    options: &Arc<NormalizedBundlerOptions>,
  ) -> Vec<StmtEvalFlags> {
    struct RequireCallees(Vec<NodeId>);
    impl<'a> VisitJs<'a> for RequireCallees {
      fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if let Expression::Identifier(ident) = &call.callee
          && ident.name == "require"
          && matches!(call.arguments.first(), Some(Argument::StringLiteral(_)))
        {
          self.0.push(ident.node_id());
        }
        walk_js::walk_call_expression(self, call);
      }
    }

    let source_type = SourceType::tsx();
    let mut ast = EcmaCompiler::parse("<Noop>", code, source_type).unwrap();
    let semantic = EcmaAst::make_semantic(ast.program());
    let scoping = semantic.into_scoping();
    let ast_scopes = AstScopes::new(scoping);
    let mut callees = RequireCallees(Vec::new());
    callees.visit_program(ast.program());

    let flags = FlatOptions::from_shared_options(options);
    ast
      .program()
      .body
      .iter()
      .map(|stmt| {
        let mut stmt_callees = callees.0.clone();
        retain_require_callees_with_unused_result(stmt, &mut stmt_callees);
        StmtEvalAnalyzer::new(&ast_scopes, flags, options, None, None, None)
          .with_resolved_require_callees(&stmt_callees)
          .analyze_stmt(stmt)
          .tree_shaking_flags()
      })
      .collect_vec()
  }

  fn get_stmt_eval_with_top_level_eager_order_reasons(
    code: &str,
    options: &Arc<NormalizedBundlerOptions>,
  ) -> Vec<(StmtEvalFlags, bool)> {
    let source_type = SourceType::tsx();
    let mut ast = EcmaCompiler::parse("<Noop>", code, source_type).unwrap();
    let program = ast.program();
    let semantic = EcmaAst::make_semantic(program);
    let scoping = semantic.into_scoping();
    let ast_scopes = AstScopes::new(scoping);

    let flags = FlatOptions::from_shared_options(options);
    program
      .body
      .iter()
      .map(|stmt| {
        let analyzer = StmtEvalAnalyzer::new(&ast_scopes, flags, options, None, None, None);
        let mut facts = analyzer.analyze_stmt(stmt);
        if options.is_strict_execution_order_enabled() && !facts.is_order_sensitive() {
          analyzer.add_top_level_eager_order_reasons(stmt, &mut facts);
        }
        (facts.tree_shaking_flags(), facts.is_order_sensitive())
      })
      .collect_vec()
  }

  fn strict_on_demand_options(treeshake: InnerOptions) -> Arc<NormalizedBundlerOptions> {
    Arc::new(NormalizedBundlerOptions {
      treeshake: treeshake.into(),
      experimental: ExperimentalOptions {
        on_demand_wrapping: Some(true.into()),
        ..ExperimentalOptions::default()
      },
      strict_execution_order: true,
      ..NormalizedBundlerOptions::default()
    })
  }

  fn assert_eager_reason_only(
    code: &str,
    options: &Arc<NormalizedBundlerOptions>,
    expected_flags: StmtEvalFlags,
  ) {
    let regular = get_stmt_eval_with_options(code, options);
    let eager = get_stmt_eval_with_top_level_eager_order_reasons(code, options);
    assert_eq!(regular, vec![(expected_flags, false)], "regular facts for {code}");
    assert_eq!(eager, vec![(expected_flags, true)], "eager facts for {code}");
  }

  fn assert_last_statement_gets_eager_reason_only(
    code: &str,
    options: &Arc<NormalizedBundlerOptions>,
    expected_flags: StmtEvalFlags,
  ) {
    let regular = get_stmt_eval_with_options(code, options);
    let eager = get_stmt_eval_with_top_level_eager_order_reasons(code, options);
    assert_eq!(
      regular.iter().map(|(flags, _)| *flags).collect_vec(),
      eager.iter().map(|(flags, _)| *flags).collect_vec(),
      "tree-shaking flags for {code}"
    );
    assert_eq!(regular.last(), Some(&(expected_flags, false)), "regular facts for {code}");
    assert_eq!(eager.last(), Some(&(expected_flags, true)), "eager facts for {code}");
    assert!(
      eager[..eager.len() - 1].iter().all(|(_, is_order_sensitive)| !is_order_sensitive),
      "deferred declarations for {code}"
    );
  }

  /// A coercion of a known constant cannot call user code or throw (#10817).
  #[test]
  fn test_coercion_of_known_constant_is_side_effect_free() {
    let pure = StmtEvalFlags::empty();
    let unknown = StmtEvalFlags::UnknownSideEffect;
    let second = [("SECOND", ConstantValue::Number(1000.0))];
    let name = [("NAME", ConstantValue::String("rolldown".to_string()))];

    // Without the constant, the operand type is undetermined, so the coercion can throw.
    assert_eq!(get_stmt_eval_flags("const SECOND = 1000; 60 * SECOND;"), [pure, unknown]);
    assert_eq!(get_stmt_eval_flags("const NAME = 'rolldown'; `${NAME}`;"), [pure, unknown]);

    for code in [
      "const SECOND = 1000; 60 * SECOND;",
      "const SECOND = 1000; const MINUTE = 60 * SECOND;",
      "const SECOND = 1000; export const MINUTE = 60 * SECOND;",
      "const SECOND = 1000; -SECOND;",
      "const SECOND = 1000; SECOND + 1;",
      "const SECOND = 1000; `${SECOND}ms`;",
      "const SECOND = 1000; SECOND instanceof Object;",
      "const SECOND = 1000; const config = { timeout: 60 * SECOND, isError: (e) => e instanceof Error };",
    ] {
      assert_eq!(get_stmt_eval_flags_with_constants(code, &second), [pure, pure], "{code}");
    }
    for code in [
      "const NAME = 'rolldown'; `${NAME}!`;",
      "const NAME = 'rolldown'; NAME + '!';",
      "const NAME = 'rolldown'; NAME.length;",
    ] {
      assert_eq!(get_stmt_eval_flags_with_constants(code, &name), [pure, pure], "{code}");
    }

    // Direct `eval` can change a `let` or `var`, and a hoisted `var` initializer does not always
    // run (`while (false) var SECOND = 1000;`).
    for code in ["let SECOND = 1000; 60 * SECOND;", "while (false) var SECOND = 1000; 60 * SECOND;"]
    {
      assert_eq!(get_stmt_eval_flags_with_constants(code, &second), [pure, unknown], "{code}");
    }

    // Operations that throw regardless of the operand's primitive type stay side effects.
    for code in [
      "const SECOND = 1000; SECOND in {};",
      "const SECOND = 1000; SECOND();",
      "const SECOND = 1000; SECOND.a.b;",
    ] {
      assert_eq!(get_stmt_eval_flags_with_constants(code, &second), [pure, unknown], "{code}");
    }
    // A number constant coerced with a `BigInt` throws a `TypeError`.
    assert_eq!(
      get_stmt_eval_flags_with_constants("const SECOND = 1000; 1n * SECOND;", &second),
      [pure, unknown]
    );

    // The call in the left operand of `instanceof` is a side effect, and oxc trusts a typed array to
    // accept any number. The constant must not make these pure.
    let length = [("LENGTH", ConstantValue::Number(-1.0))];
    assert_eq!(
      get_stmt_eval_flags_with_constants(
        "const SECOND = 1000; (globalThis.a(), SECOND) instanceof Object;",
        &second
      ),
      [pure, unknown]
    );
    assert_eq!(
      get_stmt_eval_flags_with_constants("const LENGTH = -1; new Uint8Array(LENGTH);", &length),
      [pure, unknown]
    );
    assert_eq!(
      get_stmt_eval_flags_with_constants(
        "const LENGTH = -1; { exports.a = 1; new Uint8Array(LENGTH); }",
        &length
      ),
      [pure, unknown | StmtEvalFlags::PureCjs]
    );
    // A number shift cannot throw, so the constant still makes it pure.
    assert_eq!(
      get_stmt_eval_flags_with_constants("const SECOND = 1000; 60 << SECOND;", &second),
      [pure, pure]
    );
  }

  #[test]
  fn test_side_effect_for_tree_shaking() {
    assert!(!has_side_effect_for_tree_shaking("export { a }"));
    assert!(!has_side_effect_for_tree_shaking("const a = {}"));
    assert!(!has_side_effect_for_tree_shaking(
      "const PatchFlags = {
        'TEXT':1,
        '1':'TEXT',
        'CLASS':2,
        '2':'CLASS',
        'STYLE':4,
        '4':'STYLE',
        'PROPS':8,
        '8':'PROPS',
        'FULL_PROPS':16,
        '16':'FULL_PROPS',
        'NEED_HYDRATION':32,
        '32':'NEED_HYDRATION',
        'STABLE_FRAGMENT':64,
        '64':'STABLE_FRAGMENT',
        'KEYED_FRAGMENT':128,
        '128':'KEYED_FRAGMENT',
        'UNKEYED_FRAGMENT':256,
        '256':'UNKEYED_FRAGMENT',
        'NEED_PATCH':512,
        '512':'NEED_PATCH',
        'DYNAMIC_SLOTS':1024,
        '1024':'DYNAMIC_SLOTS',
        'DEV_ROOT_FRAGMENT':2048,
        '2048':'DEV_ROOT_FRAGMENT',
        'HOISTED': -1,
        '-1':'HOISTED',
        'BAIL': -2,
        '-2':'BAIL'
      };",
    ));
  }

  #[test]
  fn test_template_literal() {
    assert!(!has_side_effect_for_tree_shaking("`hello`"));
    assert!(has_side_effect_for_tree_shaking("const foo = ''; `hello${foo}`"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("`hello${foo}`"));
    assert!(has_side_effect_for_tree_shaking("const foo = {}; `hello${foo.bar}`"));
    assert!(has_side_effect_for_tree_shaking("tag`hello`"));
  }

  #[test]
  fn test_logical_expression() {
    assert!(!has_side_effect_for_tree_shaking("true && false"));
    assert!(!has_side_effect_for_tree_shaking("null ?? true"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("true && bar"));
    assert!(has_side_effect_for_tree_shaking("foo ?? true"));
  }

  #[test]
  fn test_parenthesized_expression() {
    assert!(!has_side_effect_for_tree_shaking("(true)"));
    assert!(!has_side_effect_for_tree_shaking("(null)"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("(bar)"));
    assert!(has_side_effect_for_tree_shaking("(foo)"));
  }

  #[test]
  fn test_sequence_expression() {
    assert!(!has_side_effect_for_tree_shaking("true, false"));
    assert!(!has_side_effect_for_tree_shaking("null, true"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("true, bar"));
    assert!(has_side_effect_for_tree_shaking("foo, true"));
  }

  #[test]
  fn test_conditional_expression() {
    assert!(!has_side_effect_for_tree_shaking("true ? false : true"));
    assert!(!has_side_effect_for_tree_shaking("null ? true : false"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("true ? bar : true"));
    assert!(has_side_effect_for_tree_shaking("foo ? true : false"));
    assert!(has_side_effect_for_tree_shaking("true ? bar : true"));
  }

  #[test]
  fn test_block_statement() {
    assert!(!has_side_effect_for_tree_shaking("{ }"));
    assert!(!has_side_effect_for_tree_shaking("{ const a = 1; }"));
    assert!(!has_side_effect_for_tree_shaking("{ const a = 1; const b = 2; }"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("{ const a = 1; bar; }"));
  }

  #[test]
  fn test_do_while_statement() {
    assert!(!has_side_effect_for_tree_shaking("do { } while (true)"));
    assert!(!has_side_effect_for_tree_shaking("do { const a = 1; } while (true)"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("do { const a = 1; } while (bar)"));
    assert!(has_side_effect_for_tree_shaking("do { const a = 1; bar; } while (true)"));
    assert!(has_side_effect_for_tree_shaking("do { bar; } while (true)"));
  }

  #[test]
  fn test_while_statement() {
    assert!(!has_side_effect_for_tree_shaking("while (true) { }"));
    assert!(!has_side_effect_for_tree_shaking("while (true) { const a = 1; }"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("while (bar) { const a = 1; }"));
    assert!(has_side_effect_for_tree_shaking("while (true) { const a = 1; bar; }"));
    assert!(has_side_effect_for_tree_shaking("while (true) { bar; }"));
  }

  #[test]
  fn test_if_statement() {
    assert!(!has_side_effect_for_tree_shaking("if (true) { }"));
    assert!(!has_side_effect_for_tree_shaking("if (true) { const a = 1; }"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("if (bar) { const a = 1; }"));
    assert!(has_side_effect_for_tree_shaking("if (true) { const a = 1; bar; }"));
    assert!(has_side_effect_for_tree_shaking("if (true) { bar; }"));
  }

  #[test]
  fn test_empty_statement() {
    assert!(!has_side_effect_for_tree_shaking(";"));
    assert!(!has_side_effect_for_tree_shaking(";;"));
  }

  #[test]
  fn test_continue_statement() {
    assert!(!has_side_effect_for_tree_shaking("continue;"));
  }

  #[test]
  fn test_break_statement() {
    assert!(!has_side_effect_for_tree_shaking("break;"));
  }

  #[test]
  fn test_return_statement() {
    assert!(has_side_effect_for_tree_shaking("return;"));
    assert!(has_side_effect_for_tree_shaking("return 1;"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("return bar;"));
    // A `return` in another statement can skip the rest of the module body.
    assert!(has_side_effect_for_tree_shaking("if (true) { return; }"));
    assert!(has_side_effect_for_tree_shaking("{ return 1; }"));
  }

  #[test]
  fn test_labeled_statement() {
    assert!(!has_side_effect_for_tree_shaking("label: { }"));
    assert!(!has_side_effect_for_tree_shaking("label: { const a = 1; }"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("label: { const a = 1; bar; }"));
    assert!(has_side_effect_for_tree_shaking("label: { bar; }"));
  }

  #[test]
  fn test_try_statement() {
    assert!(!has_side_effect_for_tree_shaking("try { } catch (e) { }"));
    assert!(!has_side_effect_for_tree_shaking("try { const a = 1; } catch (e) { }"));
    assert!(!has_side_effect_for_tree_shaking("try { } catch (e) { const a = 1; }"));
    assert!(!has_side_effect_for_tree_shaking("try { const a = 1; } catch (e) { const a = 1; }"));
    assert!(!has_side_effect_for_tree_shaking("try { const a = 1; } finally { }"));
    assert!(!has_side_effect_for_tree_shaking("try { } catch (e) { const a = 1; } finally { }"));
    assert!(!has_side_effect_for_tree_shaking("try { } catch (e) { } finally { const a = 1; }"));
    assert!(!has_side_effect_for_tree_shaking(
      "try { const a = 1; } catch (e) { const a = 1; } finally { const a = 1; }"
    ));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("try { const a = 1; bar; } catch (e) { }"));
    assert!(has_side_effect_for_tree_shaking("try { } catch (e) { const a = 1; bar; }"));
    assert!(has_side_effect_for_tree_shaking("try { } catch (e) { bar; }"));
    assert!(has_side_effect_for_tree_shaking("try { const a = 1; } catch (e) { bar; }"));
    assert!(has_side_effect_for_tree_shaking("try { bar; } finally { }"));
    assert!(has_side_effect_for_tree_shaking("try { } catch (e) { bar; } finally { }"));
    assert!(has_side_effect_for_tree_shaking("try { } catch (e) { } finally { bar; }"));
    assert!(has_side_effect_for_tree_shaking("try { bar; } catch (e) { bar; } finally { bar; }"));
  }

  #[test]
  fn test_switch_statement() {
    assert!(!has_side_effect_for_tree_shaking("switch (true) { }"));
    assert!(!has_side_effect_for_tree_shaking("switch (true) { case 1: break; }"));
    assert!(!has_side_effect_for_tree_shaking("switch (true) { case 1: break; default: break; }"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("switch (bar) { case 1: break; }"));
    assert!(has_side_effect_for_tree_shaking("switch (true) { case 1: bar; }"));
    assert!(has_side_effect_for_tree_shaking("switch (true) { case bar: break; }"));
    assert!(has_side_effect_for_tree_shaking("switch (true) { case 1: bar; default: bar; }"));
  }

  #[test]
  fn test_binary_expression() {
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("1 + foo"));
    assert!(has_side_effect_for_tree_shaking("2 + bar"));
    // Oxc correctly recognizes primitive literal operands as side-effect-free
    assert!(!has_side_effect_for_tree_shaking("1 + 1"));
    // Oxc doesn't do constant propagation through variables, so `a + b` is
    // conservatively treated as potentially side-effectful (ToPrimitive)
    assert!(has_side_effect_for_tree_shaking("const a = 1; const b = 2; a + b"));
  }

  #[test]
  fn test_private_in_expression() {
    // Oxc checks that the RHS is known to be an object; `this` and local
    // variables with unknown value type are conservatively treated as
    // potentially non-object, so `#x in this` / `#x in obj` may throw.
    assert!(has_side_effect_for_tree_shaking("#privateField in this"));
    assert!(has_side_effect_for_tree_shaking("const obj = {}; #privateField in obj"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("#privateField in bar"));
    assert!(has_side_effect_for_tree_shaking("#privateField in foo"));
  }

  #[test]
  fn test_this_expression() {
    // In oxc 0.125.0, `this` is now considered to potentially have side effects
    // because it may be used in contexts where accessing `this` could throw
    assert!(has_side_effect_for_tree_shaking("this"));
    assert!(has_side_effect_for_tree_shaking("this.a"));
    assert!(has_side_effect_for_tree_shaking("this.a + this.b"));
    assert!(has_side_effect_for_tree_shaking("this.a = 10"));
  }

  #[test]
  fn test_meta_property_expression() {
    assert!(!has_side_effect_for_tree_shaking("import.meta"));
    assert!(!has_side_effect_for_tree_shaking("const meta = import.meta"));
    assert!(!has_side_effect_for_tree_shaking("import.meta.url"));
    assert!(!has_side_effect_for_tree_shaking("import.meta?.url"));
    assert!(!has_side_effect_for_tree_shaking("import.meta['url']"));
    assert!(!has_side_effect_for_tree_shaking("import.meta?.['url']"));
    assert!(!has_side_effect_for_tree_shaking("import.meta.ROLLDOWN_FILE_URL_abc123"));
    assert!(!has_side_effect_for_tree_shaking("import.meta?.ROLLDOWN_FILE_URL_abc123"));
    assert!(!has_side_effect_for_tree_shaking(
      "import.meta.ROLLDOWN_FILE_URL_aaaaaaaaaaaaaaaaaaaaaa_myUrlId"
    ));
    assert!(!has_side_effect_for_tree_shaking("import.meta['ROLLDOWN_FILE_URL_abc123']"));
    assert!(!has_side_effect_for_tree_shaking("import.meta?.['ROLLDOWN_FILE_URL_abc123']"));
    assert!(!has_side_effect_for_tree_shaking("import.meta.ROLLUP_FILE_URL_abc123"));
    assert!(!has_side_effect_for_tree_shaking("import.meta?.ROLLUP_FILE_URL_abc123"));
    assert!(!has_side_effect_for_tree_shaking("import.meta['ROLLUP_FILE_URL_abc123']"));
    assert!(!has_side_effect_for_tree_shaking("import.meta?.['ROLLUP_FILE_URL_abc123']"));
    assert!(has_side_effect_for_tree_shaking("import.meta[foo()]"));
    // Other import.meta properties are not spec-defined as side-effect-free
    assert!(has_side_effect_for_tree_shaking("import.meta.hot"));
    assert!(has_side_effect_for_tree_shaking("import.meta['hot']"));
    // Deeper chains may throw (e.g. import.meta.nonExisting is undefined, .foo throws TypeError)
    assert!(has_side_effect_for_tree_shaking("import.meta.nonExisting.foo"));
    assert!(has_side_effect_for_tree_shaking("const { url } = import.meta"));
    assert!(has_side_effect_for_tree_shaking("import.meta.url = 'test'"));
  }

  #[test]
  fn test_assignment_expression() {
    // Destructuring assignments are side-effectful (GetIterator / RequireObjectCoercible).
    assert!(has_side_effect_for_tree_shaking("let a; [] = a"));
    assert!(has_side_effect_for_tree_shaking("({} = a)"));
    assert!(has_side_effect_for_tree_shaking("let a; a = 1"));
    assert!(has_side_effect_for_tree_shaking("let a, b; a = b; a = b = 1"));
    // accessing global variable may have side effect
    assert!(has_side_effect_for_tree_shaking("b = 1"));
    assert!(has_side_effect_for_tree_shaking("[] = b"));
    assert!(has_side_effect_for_tree_shaking("let a; a = b"));
    assert!(has_side_effect_for_tree_shaking("let a; a.b = 1"));
    assert!(has_side_effect_for_tree_shaking("let a; a['b'] = 1"));
    assert!(has_side_effect_for_tree_shaking("let a; a = a.b"));
    assert!(has_side_effect_for_tree_shaking("let a, b; ({ a } = b)"));
    assert!(has_side_effect_for_tree_shaking("let a, b; ({ ...a } = b)"));
    assert!(has_side_effect_for_tree_shaking("let a, b; [ a ] = b"));
    assert!(has_side_effect_for_tree_shaking("let a, b; [ ...a ] = b"));
  }

  #[test]
  fn test_chain_expression() {
    assert!(!has_side_effect_for_tree_shaking("Object.create"));
    assert!(!has_side_effect_for_tree_shaking("Object?.create"));
    assert!(!has_side_effect_for_tree_shaking("let a; /*#__PURE__*/ a?.()"));
    assert!(has_side_effect_for_tree_shaking("let a; a?.b"));
    assert!(has_side_effect_for_tree_shaking("let a; a?.()"));
    assert!(has_side_effect_for_tree_shaking("let a; a?.[a]"));
  }

  #[test]
  fn test_other_statements() {
    assert!(has_side_effect_for_tree_shaking("debugger;"));
    assert!(has_side_effect_for_tree_shaking("for (const k in {}) { }"));
    assert!(has_side_effect_for_tree_shaking("let a; for (const v of []) { a++ }"));
    assert!(has_side_effect_for_tree_shaking("for (;;) { }"));
    assert!(has_side_effect_for_tree_shaking("throw 1;"));
    assert!(has_side_effect_for_tree_shaking("with(a) { }"));
    assert!(has_side_effect_for_tree_shaking("await 1"));
    assert!(has_side_effect_for_tree_shaking("import('foo')"));
    assert!(has_side_effect_for_tree_shaking("let a; a``"));
    assert!(has_side_effect_for_tree_shaking("let a; a++"));
  }

  #[test]
  fn test_new_expr() {
    assert!(!has_side_effect_for_tree_shaking("new Map()"));
    assert!(!has_side_effect_for_tree_shaking("new Set()"));
    assert!(!has_side_effect_for_tree_shaking("new Map([[1, 2], [3, 4]]);"));
    assert!(has_side_effect_for_tree_shaking("new Regex()"));
    assert!(!has_side_effect_for_tree_shaking(
      "new Date(); new Date(''); new Date(null); new Date(false); new Date(undefined)"
    ));

    // TypedArray constructors should be side-effect free with no args, null, or undefined
    assert!(!has_side_effect_for_tree_shaking("new Uint8Array()"));
    assert!(!has_side_effect_for_tree_shaking("new Uint8Array(null)"));
    assert!(!has_side_effect_for_tree_shaking("new Uint8Array(undefined)"));
    assert!(!has_side_effect_for_tree_shaking("new Int8Array()"));
    assert!(!has_side_effect_for_tree_shaking("new Uint16Array()"));
    assert!(!has_side_effect_for_tree_shaking("new Uint32Array()"));
    assert!(!has_side_effect_for_tree_shaking("new Float64Array()"));
    assert!(!has_side_effect_for_tree_shaking("new BigUint64Array()"));

    // TypedArray constructors with numeric args are side-effect free
    // (memory allocation is not an observable side effect for tree-shaking)
    assert!(!has_side_effect_for_tree_shaking("new Uint8Array(10)"));
    assert!(!has_side_effect_for_tree_shaking("new Int16Array(5)"));
    assert!(!has_side_effect_for_tree_shaking("new Int32Array(100)"));
    assert!(!has_side_effect_for_tree_shaking("new Float32Array(20)"));
    assert!(!has_side_effect_for_tree_shaking("new BigInt64Array(8)"));
    assert!(!has_side_effect_for_tree_shaking("new Uint8ClampedArray(256)"));

    // Symbol is not a constructor - using 'new' throws TypeError
    // All of these should have side effects (they throw errors)
    assert!(has_side_effect_for_tree_shaking("new Symbol()"));
    assert!(has_side_effect_for_tree_shaking("new Symbol('string')"));
    assert!(has_side_effect_for_tree_shaking("new Symbol(null)"));
    assert!(has_side_effect_for_tree_shaking("new Symbol(undefined)"));
    assert!(has_side_effect_for_tree_shaking("new Symbol({ toString() { throw new Error() } })"));
    assert!(has_side_effect_for_tree_shaking("let unknownVariable; new Symbol(unknownVariable)"));

    // Symbol() as a function call (without 'new') is side-effect-free with primitives
    assert!(!has_side_effect_for_tree_shaking("Symbol()"));
    assert!(!has_side_effect_for_tree_shaking("Symbol('string')"));
    assert!(!has_side_effect_for_tree_shaking("Symbol(null)"));
    assert!(!has_side_effect_for_tree_shaking("Symbol(undefined)"));
    assert!(!has_side_effect_for_tree_shaking("Symbol(123)"));
    assert!(!has_side_effect_for_tree_shaking("Symbol(true)"));

    // Symbol() with object argument has side effects (could call toString)
    assert!(has_side_effect_for_tree_shaking("Symbol({ toString() { throw new Error() } })"));

    // Symbol() with unknown variable has side effects (could be an object)
    assert!(has_side_effect_for_tree_shaking("let unknownVariable; Symbol(unknownVariable)"));

    // Test fallback logic for global constructors with primitive arguments
    // String, Number, Boolean, Object constructors are side-effect-free with primitives
    assert!(!has_side_effect_for_tree_shaking("new String()"));

    assert!(!has_side_effect_for_tree_shaking("new Number()"));

    assert!(!has_side_effect_for_tree_shaking("new Boolean()"));

    assert!(!has_side_effect_for_tree_shaking("new Object()"));

    assert!(has_side_effect_for_tree_shaking("new BigInt(123)"));
  }

  #[test]
  fn test_primitive_global_function_calls() {
    // String() - side-effect-free with primitive arguments only
    // Object conversion can call valueOf/toString with side effects
    assert!(!has_side_effect_for_tree_shaking("String()"));
    assert!(!has_side_effect_for_tree_shaking("String('hello')"));
    assert!(!has_side_effect_for_tree_shaking("String(123)"));
    assert!(!has_side_effect_for_tree_shaking("String(null)"));
    assert!(!has_side_effect_for_tree_shaking("String(undefined)"));
    assert!(!has_side_effect_for_tree_shaking("String(true)"));

    // String() with any value: Oxc's "coercion methods are pure" assumption
    // treats toString()/valueOf() as side-effect-free. String(Symbol()) is also
    // safe per spec (returns "Symbol()" without throwing).
    assert!(!has_side_effect_for_tree_shaking("String({})"));
    assert!(!has_side_effect_for_tree_shaking("String([1, 2, 3])"));
    assert!(!has_side_effect_for_tree_shaking("let obj; String(obj)"));

    // Number() - side-effect-free with primitive arguments only
    assert!(!has_side_effect_for_tree_shaking("Number()"));
    assert!(!has_side_effect_for_tree_shaking("Number('123')"));
    assert!(!has_side_effect_for_tree_shaking("Number(456)"));
    assert!(!has_side_effect_for_tree_shaking("Number(null)"));
    assert!(!has_side_effect_for_tree_shaking("Number(undefined)"));
    assert!(!has_side_effect_for_tree_shaking("Number(true)"));

    // Number() with object literals: Oxc checks ToPrimitive/ToNumeric.
    // {} has known valueOf/toString, so ToNumeric({}) = NaN (no throw).
    assert!(!has_side_effect_for_tree_shaking("Number({})"));
    assert!(has_side_effect_for_tree_shaking("let val; Number(val)"));

    // Boolean() - always side-effect free (no type conversion needed)
    assert!(!has_side_effect_for_tree_shaking("Boolean()"));
    assert!(!has_side_effect_for_tree_shaking("Boolean(true)"));
    assert!(!has_side_effect_for_tree_shaking("Boolean('text')"));
    assert!(!has_side_effect_for_tree_shaking("Boolean(0)"));
    assert!(!has_side_effect_for_tree_shaking("Boolean(null)"));
    assert!(!has_side_effect_for_tree_shaking("Boolean(undefined)"));

    // Boolean() with any value is side-effect free (just checks truthiness)
    assert!(!has_side_effect_for_tree_shaking("Boolean({})"));
    assert!(!has_side_effect_for_tree_shaking("let val; Boolean(val)"));

    // BigInt() - side-effect-free only with proven-safe arguments
    // BigInt() with no arguments throws TypeError
    assert!(has_side_effect_for_tree_shaking("BigInt()"));
    // Integer literals are safe
    assert!(!has_side_effect_for_tree_shaking("BigInt(123)"));
    assert!(!has_side_effect_for_tree_shaking("BigInt(0)"));
    assert!(!has_side_effect_for_tree_shaking("BigInt(-1)"));
    assert!(!has_side_effect_for_tree_shaking("BigInt(+1)"));
    // Boolean literals are safe
    assert!(!has_side_effect_for_tree_shaking("BigInt(true)"));
    assert!(!has_side_effect_for_tree_shaking("BigInt(false)"));
    // BigInt literals are safe
    assert!(!has_side_effect_for_tree_shaking("BigInt(123n)"));

    // BigInt() with strings: Oxc can statically validate integer strings.
    // BigInt("123") works, BigInt("abc") or BigInt("1.5") throws.
    assert!(!has_side_effect_for_tree_shaking("BigInt('456')"));
    assert!(has_side_effect_for_tree_shaking("BigInt('abc')"));

    // BigInt() with non-integer numbers throws RangeError
    assert!(has_side_effect_for_tree_shaking("BigInt(1.5)"));
    assert!(has_side_effect_for_tree_shaking("BigInt(NaN)"));
    assert!(has_side_effect_for_tree_shaking("BigInt(Infinity)"));
    assert!(has_side_effect_for_tree_shaking("BigInt(-Infinity)"));

    // BigInt() with undefined/null throws TypeError
    assert!(has_side_effect_for_tree_shaking("BigInt(undefined)"));
    assert!(has_side_effect_for_tree_shaking("BigInt(null)"));

    // BigInt() with unknown or object arguments has side effects
    assert!(has_side_effect_for_tree_shaking("let val; BigInt(val)"));
    assert!(has_side_effect_for_tree_shaking("BigInt({})"));

    // BigInt() with spread elements has side effects
    assert!(has_side_effect_for_tree_shaking("let args; BigInt(...args)"));

    // Spread elements should have side effects
    assert!(has_side_effect_for_tree_shaking("let args; String(...args)"));
    assert!(has_side_effect_for_tree_shaking("let args; Number(...args)"));
    assert!(has_side_effect_for_tree_shaking("let args; Boolean(...args)"));
  }

  #[test]
  fn test_regexp_constructor() {
    // RegExp() and new RegExp() with valid patterns/flags are side-effect-free
    // Valid patterns
    assert!(!has_side_effect_for_tree_shaking("RegExp()"));
    assert!(!has_side_effect_for_tree_shaking("new RegExp()"));
    assert!(!has_side_effect_for_tree_shaking("RegExp('abc')"));
    assert!(!has_side_effect_for_tree_shaking("new RegExp('abc')"));
    assert!(!has_side_effect_for_tree_shaking("RegExp('abc', 'g')"));
    assert!(!has_side_effect_for_tree_shaking("new RegExp('abc', 'g')"));
    assert!(!has_side_effect_for_tree_shaking("RegExp('abc', 'gi')"));
    // Flags newer than ES5 (`s`/`u`/`y`) are may-throw without an explicit target;
    // see `test_regexp_constructor_with_engine_targets`.
    assert!(has_side_effect_for_tree_shaking("new RegExp('abc', 'gimsuy')"));
    // RegExp with a RegExp literal argument is valid
    assert!(!has_side_effect_for_tree_shaking("RegExp(/foo/)"));
    assert!(!has_side_effect_for_tree_shaking("new RegExp(/foo/)"));

    // Invalid patterns throw SyntaxError - these have side effects
    assert!(has_side_effect_for_tree_shaking("RegExp('[')"));
    assert!(has_side_effect_for_tree_shaking("new RegExp('[')"));
    assert!(has_side_effect_for_tree_shaking("RegExp('\\\\')"));
    assert!(has_side_effect_for_tree_shaking("new RegExp('\\\\')"));

    // Invalid flags throw SyntaxError - these have side effects
    assert!(has_side_effect_for_tree_shaking("RegExp('a', 'xyz')"));
    assert!(has_side_effect_for_tree_shaking("new RegExp('a', 'xyz')"));
    assert!(has_side_effect_for_tree_shaking("RegExp('a', 'gg')"));
    assert!(has_side_effect_for_tree_shaking("new RegExp('a', 'gg')"));

    // Non-literal arguments have side effects (can't statically validate)
    assert!(has_side_effect_for_tree_shaking("let p; RegExp(p)"));
    assert!(has_side_effect_for_tree_shaking("let p; new RegExp(p)"));
    assert!(has_side_effect_for_tree_shaking("let f; RegExp('a', f)"));
    assert!(has_side_effect_for_tree_shaking("let f; new RegExp('a', f)"));

    // RegExp literals are side-effect-free (they're validated at parse time)
    assert!(!has_side_effect_for_tree_shaking("/abc/"));
    assert!(!has_side_effect_for_tree_shaking("/abc/g"));
  }

  #[test]
  fn test_regexp_constructor_with_engine_targets() {
    // Without an explicit target, runtime support for post-ES5 RegExp features is
    // unknown: constructor calls using them are commonly feature-detection probes
    // that throw on unsupporting engines, so they must stay in the output
    // (https://github.com/oxc-project/oxc/issues/18050).
    assert!(has_side_effect_for_tree_shaking("new RegExp('abc', 'gimsuy')"));
    // An explicit target new enough for every used feature opts into
    // feature-aware analysis (`s` is ES2018; `u`/`y` are ES2015).
    assert!(!has_side_effect_for_tree_shaking_with_target("new RegExp('abc', 'gimsuy')", "es2018"));
    // A target older than a used feature stays conservative.
    assert!(has_side_effect_for_tree_shaking_with_target("new RegExp('abc', 'gimsuy')", "es2015"));
  }

  #[test]
  fn test_side_effects_of_global_variable_access() {
    assert!(!has_side_effect_for_tree_shaking("let a = undefined"));
    assert!(!has_side_effect_for_tree_shaking("let a = void 0"));
    assert!(!has_side_effect_for_tree_shaking("using undef_remove = void 0;"));
    assert!(has_side_effect_for_tree_shaking("using undef_keep = void test();"));
    assert!(!has_side_effect_for_tree_shaking("let a = NaN"));
    assert!(!has_side_effect_for_tree_shaking("let a = String"));
    assert!(!has_side_effect_for_tree_shaking("let a = Object.assign"));
    assert!(!has_side_effect_for_tree_shaking("let a = Object.prototype.propertyIsEnumerable"));
    assert!(!has_side_effect_for_tree_shaking("let a = Symbol.asyncDispose"));
    assert!(!has_side_effect_for_tree_shaking("let a = Math.E"));
    assert!(!has_side_effect_for_tree_shaking("let a = Reflect.apply"));
    assert!(!has_side_effect_for_tree_shaking("let a = JSON.stringify"));
    assert!(!has_side_effect_for_tree_shaking("let a = Proxy"));

    assert_eq!(
      get_stmt_eval_flags("let a = Proxy; let a = JSON.stringify"),
      vec![StmtEvalFlags::empty(), StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("let a = Proxy; let a = JSON.stringify"),
      vec![true, true]
    );
    // should have side effects other global member expr access
    assert!(has_side_effect_for_tree_shaking("let a = Object.test"));
    assert!(has_side_effect_for_tree_shaking("let a = Object.prototype.two"));
    assert!(has_side_effect_for_tree_shaking("let a = Reflect.something"));

    assert_eq!(
      get_stmt_eval_flags("let a = Reflect.something"),
      vec![StmtEvalFlags::UnknownSideEffect]
    );
    assert_eq!(get_stmt_order_sensitivity("let a = Reflect.something"), vec![true]);

    // sideEffectful Global variable access with pure annotation
    assert_eq!(
      get_stmt_eval_flags("let a = /*@__PURE__ */ Reflect.something()"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("let a = /*@__PURE__ */ Reflect.something()"),
      vec![true]
    );
  }

  #[test]
  fn test_object_expression() {
    assert!(!has_side_effect_for_tree_shaking("const of = { [1]: 'hi'}"));
    assert!(!has_side_effect_for_tree_shaking("const of = { [-1]: 'hi'}"));
    assert!(!has_side_effect_for_tree_shaking("const of = { [+1]: 'hi'}"));
    assert!(!has_side_effect_for_tree_shaking("let remove = { [void 0]: 'x' };"));
    assert!(has_side_effect_for_tree_shaking("let keep = { [void test()]: 'x' };"));
    // Oxc is more permissive about computed property keys (ignores ToPrimitive side effects).
    // `{}` has a known toString(), so Oxc considers this side-effect-free.
    assert!(!has_side_effect_for_tree_shaking("const of = { [{}]: 'hi'}"));
  }

  // https://github.com/rolldown/rolldown/issues/9425
  // PureAnnotation / GlobalVarAccess on a nested call must propagate up through
  // transparent compound expressions (Object, Array, Sequence, Conditional,
  // Logical, Binary, Unary, Template, TaggedTemplate, TS wrappers). Otherwise
  // a module whose only "side effect" is a pure-annotated IIFE buried inside
  // `export default { ... }` is never marked ExecutionOrderSensitive and the
  // bundler emits its var-init at top level, before sibling modules that the
  // IIFE depends on (regression after oxc 0.131 stopped inlining pure IIFEs
  // in DCE mode).
  #[test]
  fn test_pure_annotation_propagates_through_compound_expr() {
    assert_eq!(
      get_stmt_eval_flags("export default { foo: /* @__PURE__ */ (() => globalValue)() }"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default { foo: /* @__PURE__ */ (() => globalValue)() }"),
      vec![true]
    );
    assert_eq!(
      get_stmt_eval_flags("export default [/* @__PURE__ */ (() => globalValue)()]"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default [/* @__PURE__ */ (() => globalValue)()]"),
      vec![true]
    );
    assert_eq!(
      get_stmt_eval_flags("export default (0, /* @__PURE__ */ (() => globalValue)())"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default (0, /* @__PURE__ */ (() => globalValue)())"),
      vec![true]
    );
    assert_eq!(
      get_stmt_eval_flags("export default true ? /* @__PURE__ */ (() => globalValue)() : null"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity(
        "export default true ? /* @__PURE__ */ (() => globalValue)() : null"
      ),
      vec![true]
    );
    assert_eq!(
      get_stmt_eval_flags("export default true && /* @__PURE__ */ (() => globalValue)()"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default true && /* @__PURE__ */ (() => globalValue)()"),
      vec![true]
    );
    // BinaryExpression `===` does not ToPrimitive-coerce, so oxc returns
    // no own side effect and the order-sensitive reason can propagate.
    assert_eq!(
      get_stmt_eval_flags("export default /* @__PURE__ */ (() => 2)() === 1"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default /* @__PURE__ */ (() => 2)() === 1"),
      vec![true]
    );
    // `typeof` never has side effects per spec.
    assert_eq!(
      get_stmt_eval_flags("export default typeof /* @__PURE__ */ (() => true)()"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default typeof /* @__PURE__ */ (() => true)()"),
      vec![true]
    );
    // Computed key with a pure-annotated call must propagate too.
    assert_eq!(
      get_stmt_eval_flags("export default { [/* @__PURE__ */ (() => 'k')()]: 1 }"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default { [/* @__PURE__ */ (() => 'k')()]: 1 }"),
      vec![true]
    );
    // GlobalVarAccess on a bare member-expr buried in a compound wrapper
    // must also propagate (same mechanism, different flag).
    assert_eq!(get_stmt_eval_flags("let a = { x: Proxy }"), vec![StmtEvalFlags::empty()]);
    assert_eq!(get_stmt_order_sensitivity("let a = { x: Proxy }"), vec![true]);
    assert_eq!(get_stmt_eval_flags("let a = [JSON.stringify]"), vec![StmtEvalFlags::empty()]);
    assert_eq!(get_stmt_order_sensitivity("let a = [JSON.stringify]"), vec![true]);
    // Nested compound: array inside object inside object — propagation must
    // walk through every layer.
    assert_eq!(
      get_stmt_eval_flags("export default { a: { b: [/* @__PURE__ */ (() => globalValue)()] } }"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity(
        "export default { a: { b: [/* @__PURE__ */ (() => globalValue)()] } }"
      ),
      vec![true]
    );
    // TS wrapper passthroughs (`SourceType::tsx()` in test helper).
    assert_eq!(
      get_stmt_eval_flags("export default (/* @__PURE__ */ (() => globalValue)() as string)"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity(
        "export default (/* @__PURE__ */ (() => globalValue)() as string)"
      ),
      vec![true]
    );
    assert_eq!(
      get_stmt_eval_flags(
        "export default (/* @__PURE__ */ (() => globalValue)() satisfies string)"
      ),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity(
        "export default (/* @__PURE__ */ (() => globalValue)() satisfies string)"
      ),
      vec![true]
    );
    assert_eq!(
      get_stmt_eval_flags("export default /* @__PURE__ */ (() => globalValue)()!"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default /* @__PURE__ */ (() => globalValue)()!"),
      vec![true]
    );
    // TSInstantiationExpression `f<T>` — must be peeled like the other TS
    // wrappers. (`<T>x` TSTypeAssertion is ambiguous with JSX under tsx()
    // and can't be expressed in this harness; `get_inner_expression()`
    // peels it identically in non-tsx contexts.)
    assert_eq!(
      get_stmt_eval_flags("export default /* @__PURE__ */ ((() => globalValue) as any)<string>()"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity(
        "export default /* @__PURE__ */ ((() => globalValue) as any)<string>()"
      ),
      vec![true]
    );
  }

  // Function bodies are not evaluated at the statement level — a pure
  // annotation inside an arrow/function body must NOT propagate up.
  #[test]
  fn test_pure_annotation_not_propagated_through_function_body() {
    assert_eq!(
      get_stmt_eval_flags("export default () => /* @__PURE__ */ pureCall()"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default () => /* @__PURE__ */ pureCall()"),
      vec![false]
    );
    assert_eq!(
      get_stmt_eval_flags("export default { foo: () => /* @__PURE__ */ pureCall() }"),
      vec![StmtEvalFlags::empty()]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default { foo: () => /* @__PURE__ */ pureCall() }"),
      vec![false]
    );
  }

  // A real side effect anywhere in a compound expression must surface as
  // Unknown — the order-sensitive reason propagation arms must not weaken this.
  #[test]
  fn test_compound_expr_side_effectful_operand_still_unknown() {
    assert!(has_side_effect_for_tree_shaking("let a = { foo: globalCall() }"));
    assert!(has_side_effect_for_tree_shaking("let a = [globalCall()]"));
    assert!(has_side_effect_for_tree_shaking("let a = (globalCall(), 1)"));
    assert!(has_side_effect_for_tree_shaking("let a = true ? globalCall() : null"));
  }

  // Strict on-demand order analysis needs a complete walk of the expressions that execute while a
  // top-level statement is evaluated. Each case below is one witness for one collector branch or
  // one regular-analyzer certification route that hides an eager read; the full syntax matrix
  // (60 forms) is maintained by the external order-fuzzer release gate, which deliberately keeps
  // syntax spellings that exercise an already-witnessed branch out of maintained suites.
  #[test]
  fn test_top_level_eager_order_reasons_cover_iife_and_member_wrappers() {
    let options = strict_on_demand_options(InnerOptions::default());
    for code in [
      // Arrow-callee arm of `visit_immediately_invoked_function`.
      "const value = (() => (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5))();",
      // Function-expression arm, block body.
      "const value = (function () { return (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); })();",
      // Formal-parameter walk of a directly invoked function.
      "const value = ((unused) => (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5))(0);",
      // Class-definition walk reached from inside an eagerly evaluated body.
      "const value = (() => class { static value = (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); })();",
    ] {
      assert_eager_reason_only(code, &options, StmtEvalFlags::empty());
    }

    let property_read_options = strict_on_demand_options(InnerOptions {
      property_read_side_effects: Some(PropertyReadSideEffects::False),
      ..InnerOptions::default()
    });
    for code in [
      // Member child hidden by the `propertyReadSideEffects: false` certification: array element,
      // object property value, computed member key, and computed data-property key.
      "const value = [(/* @__PURE__ */ globalThis.__orderRead?.() ?? 5)][0];",
      "const value = ({ value: (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5) }).value;",
      "const value = ({ 5: 5, 9: 9 })[(/* @__PURE__ */ globalThis.__orderRead?.() ?? 5)];",
      "const value = ({ [(/* @__PURE__ */ globalThis.__orderRead?.() ?? 5)]: 9 })[9] ?? 5;",
      // Pure-annotated call whose result is consumed through a member wrapper.
      "const value = (/* @__PURE__ */ make()).value;",
    ] {
      assert_eager_reason_only(code, &property_read_options, StmtEvalFlags::empty());
    }
  }

  #[test]
  fn test_top_level_eager_order_reasons_cover_bindings_assignments_and_pure_cjs_rhs() {
    let property_read_options = strict_on_demand_options(InnerOptions {
      property_read_side_effects: Some(PropertyReadSideEffects::False),
      ..InnerOptions::default()
    });
    for code in [
      "const { value = (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5) } = {};",
      "const { [(/* @__PURE__ */ globalThis.__orderRead?.() ?? 5)]: value } = { 5: 5 };",
    ] {
      assert_eager_reason_only(code, &property_read_options, StmtEvalFlags::empty());
    }

    let property_write_options = strict_on_demand_options(InnerOptions {
      property_write_side_effects: Some(PropertyWriteSideEffects::False),
      ..InnerOptions::default()
    });
    assert_eager_reason_only(
      "const value = (({}).value = (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5));",
      &property_write_options,
      StmtEvalFlags::empty(),
    );

    let pure_cjs_options = strict_on_demand_options(InnerOptions {
      unknown_global_side_effects: Some(false),
      property_write_side_effects: Some(PropertyWriteSideEffects::False),
      ..InnerOptions::default()
    });
    assert_eager_reason_only(
      "exports.value = [(/* @__PURE__ */ globalThis.__orderRead?.() ?? 5)][0];",
      &pure_cjs_options,
      StmtEvalFlags::PureCjs,
    );
  }

  #[test]
  fn test_top_level_eager_order_reasons_cover_manual_pure_call_new_and_tagged_template() {
    let make_options = strict_on_demand_options(InnerOptions {
      manual_pure_functions: Some(std::iter::once("make".to_string()).collect()),
      ..InnerOptions::default()
    });
    assert_last_statement_gets_eager_reason_only(
      "function make() { return { value: (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5) }; } const value = make().value;",
      &make_options,
      StmtEvalFlags::empty(),
    );
    assert_eager_reason_only("const value = make`value`;", &make_options, StmtEvalFlags::empty());

    let box_options = strict_on_demand_options(InnerOptions {
      manual_pure_functions: Some(std::iter::once("Box".to_string()).collect()),
      ..InnerOptions::default()
    });
    assert_last_statement_gets_eager_reason_only(
      "class Box { value = (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); } const value = new Box();",
      &box_options,
      StmtEvalFlags::empty(),
    );
  }

  #[test]
  fn test_manual_pure_chains_keep_eager_child_side_effects() {
    let options = Arc::new(NormalizedBundlerOptions {
      treeshake: InnerOptions {
        manual_pure_functions: Some(std::iter::once("make".to_string()).collect()),
        ..InnerOptions::default()
      }
      .into(),
      ..NormalizedBundlerOptions::default()
    });
    for code in [
      "make()[effect()];",
      "make(effect()).value;",
      "new (make()[effect()].Box)();",
      "make(effect());",
    ] {
      assert_eq!(
        get_stmt_eval_with_options(code, &options),
        vec![(StmtEvalFlags::UnknownSideEffect, true)],
        "{code}"
      );
    }
  }

  #[test]
  fn test_manual_pure_chains_drop_side_effect_free_spreads() {
    let options = Arc::new(NormalizedBundlerOptions {
      treeshake: InnerOptions {
        manual_pure_functions: Some(std::iter::once("make".to_string()).collect()),
        ..InnerOptions::default()
      }
      .into(),
      ..NormalizedBundlerOptions::default()
    });
    // Spreading an array/string/template literal iterates only built-in iterators, so a matched
    // manual-pure chain wrapping one stays removable (Rollup drops these too).
    for code in [
      "make(...[]).value;",
      "make(...'').value;",
      "make(...`literal`).value;",
      "make(...[1, 2]).value;",
    ] {
      assert_eq!(
        get_stmt_eval_with_options(code, &options),
        vec![(StmtEvalFlags::empty(), false)],
        "{code}"
      );
    }
    // The call-position form is likewise side-effect-free; reading the unresolved `make` global
    // only makes it order-sensitive.
    assert_eq!(
      get_stmt_eval_with_options("make(...[])();", &options),
      vec![(StmtEvalFlags::empty(), true)],
      "make(...[])();"
    );
    // A side-effectful spread element, or a non-literal (possibly user-iterable) operand, keeps the
    // statement — evaluating or iterating the operand may run arbitrary code.
    for code in [
      "make(...[effect()]).value;",
      "make(...effect()).value;",
      "make(...spreadable).value;",
      "make(...[...spreadable]).value;",
    ] {
      assert_eq!(
        get_stmt_eval_with_options(code, &options),
        vec![(StmtEvalFlags::UnknownSideEffect, true)],
        "{code}"
      );
    }
  }

  #[test]
  fn test_manual_pure_chains_without_eager_children_are_side_effect_free() {
    let options = Arc::new(NormalizedBundlerOptions {
      treeshake: InnerOptions {
        manual_pure_functions: Some(std::iter::once("make".to_string()).collect()),
        ..InnerOptions::default()
      }
      .into(),
      ..NormalizedBundlerOptions::default()
    });
    // A manual-pure root with no eagerly-evaluated child is side-effect-free (removable), across
    // bare calls, member reads, repeated/optional/chained calls, and tagged templates. `make` is
    // declared so it resolves locally and its read contributes no global-access order reason.
    for code in [
      "function make() {} make();",
      "function make() {} make.div;",
      "function make() {} make.div`x`;",
      "function make() {} make?.div();",
      "function make() {} make()();",
      "function make() {} make().div();",
    ] {
      assert_eq!(
        get_stmt_eval_with_options(code, &options).last(),
        Some(&(StmtEvalFlags::empty(), false)),
        "{code}"
      );
    }
    // Scoping: `manualPureFunctions` only touches listed names, so a call to an unlisted function
    // keeps its side effects.
    assert_eq!(
      get_stmt_eval_with_options("other();", &options).first().map(|(flags, _)| *flags),
      Some(StmtEvalFlags::UnknownSideEffect),
      "unlisted call must not be treated as pure"
    );
  }

  #[test]
  fn test_conditional_and_logical_iife_callees_behind_manual_pure_member() {
    // A bare conditional/logical-callee IIFE needs no collector arm: oxc's IIFE certification
    // recognizes only direct function/arrow callees, so the statement keeps `UnknownSideEffect`
    // and is order-sensitive through the regular analyzer alone.
    let options = strict_on_demand_options(InnerOptions::default());
    let direct_spelling =
      "const value = (true && (() => (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5)))();";
    assert_eq!(
      get_stmt_eval_with_options(direct_spelling, &options),
      vec![(StmtEvalFlags::UnknownSideEffect, true)]
    );
    assert_eq!(
      get_stmt_eval_with_top_level_eager_order_reasons(direct_spelling, &options),
      vec![(StmtEvalFlags::UnknownSideEffect, true)]
    );

    // Computed-key indirect IIFEs stay conservative under both analysis paths.
    let make_options = strict_on_demand_options(InnerOptions {
      manual_pure_functions: Some(std::iter::once("make".to_string()).collect()),
      ..InnerOptions::default()
    });
    for code in [
      "function make() {} const value = make[(true ? (() => (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5)) : (() => 9))()];",
      "function make() {} const value = make[(true && (() => (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5)))()];",
    ] {
      let regular = get_stmt_eval_with_options(code, &make_options);
      assert_eq!(regular.last(), Some(&(StmtEvalFlags::UnknownSideEffect, true)), "{code}");
      assert_eq!(
        get_stmt_eval_with_top_level_eager_order_reasons(code, &make_options),
        regular,
        "{code}"
      );
    }
  }

  // The same manual-pure member-root route, for the remaining eager-execution forms.
  #[test]
  fn test_eager_walk_covers_constructed_classes_literal_tags_and_assignment_callees() {
    let make_options = strict_on_demand_options(InnerOptions {
      manual_pure_functions: Some(std::iter::once("make".to_string()).collect()),
      ..InnerOptions::default()
    });
    for code in [
      // Instance field initializer runs at construction.
      "function make() {} const value = make[new class { k = (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); }().k];",
      // Constructor body runs at construction.
      "function make() {} const value = make[new class { constructor() { this.k = (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); } }().k];",
      // Constructor parameter defaults run at construction.
      "function make() {} const value = make[new class { constructor(k = (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5)) { this.k = k; } }().k];",
      // A conditional callee recurses into the constructed class through the existing arms.
      "function make() {} const value = make[new (true ? class { k = (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); } : class {})().k];",
      // A literal tag is called when the template evaluates.
      "function make() {} const value = make[((s) => (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5))`x`];",
      // An assignment-expression callee invokes its RHS.
      "function make() {} let assigned; const value = make[(assigned = () => (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5))()];",
      // Logical assignments are `AssignmentExpression`s, not `LogicalExpression`s.
      "function make() {} let assigned; const value = make[(assigned ??= () => (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5))()];",
    ] {
      let regular = get_stmt_eval_with_options(code, &make_options);
      assert_eq!(regular.last(), Some(&(StmtEvalFlags::UnknownSideEffect, true)), "{code}");
      assert_eq!(
        get_stmt_eval_with_top_level_eager_order_reasons(code, &make_options),
        regular,
        "{code}"
      );
    }
  }

  #[test]
  fn test_extended_top_level_reasons_do_not_leak_to_the_non_strict_default() {
    let manual_pure_tag = "function tag() { return (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); } class C { static value = tag``; }";
    let manual_pure_treeshake = || InnerOptions {
      manual_pure_functions: Some(std::iter::once("tag".to_string()).collect()),
      ..InnerOptions::default()
    };

    let default_options = Arc::new(NormalizedBundlerOptions {
      treeshake: manual_pure_treeshake().into(),
      ..NormalizedBundlerOptions::default()
    });
    let wrap_all_options = Arc::new(NormalizedBundlerOptions {
      treeshake: manual_pure_treeshake().into(),
      strict_execution_order: true,
      ..NormalizedBundlerOptions::default()
    });
    assert_eq!(
      get_stmt_eval_with_top_level_eager_order_reasons(manual_pure_tag, &default_options),
      vec![(StmtEvalFlags::empty(), false), (StmtEvalFlags::empty(), false)]
    );

    // Both strict plans read the same signal, so both collect the same reasons.
    let strict_on_demand = strict_on_demand_options(manual_pure_treeshake());
    for options in [&wrap_all_options, &strict_on_demand] {
      assert_last_statement_gets_eager_reason_only(
        manual_pure_tag,
        options,
        StmtEvalFlags::empty(),
      );
    }
  }

  #[test]
  fn test_top_level_eager_order_reason_walk_keeps_deferred_boundaries() {
    let options = strict_on_demand_options(InnerOptions::default());
    for code in [
      "const deferred = () => (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5);",
      "function deferred() { return (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); }",
      "class Deferred { value = (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); }",
      "class Deferred { method() { return (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); } }",
    ] {
      assert_eq!(
        get_stmt_eval_with_top_level_eager_order_reasons(code, &options),
        vec![(StmtEvalFlags::empty(), false)],
        "{code}"
      );
    }

    // `propertyReadSideEffects: false` promises that property reads run no observable user code,
    // so a getter body invoked through a certified read stays invisible here, exactly as it does
    // for `TopLevelImportReadDetector`. This is the option's documented contract, not a gap.
    let property_read_options = strict_on_demand_options(InnerOptions {
      property_read_side_effects: Some(PropertyReadSideEffects::False),
      ..InnerOptions::default()
    });
    assert_eq!(
      get_stmt_eval_with_top_level_eager_order_reasons(
        "const value = ({ get value() { return (/* @__PURE__ */ globalThis.__orderRead?.() ?? 5); } }).value;",
        &property_read_options,
      ),
      vec![(StmtEvalFlags::empty(), false)],
    );
  }

  #[test]
  fn test_cjs_pattern() {
    assert_eq!(
      get_stmt_eval_flags("Object.defineProperty(exports, \"__esModule\", { value: true })"),
      vec![StmtEvalFlags::UnknownSideEffect]
    );

    assert_eq!(
      get_stmt_eval_flags(
        r"
      exports.a = function test() {};
      exports['b'] = function () {
        console.log('b')
      };
      "
      ),
      vec![StmtEvalFlags::PureCjs, StmtEvalFlags::PureCjs]
    );

    assert_eq!(
      get_stmt_eval_flags("exports.a = global()"),
      vec![StmtEvalFlags::UnknownSideEffect | StmtEvalFlags::PureCjs]
    );

    assert_eq!(
      get_stmt_eval_flags("exports[test()] = true"),
      vec![StmtEvalFlags::UnknownSideEffect]
    );

    for code in ["{ exports.a = 1; foo(); }", "switch (0) { case 0: exports.a = 1; foo(); }"] {
      assert_eq!(
        get_stmt_eval_flags(code),
        vec![StmtEvalFlags::UnknownSideEffect | StmtEvalFlags::PureCjs],
        "{code}"
      );
    }

    assert_eq!(
      get_stmt_eval_flags(
        r"
      let a = {};
      Object.defineProperty(a, '__esModule', { value: true });
      "
      ),
      vec![StmtEvalFlags::empty(), StmtEvalFlags::UnknownSideEffect]
    );

    // `module.exports = ...` writes only the exports slot of the module object.
    assert_eq!(
      get_stmt_eval_flags(
        "module.exports = 1; module['exports'] = function () {}; module.exports = global()"
      ),
      vec![
        StmtEvalFlags::PureCjs,
        StmtEvalFlags::PureCjs,
        StmtEvalFlags::UnknownSideEffect | StmtEvalFlags::PureCjs
      ]
    );
    // `module.exports` can hold a value with a setter, and `module.foo` is not the exports slot.
    assert_eq!(
      get_stmt_eval_flags("module.exports.a = 1; module.foo = 1"),
      vec![StmtEvalFlags::UnknownSideEffect, StmtEvalFlags::UnknownSideEffect]
    );
    // A write of `exports.__proto__` sets the prototype, and a setter of the prototype can run code.
    assert_eq!(
      get_stmt_eval_flags("exports.__proto__ = {}; exports['__proto__'] = {}"),
      vec![StmtEvalFlags::UnknownSideEffect, StmtEvalFlags::UnknownSideEffect]
    );
    assert_eq!(get_stmt_order_sensitivity("exports.__proto__ = {}"), vec![true]);
    // The write reads the global `module`, so its order stays significant.
    assert_eq!(get_stmt_order_sensitivity("module.exports = 1; exports.a = 1"), vec![true, false]);
    // A compound operator converts the old value, and `valueOf` or `toString` can run code. A
    // logical operator converts nothing.
    assert_eq!(
      get_stmt_eval_flags(
        "module.exports += 1; exports.a -= 1; exports.a ||= 1; module.exports ??= 1; exports.a &&= 1"
      ),
      vec![
        StmtEvalFlags::UnknownSideEffect,
        StmtEvalFlags::UnknownSideEffect,
        StmtEvalFlags::PureCjs,
        StmtEvalFlags::PureCjs,
        StmtEvalFlags::PureCjs,
      ]
    );

    // A CJS export write must not stop the walk before a later unknown side effect.
    assert_eq!(
      get_stmt_eval_flags(
        r"
      if (true) { exports.a = 1; global() }
      switch (1) { case 1: exports.a = 1; global() }
      /* @__PURE__ */ pure(exports.a = 1, global());
      "
      ),
      vec![StmtEvalFlags::UnknownSideEffect | StmtEvalFlags::PureCjs; 3]
    );
  }

  #[test]
  fn test_resolved_require_calls() {
    let default_options = Arc::new(NormalizedBundlerOptions::default());
    assert_eq!(
      get_stmt_eval_flags_with_resolved_requires(
        r"
      require('./a');
      require('./a'), require('./b');
      (() => { require('./a'); })();
      if (require('./a')) require('./b');
      exports.a = require('./a');
      require('./a').b;
      require('./a', foo());
      require('./a')();
      foo(), require('./a');
      require(name);
      ",
        &default_options
      ),
      vec![
        StmtEvalFlags::empty(),
        StmtEvalFlags::empty(),
        StmtEvalFlags::empty(),
        StmtEvalFlags::empty(),
        StmtEvalFlags::PureCjs,
        // A named read of the result is a side effect under the default `propertyReadSideEffects`.
        StmtEvalFlags::UnknownSideEffect,
        // Oxc checks each argument of the call.
        StmtEvalFlags::UnknownSideEffect,
        StmtEvalFlags::UnknownSideEffect,
        StmtEvalFlags::UnknownSideEffect,
        // A call without a static request has no import record.
        StmtEvalFlags::UnknownSideEffect,
      ]
    );

    // A statement that only stores, discards or tests the result, or reads a property of it.
    assert_eq!(
      get_stmt_eval_flags_with_resolved_requires(
        r"
      var a = require('./a') || {};
      var b = { a: require('./a') }, c = [require('./b')];
      var d = typeof window === 'undefined' ? require('./a') : require('./b');
      module.exports = { a: require('./a') };
      !require('./a');
      exports.f ||= require('./a');
      return require('./a');
      ",
        &default_options
      ),
      vec![
        StmtEvalFlags::empty(),
        StmtEvalFlags::empty(),
        StmtEvalFlags::empty(),
        StmtEvalFlags::PureCjs,
        StmtEvalFlags::empty(),
        StmtEvalFlags::PureCjs,
        // A top-level CommonJS return still ends evaluation, even with a pure argument (#11402).
        StmtEvalFlags::UnknownSideEffect,
      ]
    );
    // Another use can run code of the required module, also where oxc counts the use of an unknown
    // value as side-effect free.
    assert_eq!(
      get_stmt_eval_flags_with_resolved_requires(
        r"
      const [a] = require('./a');
      const [, b] = require('./a'), [...c] = require('./b');
      var d; [d] = require('./a');
      String(require('./a'));
      isNaN(require('./a')), parseInt(require('./a')), Math.max(require('./a'));
      exports.e += require('./a');
      (() => String(require('./a')))();
      ",
        &default_options
      ),
      vec![
        StmtEvalFlags::UnknownSideEffect,
        StmtEvalFlags::UnknownSideEffect,
        StmtEvalFlags::empty(),
        StmtEvalFlags::UnknownSideEffect,
        StmtEvalFlags::UnknownSideEffect,
        StmtEvalFlags::UnknownSideEffect,
        StmtEvalFlags::UnknownSideEffect,
        StmtEvalFlags::UnknownSideEffect,
      ]
    );
    // A `return` in a nested statement can skip the rest of the module body.
    assert_eq!(
      get_stmt_eval_flags_with_resolved_requires("{ return require('./a'); }", &default_options),
      vec![StmtEvalFlags::UnknownSideEffect]
    );

    let property_read_options = Arc::new(NormalizedBundlerOptions {
      treeshake: InnerOptions {
        property_read_side_effects: Some(PropertyReadSideEffects::False),
        ..InnerOptions::default()
      }
      .into(),
      ..NormalizedBundlerOptions::default()
    });
    assert_eq!(
      get_stmt_eval_flags_with_resolved_requires(
        "require('./a').b; exports.b = require('./b').b;",
        &property_read_options
      ),
      vec![StmtEvalFlags::empty(), StmtEvalFlags::PureCjs]
    );
  }

  #[test]
  fn test_class_expr() {
    assert!(!has_side_effect_for_tree_shaking(
      r"
let remove14 = class {
	static [undefined] = 'x';
}

let remove15 = class {
	static [void 0] = 'x';
}

let remove15 = class {
	[void 0] = 'x';
}
    "
    ));
  }

  #[test]
  fn test_class_decorators() {
    assert!(has_side_effect_for_tree_shaking("function fn() {} @fn class Class {}"));
    assert!(has_side_effect_for_tree_shaking("function fn() {} var MyClass = @fn class {}"));
    assert!(has_side_effect_for_tree_shaking("function fn() {} class MyClass { @fn accessor x }"));
    assert!(has_side_effect_for_tree_shaking(
      "function fn() {} class MyClass { @fn static accessor x }"
    ));
    assert!(has_side_effect_for_tree_shaking("function fn() {} class MyClass { @fn method() {} }"));
    assert!(has_side_effect_for_tree_shaking("function fn() {} class MyClass { @fn field }"));
  }

  // #10104 follow-up: a class's definition-time-evaluated positions (heritage, computed keys,
  // static field/accessor initializers, static blocks, decorators) that read a whitelisted global
  // or carry a pure annotation make the class order-sensitive — the same treatment
  // `var x = Math.max(1, 2)` already gets. The three oxc-delegate arms (class declaration, class
  // expression, `export default class`) used to drop those reasons. The tree-shaking channel is
  // untouched: every side-effect-free class here keeps `StmtEvalFlags::empty()`.
  #[test]
  fn test_class_definition_time_order_sensitivity() {
    // Static field initializer reading a whitelisted global -> order-sensitive, and NOT a
    // tree-shaking side effect (so only the order-sensitive channel grew).
    assert_eq!(get_stmt_order_sensitivity("class C { static x = Math.max(1, 2) }"), vec![true]);
    assert_eq!(
      get_stmt_eval_flags("class C { static x = Math.max(1, 2) }"),
      vec![StmtEvalFlags::empty()]
    );
    // Static field initializer with a pure annotation (mirrors the object-literal case above).
    assert_eq!(
      get_stmt_order_sensitivity("class C { static x = /* @__PURE__ */ (() => globalValue)() }"),
      vec![true]
    );
    assert_eq!(
      get_stmt_eval_flags("class C { static x = /* @__PURE__ */ (() => globalValue)() }"),
      vec![StmtEvalFlags::empty()]
    );
    // Heritage (extends) reading a whitelisted global.
    assert_eq!(get_stmt_order_sensitivity("class C extends Object {}"), vec![true]);
    assert_eq!(get_stmt_eval_flags("class C extends Object {}"), vec![StmtEvalFlags::empty()]);
    // Computed key evaluating a global read.
    assert_eq!(get_stmt_order_sensitivity("class C { [Math.max(1, 2)]() {} }"), vec![true]);
    assert_eq!(
      get_stmt_eval_flags("class C { [Math.max(1, 2)]() {} }"),
      vec![StmtEvalFlags::empty()]
    );
    // Static block reading a global.
    assert_eq!(get_stmt_order_sensitivity("class C { static { Math.max(1, 2) } }"), vec![true]);
    // Class expression and `export default class` route through the same machinery.
    assert_eq!(
      get_stmt_order_sensitivity("const C = class { static x = Math.max(1, 2) }"),
      vec![true]
    );
    assert_eq!(
      get_stmt_order_sensitivity("export default class { static x = Math.max(1, 2) }"),
      vec![true]
    );
    assert_eq!(
      get_stmt_eval_flags("export default class { static x = Math.max(1, 2) }"),
      vec![StmtEvalFlags::empty()]
    );
  }

  // Positions that run at construction/call time — not class definition time — stay
  // order-insensitive, so on-demand wrapping is not needlessly triggered.
  #[test]
  fn test_class_non_definition_time_stays_order_insensitive() {
    assert_eq!(get_stmt_order_sensitivity("class C {}"), vec![false]);
    // Instance (non-static) field initializer runs in the constructor.
    assert_eq!(get_stmt_order_sensitivity("class C { x = Math.max(1, 2) }"), vec![false]);
    assert_eq!(get_stmt_eval_flags("class C { x = Math.max(1, 2) }"), vec![StmtEvalFlags::empty()]);
    assert_eq!(get_stmt_order_sensitivity("const C = class { x = Math.max(1, 2) }"), vec![false]);
    assert_eq!(
      get_stmt_order_sensitivity("export default class { x = Math.max(1, 2) }"),
      vec![false]
    );
    // Method body runs when invoked, not at definition time.
    assert_eq!(
      get_stmt_order_sensitivity("class C { m() { return Math.max(1, 2) } }"),
      vec![false]
    );
  }

  // The whole-class Oxc gate owns tree-shaking flags. The separate definition-time walk must
  // collect every order-sensitive reason without being stopped by a nested tree-shaking flag, and
  // must not turn a tree-shaking-only flag into an order-sensitive reason.
  #[test]
  fn test_class_definition_time_reason_walk_is_independent_of_tree_shaking() {
    let cjs_options = NormalizedBundlerOptions {
      treeshake: InnerOptions {
        unknown_global_side_effects: Some(false),
        property_write_side_effects: Some(PropertyWriteSideEffects::False),
        ..InnerOptions::default()
      }
      .into(),
      ..NormalizedBundlerOptions::default()
    };
    let cjs_options = Arc::new(cjs_options);
    for (code, expected_order_sensitive) in [
      ("export class C { static x = [exports.a = 1] }", false),
      ("export class C { static x = [exports.a = 1, Math.max(1, 2)] }", true),
      ("export class C { static x = [exports.a = 1, /* @__PURE__ */ (() => 1)()] }", true),
      ("export class C { static x = [Math.max(1, 2), exports.a = 1] }", true),
      ("export class C { static { { exports.a = 1; Math.max(1, 2) } } }", true),
      ("export class C { static { const x = 1; Math.max(x, 2) } }", true),
      ("export class C { static x = (({}).x = Math.max(1, 2)) }", true),
    ] {
      assert_eq!(
        get_stmt_eval_with_options(code, &cjs_options),
        vec![(StmtEvalFlags::empty(), expected_order_sensitive)],
        "{code}"
      );
    }

    let property_read_options = NormalizedBundlerOptions {
      treeshake: InnerOptions {
        property_read_side_effects: Some(PropertyReadSideEffects::False),
        ..InnerOptions::default()
      }
      .into(),
      ..NormalizedBundlerOptions::default()
    };
    let property_read_options = Arc::new(property_read_options);
    for (code, expected_order_sensitive) in [
      ("class C { static { const [x = 1] = [] } }", false),
      ("class C { static { const [x = Math.max(1, 2)] = [] } }", true),
      ("class C { static x = ({})[Math.max(1, 2)] }", true),
    ] {
      assert_eq!(
        get_stmt_eval_with_options(code, &property_read_options),
        vec![(StmtEvalFlags::empty(), expected_order_sensitive)],
        "{code}"
      );
    }

    assert_eq!(
      get_stmt_eval_with_options(
        "class C { static x = (() => Math.max(1, 2))() }",
        &Arc::new(NormalizedBundlerOptions::default()),
      ),
      vec![(StmtEvalFlags::empty(), true)]
    );
    assert_eq!(
      get_stmt_eval_with_options(
        "class C { static x = () => Math.max(1, 2) }",
        &Arc::new(NormalizedBundlerOptions::default()),
      ),
      vec![(StmtEvalFlags::empty(), false)]
    );
  }

  #[test]
  fn test_chain_root_ident() {
    assert_eq!(chain_root_ident_helper("a.b"), "a");
    assert_eq!(chain_root_ident_helper("styled?.div()"), "styled");
    assert_eq!(chain_root_ident_helper("styled()"), "styled");
    assert_eq!(chain_root_ident_helper("styled().div"), "styled");
    assert_eq!(chain_root_ident_helper("styled()()"), "styled");
  }

  fn chain_root_ident_helper(code: &str) -> String {
    let allocator = oxc::allocator::Allocator::default();
    let parser = Parser::new(&allocator, code, SourceType::ts());
    let expr = parser.parse_expression().unwrap();
    super::chain_root_ident(&expr).unwrap().to_string()
  }

  fn get_stmt_eval_with_namespaces(
    code: &str,
    namespaces: &[&str],
    deferred: &[&str],
  ) -> Vec<(StmtEvalFlags, bool)> {
    let source_type = SourceType::tsx();
    let mut ast = EcmaCompiler::parse("<Noop>", code, source_type).unwrap();
    let program = ast.program();
    let semantic = EcmaAst::make_semantic(program);
    let scoping = semantic.into_scoping();
    let ast_scopes = AstScopes::new(scoping);

    let to_symbol_set = |names: &[&str]| {
      names
        .iter()
        .map(|name| {
          ast_scopes
            .scoping()
            .get_root_binding((*name).into())
            .unwrap_or_else(|| panic!("`{name}` should be a root binding of {code:?}"))
        })
        .collect::<rustc_hash::FxHashSet<_>>()
    };
    let namespace_ids = to_symbol_set(namespaces);
    let deferred_ids = to_symbol_set(deferred);

    let options = Arc::new(NormalizedBundlerOptions::default());
    let flags = FlatOptions::from_shared_options(&options);
    program
      .body
      .iter()
      .map(|stmt| {
        let mut analyzer =
          StmtEvalAnalyzer::new(&ast_scopes, flags, &options, None, Some(&namespace_ids), None);
        if !deferred_ids.is_empty() {
          analyzer = analyzer.with_deferred_namespaces(&deferred_ids);
        }
        let facts = analyzer.analyze_stmt(stmt);
        (facts.tree_shaking_flags(), facts.is_order_sensitive())
      })
      .collect_vec()
  }

  #[test]
  fn test_namespace_reads_in_nested_expressions() {
    for code in [
      "import * as ns from './ns.js'; const wrap = (x) => x; export const x = /* @__PURE__ */ wrap({ a: ns.f, fn: () => ns.g() });",
      "import * as ns from './ns.js'; const x = [ns.f, ns.g];",
      "import * as ns from './ns.js'; ns.f, ns.g;",
      "import * as ns from './ns.js'; let c; const x = c ? ns.f : ns.g;",
      "import * as ns from './ns.js'; const x = ns.f || ns.g;",
      "import * as ns from './ns.js'; const x = !ns.f;",
      "import * as ns from './ns.js'; const x = void ns.f;",
      "import * as ns from './ns.js'; const x = typeof ns.f;",
      "import * as ns from './ns.js'; const x = ns.f === ns.g;",
      "import * as ns from './ns.js'; class B {} const x = /* @__PURE__ */ new B({ a: ns.f });",
      "import * as ns from './ns.js'; const x = { ...{ a: ns.f } };",
      "import * as ns from './ns.js'; const x = { a: (ns).f };",
    ] {
      let results = get_stmt_eval_with_namespaces(code, &["ns"], &[]);
      assert_eq!(results.last().map(|(flags, _)| *flags), Some(StmtEvalFlags::empty()), "{code}");
    }

    // Soundness: genuinely potentially side-effectful forms must stay UnknownSideEffect.
    for code in [
      "import * as ns from './ns.js'; const x = { a: ns.a.b };",
      "import * as ns from './ns.js'; const x = { a: ns[effect()] };",
      "import * as ns from './ns.js'; const x = { ...ns };",
      "import * as ns from './ns.js'; const x = { ...{ get a() { return ns.f; } } };",
      "import * as ns from './ns.js'; const x = +ns.f;",
      "import * as ns from './ns.js'; const x = ns.f + 1;",
      "import * as ns from './ns.js'; const x = `${ns.f}`;",
    ] {
      let results = get_stmt_eval_with_namespaces(code, &["ns"], &[]);
      assert_eq!(
        results.last().map(|(flags, _)| *flags),
        Some(StmtEvalFlags::UnknownSideEffect),
        "{code}"
      );
    }

    // Deferred namespace reads evaluate the deferred module and must stay side-effectful.
    for code in [
      "import * as ns from './ns.js'; const x = { a: ns.f };",
      "import * as ns from './ns.js'; const wrap = (x) => x; const x = /* @__PURE__ */ wrap({ a: ns.f });",
      "import * as ns from './ns.js'; ns.f, ns.g;",
    ] {
      let results = get_stmt_eval_with_namespaces(code, &["ns"], &["ns"]);
      assert_eq!(
        results.last().map(|(flags, _)| *flags),
        Some(StmtEvalFlags::UnknownSideEffect),
        "{code}"
      );
    }
  }

  #[test]
  fn test_global_this_known_global_member_access() {
    for code in [
      "const a = globalThis.File;",
      "const a = globalThis.RegExp;",
      "const a = globalThis.URL;",
      "const a = globalThis.URLSearchParams;",
      "const a = globalThis.Uint8Array;",
      "const a = globalThis['File'];",
      "const a = globalThis[`File`];",
      "const a = globalThis.undefined;",
      "const a = globalThis.globalThis.File;",
      "const a = globalThis?.File;",
      "const a = (globalThis).File;",
      "const a = globalThis.Array.isArray;",
      "const a = globalThis.Number.MAX_SAFE_INTEGER;",
      "const a = globalThis.Object.prototype.hasOwnProperty;",
      "const wrap = (x) => x; export const F = /* @__PURE__ */ wrap(globalThis.File, { deep: globalThis.Array.from });",
    ] {
      let results =
        get_stmt_eval_with_options(code, &Arc::new(NormalizedBundlerOptions::default()));
      assert_eq!(results.last(), Some(&(StmtEvalFlags::empty(), true)), "{code}");
    }

    // Unknown properties, prototype accessors, computed keys, and shadowed `globalThis` stay
    // conservatively side-effectful.
    for code in [
      "const a = globalThis.customGetter;",
      "const a = globalThis.Object.test;",
      "const a = globalThis.Object.prototype.two;",
      "const a = globalThis.Object.prototype.__proto__;",
      "const a = globalThis.Function.prototype.caller;",
      "const a = globalThis.File.unknown;",
      "const a = globalThis[key()];",
      "const globalThis = {}; const a = globalThis.File;",
    ] {
      let results =
        get_stmt_eval_with_options(code, &Arc::new(NormalizedBundlerOptions::default()));
      assert_eq!(
        results.last().map(|(flags, _)| *flags),
        Some(StmtEvalFlags::UnknownSideEffect),
        "{code}"
      );
    }
  }
}
