use std::cell::OnceCell;

use oxc::ast::ast::{
  BindingPattern, Declaration, Expression, ObjectExpression, ObjectMethodKind, ObjectPropertyKind,
  PropertyKey, Statement, VariableDeclaration,
};
use oxc::semantic::{Scoping, SymbolId};
use rustc_hash::{FxHashMap, FxHashSet};

use super::stmt_eval_analyzer::OwnDataPropertyLookup;

/// The top-level object literals, as in `var data = { about: "About" }`, whose own data properties
/// a later top-level statement reads before the module may have run code that changes them.
/// `@rollup/plugin-yaml` writes such modules: one literal, then an export per key that reads it.
///
/// Only code can turn an own data property into an accessor, or delete it, so a statement that may
/// run code, such as a call, a `delete` or a property read of anything else, empties the set. A
/// binding that is reassigned or declared again may hold another object, so it does not count.
#[derive(Default)]
pub struct FreshObjectLiterals<'p, 'ast> {
  by_symbol: FxHashMap<SymbolId, FreshObjectLiteral<'p, 'ast>>,
}

struct FreshObjectLiteral<'p, 'ast> {
  object: &'p ObjectExpression<'ast>,
  /// Built when a read first needs it: most literals are never read this way.
  own_data_keys: OnceCell<FxHashSet<&'p str>>,
}

impl<'p, 'ast> FreshObjectLiterals<'p, 'ast> {
  pub fn is_empty(&self) -> bool {
    self.by_symbol.is_empty()
  }

  /// Updates the set after `stmt` ran. `runs_code` tells whether the statement may have run code.
  /// A literal that `stmt` declares is created after the rest of `stmt` runs, so it is fresh then.
  pub fn after_statement(&mut self, stmt: &'p Statement<'ast>, runs_code: bool, scoping: &Scoping) {
    if runs_code {
      self.by_symbol.clear();
    }
    let declaration = match stmt {
      Statement::VariableDeclaration(declaration) => declaration,
      Statement::ExportDeclaration(export) => match &export.declaration {
        Declaration::VariableDeclaration(declaration) => declaration,
        _ => return,
      },
      _ => return,
    };
    if let Some((symbol_id, object)) = single_object_literal(declaration)
      && !scoping.symbol_is_mutated(symbol_id)
      && scoping.symbol_redeclarations(symbol_id).is_empty()
      && !has_accessor(object)
    {
      self
        .by_symbol
        .insert(symbol_id, FreshObjectLiteral { object, own_data_keys: OnceCell::new() });
    }
  }
}

impl OwnDataPropertyLookup for FreshObjectLiterals<'_, '_> {
  fn has_own_data_property(&self, symbol_id: SymbolId, key: &str) -> bool {
    self.by_symbol.get(&symbol_id).is_some_and(|literal| {
      literal.own_data_keys.get_or_init(|| own_data_keys(literal.object)).contains(key)
    })
  }
}

/// The literal of `var data = { … }`. A declaration with more declarators could run code after the
/// literal is created, as in `var data = { … }, other = f()`.
fn single_object_literal<'p, 'ast>(
  declaration: &'p VariableDeclaration<'ast>,
) -> Option<(SymbolId, &'p ObjectExpression<'ast>)> {
  let [declarator] = declaration.declarations.as_slice() else {
    return None;
  };
  let BindingPattern::BindingIdentifier(binding) = &declarator.id else {
    return None;
  };
  let Expression::ObjectExpression(object) = declarator.init.as_ref()?.get_inner_expression()
  else {
    return None;
  };
  Some((binding.symbol_id.get()?, object))
}

/// A getter or setter can take the place of any property, also through a computed key.
fn has_accessor(object: &ObjectExpression) -> bool {
  object.properties.iter().any(|property| {
    matches!(property, ObjectPropertyKind::MethodProperty(method) if method.kind != ObjectMethodKind::Method)
  })
}

/// The keys of the literal's own data properties that a static key names. A spread only adds data
/// properties. `__proto__: value` sets the prototype instead of an own property.
fn own_data_keys<'p>(object: &'p ObjectExpression) -> FxHashSet<&'p str> {
  object
    .properties
    .iter()
    .filter_map(|property| match property {
      ObjectPropertyKind::ObjectProperty(property) => {
        static_key(&property.key).filter(|&key| property.shorthand || key != "__proto__")
      }
      ObjectPropertyKind::MethodProperty(method) => static_key(&method.key),
      ObjectPropertyKind::SpreadProperty(_) => None,
    })
    .collect()
}

fn static_key<'p>(key: &'p PropertyKey) -> Option<&'p str> {
  match key {
    PropertyKey::StaticIdentifier(ident) => Some(ident.name.as_str()),
    PropertyKey::StaticStringLiteral(literal) => literal.value.as_str(),
    _ => None,
  }
}
