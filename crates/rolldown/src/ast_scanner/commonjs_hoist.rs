//! The module-local half of the CommonJS hoisting predicate.
//!
//! A hoisted module has no exports object, so the scanner accepts a CommonJS module only when
//! every use of `exports`, `module` and `require` is a use that plain top-level bindings can
//! model. See internal-docs/commonjs-hoisting/implementation.md.

use oxc::allocator::GetAddress;
use oxc::ast::{
  AstKind, MemberExpressionKind,
  ast::{self, Expression, IdentifierReference},
};
use oxc::semantic::{NodeId, Reference, SymbolId};
use oxc_str::{CompactStr, JSStr};
use rolldown_common::{
  CommonjsHoistInfo, EcmaModuleAstUsage, LocalExport, StmtInfoIdx, SymbolRefFlags,
};
use rolldown_utils::ecmascript::is_validate_identifier_name;
use rustc_hash::{FxHashMap, FxHashSet};

use super::AstScanner;

#[derive(Debug, Default)]
pub struct CommonjsHoistAnalyzer {
  /// The module uses `exports`, `module` or `require` in a way that plain bindings cannot model.
  bailout: bool,
  /// The facades of `module.exports.<name> = ...`. The scanner keeps the facades of
  /// `exports.<name> = ...` in `ScanResult::commonjs_exports`.
  module_exports_facades: FxHashMap<CompactStr, Vec<LocalExport>>,
  /// Every name that the module accesses as `exports.<name>` or `module.exports.<name>`.
  accessed_names: FxHashSet<CompactStr>,
  /// The number of writes of each name, for all write forms.
  write_counts: FxHashMap<CompactStr, u32>,
  /// The names with a write that is not a module-level `exports.<name> = <value>;` statement. Such
  /// a write can be skipped, for example in a branch or in a function that nothing calls.
  names_written_in_nested_code: FxHashSet<CompactStr>,
  /// The top-level statements that read `exports.<name>`, with the names they read.
  reads: Vec<(StmtInfoIdx, CompactStr)>,
  /// The current top-level statement writes an export.
  stmt_writes_export: bool,
  /// The current top-level statement reads the `this` of a function, not the `this` of a class.
  /// See `AstScanner::is_nested_this_inside_class`.
  stmt_reads_function_this: bool,
  /// The names with a write whose value can read `this`. See `CommonjsHoistInfo::may_read_this`.
  may_read_this: FxHashSet<CompactStr>,
  /// The names with a write of a local binding. Whether the binding can read `this` is known
  /// only at the end of the scan, for example `NeverReadsThis`.
  binding_values: Vec<(CompactStr, SymbolId)>,
}

impl CommonjsHoistAnalyzer {
  pub fn bail(&mut self) {
    self.bailout = true;
  }

  /// An exported function that reads `this` can expect `this` to be the exports object, and a
  /// hoisted module has no exports object.
  pub fn on_stmt_end(&mut self) {
    if self.stmt_writes_export && self.stmt_reads_function_this {
      self.bailout = true;
    }
    self.stmt_writes_export = false;
    self.stmt_reads_function_this = false;
  }

  pub fn on_function_this(&mut self) {
    self.stmt_reads_function_this = true;
  }

  pub fn add_module_exports_facade(&mut self, name: CompactStr, local_export: LocalExport) {
    self.module_exports_facades.entry(name).or_default().push(local_export);
  }

  /// The names whose constant must not be inlined: a name with more than one write, or with a
  /// write that can be skipped. A hoisted binding has the value `undefined` until its write runs.
  pub fn names_with_unsafe_constants(&self) -> impl Iterator<Item = &CompactStr> {
    self
      .write_counts
      .iter()
      .filter(|(name, count)| **count > 1 || self.names_written_in_nested_code.contains(*name))
      .map(|(name, _)| name)
  }

  pub fn module_exports_facades(&self) -> &FxHashMap<CompactStr, Vec<LocalExport>> {
    &self.module_exports_facades
  }

  /// Returns the hoisting facts, or `None` if the module cannot hoist. `exports_facades` are the
  /// facades of `exports.<name> = ...`. `never_reads_this` tells if a local binding cannot read
  /// `this` when an importer calls it through an object.
  pub fn finish(
    mut self,
    exports_facades: &FxHashMap<CompactStr, Vec<LocalExport>>,
    never_reads_this: impl Fn(SymbolId) -> bool,
  ) -> Option<CommonjsHoistInfo> {
    if self.bailout {
      return None;
    }
    let mut exports: Vec<(CompactStr, Vec<LocalExport>)> = Vec::new();
    let names = exports_facades.keys().chain(self.module_exports_facades.keys());
    for name in names.collect::<FxHashSet<_>>() {
      let mut facades = exports_facades
        .get(name)
        .into_iter()
        .chain(self.module_exports_facades.get(name))
        .flatten()
        .copied()
        .collect::<Vec<_>>();
      facades.sort_by_key(|local_export| local_export.span.start);
      exports.push((name.clone(), facades));
    }
    // A read of a name that no plain write declares has no binding to read.
    if self.accessed_names.iter().any(|name| !exports.iter().any(|(export, _)| export == name)) {
      return None;
    }
    exports.sort_by_key(|(_, facades)| facades[0].span.start);
    for (name, symbol_id) in self.binding_values {
      if !never_reads_this(symbol_id) {
        self.may_read_this.insert(name);
      }
    }
    Some(CommonjsHoistInfo { exports, reads: self.reads, may_read_this: self.may_read_this })
  }
}

impl<'me, 'ast: 'me> AstScanner<'me, 'ast> {
  /// Analyzes a global `exports` reference. Only `exports.<name>` is allowed.
  pub fn analyze_hoist_exports_ref(&mut self, ident_ref: &IdentifierReference) {
    let parent_index = self.visit_path.len().wrapping_sub(1);
    if !self.is_object_of_member_at(parent_index, ident_ref.node_id()) {
      self.bail_hoisting();
      return;
    }
    self.analyze_hoist_export_member(parent_index);
  }

  /// Analyzes a global `module` reference. Only `module.exports.<name>` is allowed.
  pub fn analyze_hoist_module_ref(&mut self, ident_ref: &IdentifierReference) {
    let parent_index = self.visit_path.len().wrapping_sub(1);
    let is_module_exports = self.is_object_of_member_at(parent_index, ident_ref.node_id())
      && self.visit_path[parent_index].as_member_expression_kind().is_some_and(|member| {
        !member.optional() && member.static_property_name().is_some_and(|name| name == "exports")
      });
    let grandparent_index = parent_index.wrapping_sub(1);
    if !is_module_exports
      || !self.is_object_of_member_at(grandparent_index, self.visit_path[parent_index].node_id())
    {
      self.bail_hoisting();
      return;
    }
    self.analyze_hoist_export_member(grandparent_index);
  }

  /// Analyzes a global `require` reference. Only a direct `require(...)` call is allowed:
  /// `require.cache`, `require.resolve` and `require` as a value inspect the module system.
  pub fn analyze_hoist_require_ref(&mut self, ident_ref: &IdentifierReference) {
    let is_direct_call = matches!(
      self.visit_path.last(),
      Some(AstKind::CallExpression(call_expr))
        if call_expr.callee.node_id() == ident_ref.node_id() && !call_expr.optional
    );
    if !is_direct_call {
      self.bail_hoisting();
    }
  }

  fn bail_hoisting(&mut self) {
    if let Some(hoist) = self.commonjs_hoist.as_mut() {
      hoist.bail();
    }
  }

  /// Whether the node at `visit_path[index]` is a member expression whose object is `object`.
  fn is_object_of_member_at(&self, index: usize, object: NodeId) -> bool {
    self
      .visit_path
      .get(index)
      .and_then(AstKind::as_member_expression_kind)
      .is_some_and(|member| member.object().node_id() == object)
  }

  /// Analyzes `exports.<name>` or `module.exports.<name>`, which is `visit_path[member_index]`.
  fn analyze_hoist_export_member(&mut self, member_index: usize) {
    let Some(member) =
      self.visit_path.get(member_index).and_then(AstKind::as_member_expression_kind)
    else {
      self.bail_hoisting();
      return;
    };
    // Rolldown stores export names as UTF-8, so a name with a lone surrogate is not static here.
    let name = member.static_property_name().and_then(JSStr::as_str);
    let Some(name) = name.filter(|name| is_hoistable_export_name(name)) else {
      self.bail_hoisting();
      return;
    };
    if member.optional() {
      self.bail_hoisting();
      return;
    }
    let name = CompactStr::from(name);
    let parent = member_index.checked_sub(1).and_then(|index| self.visit_path.get(index));
    let access = classify_member_access(&member, parent);
    let value = match access {
      MemberAccess::Write { assignment: Some(assign_expr) }
        if assign_expr.operator == ast::AssignmentOperator::Assign =>
      {
        self.classify_export_value(&assign_expr.right)
      }
      _ => ExportValue::MayReadThis,
    };
    let is_module_level_write = matches!(access, MemberAccess::Write { .. })
      && matches!(
        self.visit_path.get(..member_index),
        Some([AstKind::ExpressionStatement(_), AstKind::AssignmentExpression(assign_expr)])
          if assign_expr.operator == ast::AssignmentOperator::Assign
      );
    // Until the first own write, `exports.toString` reads the function that the exports object
    // inherits from `Object.prototype`, but the binding is `undefined`. A module-level write runs
    // before an importer can read the export, so such a name allows no other access. See
    // internal-docs/commonjs-hoisting/design.md, principle 7.
    if is_object_prototype_property(&name) && !is_module_level_write {
      self.bail_hoisting();
      return;
    }
    let current_stmt_idx = self.current_stmt_idx;
    let Some(hoist) = self.commonjs_hoist.as_mut() else { return };
    match access {
      MemberAccess::Write { assignment } => {
        // `exports.v = require('./v').v` re-exports another CommonJS module. v1 keeps the wrapper
        // for it, the same as webpack.
        if assignment.is_some_and(|assign_expr| is_require_call_chain(&assign_expr.right)) {
          hoist.bail();
        }
        match value {
          ExportValue::NeverReadsThis => {}
          ExportValue::Binding(symbol_id) => hoist.binding_values.push((name.clone(), symbol_id)),
          ExportValue::MayReadThis => {
            hoist.may_read_this.insert(name.clone());
          }
        }
        hoist.stmt_writes_export = true;
        *hoist.write_counts.entry(name.clone()).or_default() += 1;
        if !is_module_level_write {
          hoist.names_written_in_nested_code.insert(name.clone());
        }
      }
      // A call through the exports object passes the exports object as `this`, and `delete`
      // removes a property. A binding can model neither.
      MemberAccess::CallOrDelete => hoist.bail(),
      MemberAccess::Read => hoist.reads.push((current_stmt_idx, name.clone())),
    }
    hoist.accessed_names.insert(name);
  }

  /// Makes the hoisting facts at the end of the scan.
  pub fn finish_commonjs_hoist_analysis(
    &mut self,
    is_commonjs: bool,
  ) -> Option<Box<CommonjsHoistInfo>> {
    let hoist = self.commonjs_hoist.take()?;
    let usage = self.result.ast_usage;
    let can_hoist = is_commonjs
      && self.esm_import_keyword.is_none()
      && !self.result.ecma_view_meta.has_eval()
      && self.top_level_this_expr_set.is_empty()
      && !usage.intersects(
        EcmaModuleAstUsage::TopLevelReturn
          | EcmaModuleAstUsage::EsModuleFlag
          | EcmaModuleAstUsage::IsCjsReexport
          | EcmaModuleAstUsage::HmrSelfAccept
          | EcmaModuleAstUsage::HmrAcceptExports,
      );
    if !can_hoist {
      return None;
    }
    let symbol_ref_db = &self.result.symbol_ref_db;
    let constants = &self.result.constant_export_map;
    hoist
      .finish(&self.result.commonjs_exports, |symbol_id| {
        // A function that never reads `this`, a constant, or a class: a call through an object
        // passes a `this` that the value never reads, or it throws.
        let scoping = symbol_ref_db.scoping();
        symbol_ref_db
          .flags
          .get(&symbol_id)
          .is_some_and(|flags| flags.contains(SymbolRefFlags::NeverReadsThis))
          || constants.contains_key(&symbol_id)
          || (scoping.symbol_flags(symbol_id).is_class()
            && !scoping.get_resolved_references(symbol_id).any(Reference::is_write))
      })
      .map(Box::new)
  }

  /// Whether the value of an export write can read `this` when an importer calls it as `m.f()`.
  fn classify_export_value(&self, value: &Expression<'ast>) -> ExportValue {
    match value {
      // `on_stmt_end` keeps `this` out of each function in a statement that writes an export,
      // and an arrow function reads the `this` of the scope that makes it.
      Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => {
        ExportValue::NeverReadsThis
      }
      // A call of one of these values throws, with or without hoisting.
      Expression::BooleanLiteral(_)
      | Expression::NullLiteral(_)
      | Expression::NumericLiteral(_)
      | Expression::BigIntLiteral(_)
      | Expression::StringLiteral(_)
      | Expression::TemplateLiteral(_)
      | Expression::RegExpLiteral(_)
      | Expression::ObjectExpression(_)
      | Expression::ArrayExpression(_)
      | Expression::ClassExpression(_)
      | Expression::UnaryExpression(_)
      | Expression::BinaryExpression(_)
      | Expression::UpdateExpression(_) => ExportValue::NeverReadsThis,
      Expression::Identifier(id) => match self.resolve_symbol_from_reference(id) {
        Some(symbol_id) => ExportValue::Binding(symbol_id),
        None if matches!(id.name.as_str(), "undefined" | "NaN" | "Infinity") => {
          ExportValue::NeverReadsThis
        }
        None => ExportValue::MayReadThis,
      },
      _ => ExportValue::MayReadThis,
    }
  }
}

/// `__esModule` and `default` drive the interop at every import site, and `__proto__` sets the
/// prototype of the exports object. A binding can model none of them.
fn is_hoistable_export_name(name: &str) -> bool {
  is_validate_identifier_name(name) && !matches!(name, "__esModule" | "default" | "__proto__")
}

/// The properties that an exports object inherits from `Object.prototype`. `__proto__` is not
/// here, because `is_hoistable_export_name` rejects it.
fn is_object_prototype_property(name: &str) -> bool {
  matches!(
    name,
    "constructor"
      | "hasOwnProperty"
      | "isPrototypeOf"
      | "propertyIsEnumerable"
      | "toLocaleString"
      | "toString"
      | "valueOf"
      | "__defineGetter__"
      | "__defineSetter__"
      | "__lookupGetter__"
      | "__lookupSetter__"
  )
}

enum MemberAccess<'ast> {
  /// `assignment` is the assignment expression whose target is the member, if there is one.
  Write {
    assignment: Option<&'ast ast::AssignmentExpression<'ast>>,
  },
  CallOrDelete,
  Read,
}

/// What an export write can give as `this` to the function in its value.
enum ExportValue {
  NeverReadsThis,
  /// A local binding: the value reads no `this` if the binding is `NeverReadsThis`.
  Binding(SymbolId),
  MayReadThis,
}

fn classify_member_access<'ast>(
  member: &MemberExpressionKind<'ast>,
  parent: Option<&AstKind<'ast>>,
) -> MemberAccess<'ast> {
  let Some(parent) = parent else { return MemberAccess::Read };
  if member.is_assigned_to_in_parent(parent) {
    let assignment = match *parent {
      AstKind::AssignmentExpression(assign_expr) => Some(assign_expr),
      _ => None,
    };
    return MemberAccess::Write { assignment };
  }
  match parent {
    AstKind::CallExpression(call_expr) if call_expr.callee.address() == member.address() => {
      MemberAccess::CallOrDelete
    }
    AstKind::TaggedTemplateExpression(tagged) if tagged.tag.address() == member.address() => {
      MemberAccess::CallOrDelete
    }
    AstKind::UnaryExpression(unary) if unary.operator == ast::UnaryOperator::Delete => {
      MemberAccess::CallOrDelete
    }
    _ => MemberAccess::Read,
  }
}

/// `require('x')`, `require('x').a` or `require('x').a.b`.
fn is_require_call_chain(expr: &Expression) -> bool {
  let mut expr = expr;
  loop {
    match expr {
      Expression::StaticMemberExpression(member) => expr = &member.object,
      Expression::ComputedMemberExpression(member) => expr = &member.object,
      Expression::CallExpression(call_expr) => {
        return call_expr.callee.get_identifier_reference().is_some_and(|id| id.name == "require");
      }
      _ => return false,
    }
  }
}
