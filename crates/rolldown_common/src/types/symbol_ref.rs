use oxc::semantic::SymbolId;
use rolldown_std_utils::OptionExt;

use crate::{EcmaViewMeta, IndexModules, Module, ModuleIdx, SymbolRefDb, SymbolRefFlags};

use super::symbol_ref_db::{GetLocalDb, GetLocalDbMut};

/// `SymbolRef` is used to represent a symbol in a module when there are multiple modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SymbolRef {
  pub owner: ModuleIdx,
  pub symbol: SymbolId,
}

impl From<(ModuleIdx, SymbolId)> for SymbolRef {
  fn from(value: (ModuleIdx, SymbolId)) -> Self {
    Self { owner: value.0, symbol: value.1 }
  }
}

impl SymbolRef {
  pub fn name<'db>(&self, db: &'db SymbolRefDb) -> &'db str {
    db[self.owner].unpack_ref().ast_scopes.symbol_name(self.symbol)
  }

  /// Not all symbols have flags info, we only care about part of them.
  /// If you want to ensure the flags info exists, use `flags_mut` instead.
  pub fn flags<'db, T: GetLocalDb>(&self, db: &'db T) -> Option<&'db SymbolRefFlags> {
    db.local_db(self.owner).flags.get(&self.symbol)
  }

  pub fn flags_mut<'db, T: GetLocalDbMut>(&self, db: &'db mut T) -> &'db mut SymbolRefFlags {
    db.local_db_mut(self.owner).flags.entry(self.symbol).or_default()
  }

  pub fn is_declared_by_const(&self, db: &SymbolRefDb) -> bool {
    db.local_db(self.owner).ast_scopes.scoping().symbol_flags(self.symbol).is_const_variable()
  }

  /// Whether a function declaration declares the binding, so it is initialized before any code
  /// of its module runs.
  pub fn is_declared_by_function(&self, db: &SymbolRefDb) -> bool {
    db.local_db(self.owner).ast_scopes.scoping().symbol_flags(self.symbol).is_function()
  }

  /// Whether every read of the binding sees the value its declaration gives it: it is never
  /// reassigned, and no code reads it before the declaration assigns it. Direct `eval` can still
  /// assign it without a write reference; see `eval_can_assign` in the `rolldown` crate. A missing
  /// flag means we don't know, which is treated conservatively as "possibly reassigned" (`false`).
  pub fn is_not_reassigned(&self, db: &SymbolRefDb) -> bool {
    self.flags(db).is_some_and(|flags| {
      flags.contains(SymbolRefFlags::IsNotReassigned)
        && !flags.contains(SymbolRefFlags::ReadBeforeAssigned)
    })
  }

  pub fn is_side_effect_free_function(&self, db: &SymbolRefDb, modules: &IndexModules) -> bool {
    let Some(normal_module) = modules[self.owner].as_normal() else {
      return false;
    };
    if !normal_module.meta.intersects(
      EcmaViewMeta::TopExportedSideEffectsFreeFunction | EcmaViewMeta::LocalClosureFactory,
    ) {
      return false;
    }
    self.flags(db).is_some_and(|flag| flag.contains(SymbolRefFlags::SideEffectsFreeFunction))
  }

  pub fn is_declared_in_root_scope(&self, db: &SymbolRefDb) -> bool {
    db.is_declared_in_root_scope(*self)
  }

  #[must_use]
  pub fn canonical_ref(&self, db: &SymbolRefDb) -> SymbolRef {
    db.canonical_ref_for(*self)
  }

  pub fn is_created_by_import_stmt_that_target_external(
    &self,
    db: &SymbolRefDb,
    modules: &IndexModules,
  ) -> bool {
    let canonical_ref = db.canonical_ref_for(*self);
    let Module::Normal(owner) = &modules[canonical_ref.owner] else { return false };

    let Some(module_idx) = owner
      .named_imports
      .get(self)
      .and_then(|named_import| owner.import_records[named_import.record_idx].resolved_module)
    else {
      return false;
    };

    match &modules[module_idx] {
      Module::Normal(_) => {
        // This branch should be unreachable. By `par_canonical_ref_for`, we should get the canonical ref.
        // An canonical ref is either declared by the module itself or a `import { foo } from 'bar'` statement.
        false
      }
      Module::External(_) => true,
    }
  }
}

/// passing a `SymbolRef`, it will return it's string repr, the format:
/// `${stable_id} -> ${symbol_name}`
pub fn common_debug_symbol_ref(
  symbol_ref: SymbolRef,
  modules: &IndexModules,
  symbols: &SymbolRefDb,
) -> String {
  format!("{:?} -> {:?}", modules[symbol_ref.owner].stable_id(), symbol_ref.name(symbols))
}
