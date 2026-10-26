//! Names the exports that each `require()` result reads, for `treeshake.commonjs.requireUsage`.
//! See internal-docs/commonjs-require-tracking/implementation.md.

use oxc::{
  ast::{
    AstKind,
    ast::{self, AssignmentOperator, Expression, IdentifierReference, PropertyKey},
  },
  semantic::{NodeId, Reference, SymbolId},
};
use rolldown_common::{
  EcmaViewMeta, ImportRecordIdx, ImportRecordMeta, RequireNamedRead, SymbolRef, SymbolRefFlags,
};
use rustc_hash::FxHashMap;

use super::{AstScanner, cjs_export_analyzer::exact_property_name};

#[derive(Debug, Default)]
pub struct RequireUsage {
  /// `treeshake.commonjs.requireUsage`. The other fields stay empty when it is off.
  pub enabled: bool,
  /// Bindings that hold a `require()` result, e.g. `lib` in `const lib = require('./lib.js')`.
  bindings: FxHashMap<SymbolId, RequireBinding>,
  /// The facade symbol of `foo` and the local `bar` of each `exports.foo = bar` write.
  export_aliases: Vec<(SymbolId, SymbolId)>,
}

#[derive(Debug)]
struct RequireBinding {
  record: ImportRecordIdx,
  /// The number of references that read named properties. A reference that the scanner did not
  /// visit, e.g. one before the declaration, makes it smaller than the number of references.
  named_reads: usize,
}

impl RequireUsage {
  pub fn new(enabled: bool) -> Self {
    Self { enabled, ..Self::default() }
  }
}

impl<'me, 'ast: 'me> AstScanner<'me, 'ast> {
  /// Records the reads of the `require()` call at the end of `visit_path`. A record that gets no
  /// entry in `require_named_reads` is untracked, and the link stage keeps every export of its
  /// module.
  pub(super) fn track_require_call(
    &mut self,
    call_expr: &ast::CallExpression<'ast>,
    record: ImportRecordIdx,
  ) {
    // `require('./lib.js');` reads nothing.
    if self.result.import_records[record].meta.contains(ImportRecordMeta::IsRequireUnused) {
      self.result.require_named_reads.insert(record, Vec::new());
      return;
    }
    let Some((parent_idx, child_id)) =
      self.parent_skipping_parens(self.visit_path.len() - 1, call_expr.node_id())
    else {
      return;
    };
    let parent = self.visit_path[parent_idx];
    if let AstKind::VariableDeclarator(declarator) = parent {
      if declarator.init.as_ref().is_none_or(|init| init.node_id() != child_id) {
        return;
      }
      match &declarator.id {
        // `const lib = require('./lib.js')`
        ast::BindingPattern::BindingIdentifier(id) => {
          let symbol_id = id.symbol_id();
          if self.is_trackable_require_binding(parent_idx, symbol_id) {
            self
              .require_usage
              .bindings
              .insert(symbol_id, RequireBinding { record, named_reads: 0 });
            self.result.require_named_reads.insert(record, Vec::new());
          }
        }
        // `const { foo } = require('./lib.js')`
        ast::BindingPattern::ObjectPattern(pattern) => {
          if let Some(reads) = object_pattern_reads(pattern) {
            self.result.require_named_reads.insert(record, reads);
          }
        }
        ast::BindingPattern::ArrayPattern(_) | ast::BindingPattern::AssignmentPattern(_) => {}
      }
    } else if let Some(read) = self.member_read(parent_idx, &parent, child_id) {
      // `require('./lib.js').foo`
      self.result.require_named_reads.insert(record, vec![read]);
    }
  }

  /// Records the reads of one reference to a require binding. Any read that is not named makes
  /// the record untracked.
  pub(super) fn track_require_binding_reference(&mut self, ident: &IdentifierReference) {
    if self.require_usage.bindings.is_empty() {
      return;
    }
    let Some(symbol_id) = self.resolve_symbol_from_reference(ident) else {
      return;
    };
    let Some(record) = self.require_usage.bindings.get(&symbol_id).map(|binding| binding.record)
    else {
      return;
    };
    if let Some(reads) = self.binding_reference_reads(ident) {
      if let Some(binding) = self.require_usage.bindings.get_mut(&symbol_id) {
        binding.named_reads += 1;
      }
      self.result.require_named_reads.entry(record).or_default().extend(reads);
    } else {
      self.require_usage.bindings.remove(&symbol_id);
      self.result.require_named_reads.remove(&record);
    }
  }

  /// Runs after the scanner visits the whole module.
  pub(super) fn finalize_require_usage(&mut self) {
    if !self.require_usage.enabled {
      return;
    }
    let bindings = std::mem::take(&mut self.require_usage.bindings);
    if self.result.ecma_view_meta.contains(EcmaViewMeta::Eval) {
      // A direct `eval` can read any binding in scope.
      self.result.require_named_reads.clear();
    } else {
      let scoping = self.result.symbol_ref_db.scoping();
      for (symbol_id, binding) in bindings {
        if binding.named_reads != scoping.get_resolved_reference_ids(symbol_id).len() {
          self.result.require_named_reads.remove(&binding.record);
        }
      }
      for reads in self.result.require_named_reads.values_mut() {
        reads.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        reads.dedup_by(|next, kept| {
          let same = next.name == kept.name;
          if same {
            kept.called |= next.called;
          }
          same
        });
      }
    }

    // `exports.foo = bar`: calling `foo` runs `bar`.
    for (facade, local) in std::mem::take(&mut self.require_usage.export_aliases) {
      let local_ref: SymbolRef = (self.immutable_ctx.idx, local).into();
      if local_ref
        .flags(&self.result.symbol_ref_db)
        .is_some_and(|flags| flags.contains(SymbolRefFlags::NeverReadsThis))
      {
        let facade_ref: SymbolRef = (self.immutable_ctx.idx, facade).into();
        facade_ref.flags_mut(&mut self.result.symbol_ref_db).insert(SymbolRefFlags::NeverReadsThis);
      }
    }
  }

  /// Called for each `exports.foo = <value>` write. It records `exports.foo = bar`, so that
  /// `finalize_require_usage` can copy `NeverReadsThis` from `bar` to the facade symbol of `foo`.
  pub(super) fn record_commonjs_export_alias(
    &mut self,
    facade: SymbolId,
    value: &Expression<'ast>,
  ) {
    if !self.require_usage.enabled {
      return;
    }
    if let Expression::Identifier(local) = value
      && let Some(local_symbol) = self.resolve_symbol_from_reference(local)
      && self.is_root_symbol(local_symbol)
    {
      self.require_usage.export_aliases.push((facade, local_symbol));
    }
  }

  /// `exports.foo = function () {}` or `exports.foo = () => {}`, in a statement that reads no
  /// `this` inside a function: a call of `foo` through the exports object reads no `this`.
  pub(super) fn mark_commonjs_export_never_reads_this(&mut self, expr: &Expression<'ast>) {
    if !self.require_usage.enabled {
      return;
    }
    let Expression::AssignmentExpression(assign) = expr else {
      return;
    };
    if assign.operator != AssignmentOperator::Assign
      || !matches!(
        assign.right,
        Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_)
      )
    {
      return;
    }
    let Some(member) = assign.left.as_member_expression() else {
      return;
    };
    let Expression::Identifier(object) = member.object() else {
      return;
    };
    if object.name != "exports" || !self.is_global_identifier_reference(object) {
      return;
    }
    // The visit of this statement pushed the last facade symbol of the name. `static_property_info`
    // gives the name that the facade got.
    if let Some(facade) = member
      .static_property_info()
      .and_then(|(_, name)| name.as_str())
      .and_then(|name| self.result.commonjs_exports.get(name))
      .and_then(|exports| exports.last())
      .map(|export| export.referenced)
    {
      facade.flags_mut(&mut self.result.symbol_ref_db).insert(SymbolRefFlags::NeverReadsThis);
    }
  }

  /// A binding qualifies when no code can give it another value: it is not exported, it has one
  /// declaration and no reference writes it.
  fn is_trackable_require_binding(&self, declarator_idx: usize, symbol_id: SymbolId) -> bool {
    // `using` reads `Symbol.dispose` from the value.
    let is_plain_declaration = declarator_idx.checked_sub(1).is_some_and(|idx| {
      matches!(
        self.visit_path[idx],
        AstKind::VariableDeclaration(decl) if matches!(
          decl.kind,
          ast::VariableDeclarationKind::Var
            | ast::VariableDeclarationKind::Let
            | ast::VariableDeclarationKind::Const
        )
      )
    });
    let is_exported = declarator_idx.checked_sub(2).is_some_and(|idx| {
      matches!(
        self.visit_path[idx],
        AstKind::ExportDeclaration(_) | AstKind::ExportDefaultDeclaration(_)
      )
    });
    let scoping = self.result.symbol_ref_db.scoping();
    is_plain_declaration
      && !is_exported
      && scoping.symbol_redeclarations(symbol_id).is_empty()
      && !scoping.get_resolved_references(symbol_id).any(Reference::is_write)
  }

  /// The reads of a reference to a require binding, or `None` when the reference reads the value
  /// in another way.
  fn binding_reference_reads(&self, ident: &IdentifierReference) -> Option<Vec<RequireNamedRead>> {
    let (parent_idx, child_id) =
      self.parent_skipping_parens(self.visit_path.len(), ident.node_id())?;
    let parent = self.visit_path[parent_idx];
    match parent {
      // `const { foo } = lib`
      AstKind::VariableDeclarator(declarator) => match &declarator.id {
        ast::BindingPattern::ObjectPattern(pattern)
          if declarator.init.as_ref().is_some_and(|init| init.node_id() == child_id) =>
        {
          object_pattern_reads(pattern)
        }
        _ => None,
      },
      // `lib.foo`
      _ => self.member_read(parent_idx, &parent, child_id).map(|read| vec![read]),
    }
  }

  /// A read of a property of the object `object_id`, when `kind` is a member expression that reads
  /// it and the source gives the exact key. A write or a `delete` is not a read.
  fn member_read(
    &self,
    member_idx: usize,
    kind: &AstKind<'ast>,
    object_id: NodeId,
  ) -> Option<RequireNamedRead> {
    let member = kind.as_member_expression_kind()?;
    if member.object().node_id() != object_id || self.member_expr_write_kind(member_idx).is_some() {
      return None;
    }
    let name = exact_property_name(&member)?;
    Some(RequireNamedRead { name: name.into(), called: self.member_is_called(member_idx) })
  }

  /// The index of the nearest ancestor before `end` in `visit_path` that is not a parenthesized
  /// expression, and the node id of its child on the path from `child_id`.
  fn parent_skipping_parens(&self, end: usize, mut child_id: NodeId) -> Option<(usize, NodeId)> {
    for idx in (0..end).rev() {
      match self.visit_path[idx] {
        AstKind::ParenthesizedExpression(paren) => child_id = paren.node_id(),
        _ => return Some((idx, child_id)),
      }
    }
    None
  }
}

/// The names of `{ foo, 'bar': baz }`, or `None` when the pattern has a rest element, which reads
/// every property, or a key whose name the source does not give exactly. JavaScript gives the key
/// `1e21` the name `'1e+21'`, and the computed key `[/x/ig]` the name `'/x/gi'`. Rolldown stores
/// export names as UTF-8, so a name with a lone surrogate also gives `None`.
fn object_pattern_reads(pattern: &ast::ObjectPattern<'_>) -> Option<Vec<RequireNamedRead>> {
  if pattern.rest.is_some() {
    return None;
  }
  pattern
    .properties
    .iter()
    .map(|property| {
      let name = match &property.key {
        PropertyKey::StaticIdentifier(id) => id.name.as_str(),
        PropertyKey::StaticStringLiteral(lit) | PropertyKey::StringLiteral(lit) => {
          lit.value.as_str()?
        }
        PropertyKey::TemplateLiteral(lit) if lit.quasis.len() == 1 => {
          lit.quasis[0].value.cooked?.as_str()?
        }
        _ => return None,
      };
      Some(RequireNamedRead { name: name.into(), called: false })
    })
    .collect()
}
