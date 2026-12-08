use oxc_index::IndexVec;
use rolldown_common::{
  ImportKind, ModuleIdx, ModuleTable, NormalModule, StmtEvalFlags, StmtInfo, StmtInfoMeta,
  SymbolRefDb, WrapKind, side_effects::DeterminedSideEffects,
};
use rolldown_utils::BitSet;
use rustc_hash::{FxHashMap, FxHashSet};

use super::GenerateStage;

/// The order in which each entry runs the modules it loads statically. `exec_order` comes from one
/// walk over all entries, so it gives a module the position that the first entry to reach it
/// gives it; another entry can run two modules the other way round. This walk is the one of
/// `sort_modules`, started from one entry. Entries are walked when a check first needs them.
///
/// A dynamic entry runs after the modules that every importer has loaded already
/// (`already_loaded_atoms_by_entry`), so its walk gives them no position: they ran before any
/// module of the entry, and the entries that load them check their order.
///
/// Each walk takes the module table, so that the walks can outlive a borrow of the stage.
pub(super) struct EntryOrders<'a> {
  entry_module_by_bit: &'a [ModuleIdx],
  order_sensitive: &'a IndexVec<ModuleIdx, bool>,
  module_to_atom_idx: &'a IndexVec<ModuleIdx, Option<usize>>,
  atom_modules: &'a [Vec<ModuleIdx>],
  already_loaded_atoms_by_entry: &'a [BitSet],
  by_entry_bit: FxHashMap<usize, EntryOrder>,
  /// Computed when a walk first needs it.
  common_ran_before: Option<CommonRanBefore>,
  /// The modules that walks have entered, kept between walks to save the allocation.
  entered: ModuleMarks,
  /// See `EntryOrder::class`. Keyed by the modules that the walk runs before the entry module.
  class_by_walk: FxHashMap<Vec<ModuleIdx>, usize>,
  class_count: usize,
  /// Whether a module imports the module statically. Computed when a walk first needs it.
  statically_imported: Option<IndexVec<ModuleIdx, bool>>,
}

/// The atoms loaded already for every dynamic entry that has modules that ran before it, such as
/// the atoms of the only static entry, with what their modules import outside them (see
/// `reached_outside_atoms`). The walk of each such entry then searches only from its other atoms.
struct CommonRanBefore {
  atoms: BitSet,
  reached: FxHashSet<ModuleIdx>,
}

pub(super) struct EntryOrder {
  positions: Positions,
  /// The modules whose position matters (see `GenerateStage::order_sensitive_modules`), with
  /// their positions, sorted by position.
  pub(super) order_sensitive: Vec<(u32, ModuleIdx)>,
  /// Whether the entry runs two modules of one atom that matter against their `exec_order`. An
  /// atom stays in one chunk, which runs them in `exec_order`, so no move can keep the order of
  /// such an entry.
  pub(super) runs_an_atom_out_of_order: bool,
  /// Entries of one class decide every check alike, so a check needs only one of them. They run
  /// the same modules at the same positions, except their own entry modules, which no module
  /// imports and whose position does not matter. A check reads the position of a module that does
  /// not matter only through `Span::first` of the receiving node, and only when that node has more
  /// than one bit. No module imports such an entry module, so it stays in an atom that only its own
  /// entry loads, and no check reads its position.
  pub(super) class: usize,
}

/// The position of each module that an entry loads statically. An entry that loads a large part of
/// the modules keeps the positions in a vector indexed by module, which reads faster than a map.
enum Positions {
  Dense(IndexVec<ModuleIdx, u32>),
  Sparse(FxHashMap<ModuleIdx, u32>),
}

/// Marks a module without a position in `Positions::Dense`.
const NO_POSITION: u32 = u32::MAX;

impl EntryOrder {
  /// The position of the module if the entry loads it statically.
  pub(super) fn position(&self, module_idx: ModuleIdx) -> Option<u32> {
    match &self.positions {
      Positions::Dense(positions) => {
        Some(positions[module_idx]).filter(|&position| position != NO_POSITION)
      }
      Positions::Sparse(positions) => positions.get(&module_idx).copied(),
    }
  }

  /// The positions of those of `modules` that the entry loads statically.
  pub(super) fn positions<'m>(
    &'m self,
    modules: &'m [ModuleIdx],
  ) -> impl Iterator<Item = u32> + 'm {
    modules.iter().filter_map(|&module_idx| self.position(module_idx))
  }
}

impl<'a> EntryOrders<'a> {
  pub(super) fn new(
    entry_module_by_bit: &'a [ModuleIdx],
    order_sensitive: &'a IndexVec<ModuleIdx, bool>,
    module_to_atom_idx: &'a IndexVec<ModuleIdx, Option<usize>>,
    atom_modules: &'a [Vec<ModuleIdx>],
    already_loaded_atoms_by_entry: &'a [BitSet],
  ) -> Self {
    Self {
      entry_module_by_bit,
      order_sensitive,
      module_to_atom_idx,
      atom_modules,
      already_loaded_atoms_by_entry,
      by_entry_bit: FxHashMap::default(),
      common_ran_before: None,
      entered: ModuleMarks::default(),
      class_by_walk: FxHashMap::default(),
      class_count: 0,
      statically_imported: None,
    }
  }

  /// See `EntryOrder::class`. `exited` holds the modules of the walk in the order they run, so the
  /// entry module comes last.
  fn class_of(
    &mut self,
    module_table: &ModuleTable,
    entry_module: ModuleIdx,
    exited: &[ModuleIdx],
  ) -> usize {
    let statically_imported = self.statically_imported.get_or_insert_with(|| {
      let mut imported = IndexVec::from_vec(vec![false; module_table.modules.len()]);
      for module in &module_table.modules {
        for record in module.import_records().iter().filter(|record| record.kind.is_static()) {
          if let Some(module_idx) = record.resolved_module {
            imported[module_idx] = true;
          }
        }
      }
      imported
    });
    let shares_class = !self.order_sensitive[entry_module] && !statically_imported[entry_module];
    let before_entry = shares_class.then(|| &exited[..exited.len() - 1]);
    if let Some(&class) = before_entry.and_then(|before_entry| self.class_by_walk.get(before_entry))
    {
      return class;
    }
    let class = self.class_count;
    self.class_count += 1;
    if let Some(before_entry) = before_entry {
      self.class_by_walk.insert(before_entry.to_vec(), class);
    }
    class
  }

  /// See `CommonRanBefore`. The entries whose atom is loaded already have nothing that ran before
  /// them, so they do not count.
  fn common_ran_before(&self, module_table: &ModuleTable) -> CommonRanBefore {
    let mut atoms: Option<BitSet> = None;
    for (loaded_atoms, &entry_module) in
      self.already_loaded_atoms_by_entry.iter().zip(self.entry_module_by_bit)
    {
      if loaded_atoms.is_empty() || is_in_atoms(self.module_to_atom_idx, loaded_atoms, entry_module)
      {
        continue;
      }
      match &mut atoms {
        Some(atoms) => atoms.intersect(loaded_atoms),
        None => atoms = Some(loaded_atoms.clone()),
      }
    }
    let atoms = atoms.unwrap_or_else(|| BitSet::new(0));
    let reached = reached_outside_atoms(
      module_table,
      self.module_to_atom_idx,
      self.atom_modules,
      &atoms,
      &atoms,
      None,
    );
    CommonRanBefore { atoms, reached }
  }

  /// The orders of the entries of `entry_bits`, in that order.
  pub(super) fn walk(
    &mut self,
    module_table: &ModuleTable,
    entry_bits: &[usize],
  ) -> Vec<&EntryOrder> {
    for &entry_bit in entry_bits {
      if self.by_entry_bit.contains_key(&entry_bit) {
        continue;
      }
      let entry_module = self.entry_module_by_bit[entry_bit];
      let loaded_atoms = &self.already_loaded_atoms_by_entry[entry_bit];
      let module_to_atom_idx = self.module_to_atom_idx;
      let order_sensitive = self.order_sensitive;
      // A dynamic entry without importers counts every atom as loaded already, its own one too, so
      // nothing ran before it and its walk keeps them all.
      let has_ran_before =
        !loaded_atoms.is_empty() && !is_in_atoms(module_to_atom_idx, loaded_atoms, entry_module);
      if has_ran_before && self.common_ran_before.is_none() {
        self.common_ran_before = Some(self.common_ran_before(module_table));
      }
      let ran_before = self.common_ran_before.as_ref().filter(|_| has_ran_before).map(|common| {
        let mut own_atoms = loaded_atoms.clone();
        own_atoms.subtract(&common.atoms);
        let reached = reached_outside_atoms(
          module_table,
          module_to_atom_idx,
          self.atom_modules,
          &own_atoms,
          loaded_atoms,
          Some(&common.reached),
        );
        RanBefore { atoms: loaded_atoms, common_reached: &common.reached, reached }
      });
      self.entered.clear(module_table.modules.len());
      let exited = walk_entry(
        module_table,
        entry_module,
        module_to_atom_idx,
        ran_before.as_ref(),
        &mut self.entered,
      );
      drop(ran_before);
      let class = self.class_of(module_table, entry_module, &exited);
      let order = entry_order(module_table, order_sensitive, module_to_atom_idx, &exited, class);
      self.by_entry_bit.insert(entry_bit, order);
    }
    entry_bits.iter().map(|entry_bit| &self.by_entry_bit[entry_bit]).collect()
  }
}

/// The modules that the entry loads statically, in the order that it runs them.
fn walk_entry(
  module_table: &ModuleTable,
  entry_module: ModuleIdx,
  module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
  ran_before: Option<&RanBefore<'_>>,
  entered: &mut ModuleMarks,
) -> Vec<ModuleIdx> {
  enum Step {
    Enter(ModuleIdx),
    Exit(ModuleIdx),
  }
  let ran_before = |module_idx: ModuleIdx| {
    ran_before.is_some_and(|ran_before| ran_before.contains(module_to_atom_idx, module_idx))
  };
  let mut exited = vec![];
  let mut stack = vec![Step::Enter(entry_module)];
  while let Some(step) = stack.pop() {
    match step {
      Step::Enter(module_idx) => {
        if !ran_before(module_idx) && entered.insert(module_idx) {
          stack.push(Step::Exit(module_idx));
          stack.extend(
            module_table[module_idx]
              .import_records()
              .iter()
              .filter(|record| record.kind.is_static())
              .filter_map(|record| record.resolved_module)
              .rev()
              .map(Step::Enter),
          );
        }
      }
      Step::Exit(module_idx) => exited.push(module_idx),
    }
  }
  exited
}

fn entry_order(
  module_table: &ModuleTable,
  order_sensitive: &IndexVec<ModuleIdx, bool>,
  module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
  exited: &[ModuleIdx],
  class: usize,
) -> EntryOrder {
  let positioned = || {
    exited.iter().enumerate().map(|(position, &module_idx)| {
      (u32::try_from(position).expect("Too many modules, u32 overflowed."), module_idx)
    })
  };
  let module_count = module_table.modules.len();
  let positions = if exited.len() * DENSE_SHARE >= module_count {
    let mut positions = IndexVec::from_vec(vec![NO_POSITION; module_count]);
    for (position, module_idx) in positioned() {
      positions[module_idx] = position;
    }
    Positions::Dense(positions)
  } else {
    Positions::Sparse(positioned().map(|(position, module_idx)| (module_idx, position)).collect())
  };
  let order_sensitive: Vec<(u32, ModuleIdx)> =
    positioned().filter(|&(_, module_idx)| order_sensitive[module_idx]).collect();
  let mut last_exec_order_by_atom = FxHashMap::default();
  let runs_an_atom_out_of_order = order_sensitive.iter().any(|&(_, module_idx)| {
    let Some(atom_idx) = module_to_atom_idx[module_idx] else {
      return false;
    };
    let exec_order = module_table[module_idx].exec_order();
    last_exec_order_by_atom.insert(atom_idx, exec_order).is_some_and(|last| last > exec_order)
  });
  EntryOrder { positions, order_sensitive, runs_an_atom_out_of_order, class }
}

/// A set of modules that `clear` empties without touching each module: a module is in the set when
/// its mark is the current one.
#[derive(Default)]
struct ModuleMarks {
  marks: IndexVec<ModuleIdx, u32>,
  mark: u32,
}

impl ModuleMarks {
  fn clear(&mut self, module_count: usize) {
    if self.marks.len() < module_count {
      self.marks = IndexVec::from_vec(vec![0; module_count]);
      self.mark = 0;
    }
    if self.mark == u32::MAX {
      self.marks.iter_mut().for_each(|mark| *mark = 0);
      self.mark = 0;
    }
    self.mark += 1;
  }

  fn insert(&mut self, module_idx: ModuleIdx) -> bool {
    let inserted = self.marks[module_idx] != self.mark;
    self.marks[module_idx] = self.mark;
    inserted
  }
}

/// An entry that loads at least one module in `DENSE_SHARE` keeps its positions in a vector.
const DENSE_SHARE: usize = 8;

/// The modules that ran before a dynamic entry: those of the atoms that every importer has loaded
/// already, and the modules and externals that they import statically, directly or not.
struct RanBefore<'r> {
  atoms: &'r BitSet,
  /// What the modules of `atoms` import outside them (see `reached_outside_atoms`), in two parts:
  /// what the atoms of `CommonRanBefore` import, and the rest.
  common_reached: &'r FxHashSet<ModuleIdx>,
  reached: FxHashSet<ModuleIdx>,
}

impl RanBefore<'_> {
  fn contains(
    &self,
    module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
    module_idx: ModuleIdx,
  ) -> bool {
    is_in_atoms(module_to_atom_idx, self.atoms, module_idx)
      || self.common_reached.contains(&module_idx)
      || self.reached.contains(&module_idx)
  }
}

fn is_in_atoms(
  module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
  atoms: &BitSet,
  module_idx: ModuleIdx,
) -> bool {
  module_to_atom_idx[module_idx].is_some_and(|atom_idx| {
    atoms.has_bit(atom_idx.try_into().expect("Too many atoms, u32 overflowed."))
  })
}

/// The modules outside `atoms` that the modules of `atoms` import statically, directly or not, such
/// as externals, except those in `known`. The search starts from the atoms of `from_atoms`. What the
/// other atoms of `atoms` import outside them is in `known`, so the search stops at the modules of
/// `atoms` and of `known`.
fn reached_outside_atoms(
  module_table: &ModuleTable,
  module_to_atom_idx: &IndexVec<ModuleIdx, Option<usize>>,
  atom_modules: &[Vec<ModuleIdx>],
  from_atoms: &BitSet,
  atoms: &BitSet,
  known: Option<&FxHashSet<ModuleIdx>>,
) -> FxHashSet<ModuleIdx> {
  let mut reached = FxHashSet::default();
  let mut stack: Vec<ModuleIdx> = from_atoms
    .index_of_one()
    .flat_map(|atom_idx| {
      let atom_idx = atom_idx as usize;
      atom_modules[atom_idx]
        .iter()
        .copied()
        .filter(move |&module_idx| module_to_atom_idx[module_idx] == Some(atom_idx))
    })
    .collect();
  while let Some(module_idx) = stack.pop() {
    for dependency in module_table[module_idx]
      .import_records()
      .iter()
      .filter(|record| record.kind.is_static())
      .filter_map(|record| record.resolved_module)
    {
      if !is_in_atoms(module_to_atom_idx, atoms, dependency)
        && known.is_none_or(|known| !known.contains(&dependency))
        && reached.insert(dependency)
      {
        stack.push(dependency);
      }
    }
  }
  reached
}

/// The externals whose position matters that `modules` import statically. An external import is
/// written at the top of the importing chunk, so it runs before the chunk's body.
pub(super) fn imported_order_sensitive_externals(
  modules: &[ModuleIdx],
  module_table: &ModuleTable,
  order_sensitive: &IndexVec<ModuleIdx, bool>,
) -> Vec<ModuleIdx> {
  let mut externals: Vec<ModuleIdx> = modules
    .iter()
    .filter_map(|&module_idx| module_table[module_idx].as_normal())
    .flat_map(|module| module.import_records.iter())
    .filter(|record| record.kind == ImportKind::Import)
    .filter_map(|record| record.resolved_module)
    .filter(|&dep_idx| module_table[dep_idx].is_external() && order_sensitive[dep_idx])
    .collect();
  externals.sort_unstable();
  externals.dedup();
  externals
}

impl GenerateStage<'_> {
  /// Whether the position of each module matters. A module matters when it has a side effect of
  /// its own, or when it reads, as its module evaluates, a binding of another module that can
  /// change: another module's side effect can change it, so the read must stay on its side of that
  /// side effect. An external matters when it has side effects. A wrapped module runs where an
  /// importer first calls its wrapper, not when its chunk loads, so its own position does not
  /// matter. A module that calls the wrapper of a module that would matter runs that module at its
  /// own position, so it matters in its place. The runtime module only sets up rolldown's helpers,
  /// so it does not matter.
  pub(super) fn order_sensitive_modules(&self) -> IndexVec<ModuleIdx, bool> {
    let module_table = &self.link_output.module_table;
    let mut matters: IndexVec<ModuleIdx, bool> =
      IndexVec::from_vec(vec![false; module_table.modules.len()]);
    let mut callers_by_wrapped: FxHashMap<ModuleIdx, Vec<ModuleIdx>> = FxHashMap::default();
    let mut called_wrappers = vec![];
    for module in &module_table.modules {
      let module_idx = module.idx();
      matters[module_idx] = match module.as_normal() {
        Some(_) if module_idx == self.link_output.runtime.id() => false,
        Some(normal_module) => {
          called_wrappers.clear();
          let matters_alone = self.module_has_own_side_effects(normal_module)
            || self.module_reads_changing_binding(normal_module, &mut called_wrappers);
          if !matters_alone {
            for &wrapped in &called_wrappers {
              callers_by_wrapped.entry(wrapped).or_default().push(module_idx);
            }
          }
          matters_alone
        }
        None => module.side_effects().has_side_effects(),
      };
    }
    let mut stack: Vec<ModuleIdx> =
      callers_by_wrapped.keys().copied().filter(|&wrapped| matters[wrapped]).collect();
    while let Some(wrapped) = stack.pop() {
      for &caller in callers_by_wrapped.get(&wrapped).into_iter().flatten() {
        if !matters[caller] {
          matters[caller] = true;
          stack.push(caller);
        }
      }
    }
    for module in &module_table.modules {
      if module.is_normal() && self.link_output.metas[module.idx()].wrap_kind() != WrapKind::None {
        matters[module.idx()] = false;
      }
    }
    matters
  }

  fn module_has_own_side_effects(&self, module: &NormalModule) -> bool {
    match module.side_effects {
      DeterminedSideEffects::UserDefined(user_defined) => user_defined,
      DeterminedSideEffects::NoTreeshake => true,
      DeterminedSideEffects::Analyzed(false) => false,
      // The analyzed verdict is propagated from dependencies, so read the module's own statements.
      // A CommonJS module's `exports.foo = …` only writes the module's own exports object, which no
      // other module reads but through the wrapper.
      DeterminedSideEffects::Analyzed(true) => {
        let meta = &self.link_output.metas[module.idx];
        let writes_to_exports_count = meta.wrap_kind() != WrapKind::Cjs;
        self.link_output.stmt_infos[module.idx].iter_enumerated().any(|(stmt_idx, stmt_info)| {
          let flags = stmt_info.eval_flags;
          meta.stmt_info_included.has_bit(stmt_idx)
            && ((flags.contains(StmtEvalFlags::UnknownSideEffect)
              && !flags.contains(StmtEvalFlags::ReadsOnlyFreshObjectLiterals))
              || (writes_to_exports_count && flags.contains(StmtEvalFlags::PureCjs)))
            && !is_plain_esm_import(stmt_info, module)
        })
      }
    }
  }

  /// Whether an included statement other than a function declaration reads a binding of another
  /// module that is not a constant: a `let` or `var` that its module can reassign later, for
  /// example from a function another module calls.
  ///
  /// A module's namespace object and a wrapper are symbols that rolldown generates, so they carry
  /// no `IsNotReassigned` flag. A namespace object is built once by its module, which runs before
  /// any module that imports it, so a read of it does not count. A wrapper only reassigns itself to
  /// remember its first call, but that call runs the wrapped module, so a read of a wrapper is left
  /// to the caller: its owner goes into `called_wrappers`.
  fn module_reads_changing_binding(
    &self,
    module: &NormalModule,
    called_wrappers: &mut Vec<ModuleIdx>,
  ) -> bool {
    let meta = &self.link_output.metas[module.idx];
    let symbol_db = &self.link_output.symbol_db;
    self.link_output.stmt_infos[module.idx].iter_enumerated().any(|(stmt_idx, stmt_info)| {
      meta.stmt_info_included.has_bit(stmt_idx)
        && !declares_only_functions(stmt_info, symbol_db)
        && stmt_info.referenced_symbols.iter().any(|reference| {
          let canonical = symbol_db.canonical_ref_for(*reference.symbol_ref());
          if canonical.owner == module.idx
            || !self.link_output.module_table[canonical.owner].is_normal()
            || canonical.is_declared_by_const(symbol_db)
            || canonical.is_declared_by_function(symbol_db)
            || canonical.is_not_reassigned(symbol_db)
            || self.link_output.module_table[canonical.owner]
              .as_normal()
              .is_some_and(|owner| owner.namespace_object_ref == canonical)
          {
            return false;
          }
          if self.link_output.metas[canonical.owner].wrapper_ref == Some(canonical) {
            called_wrappers.push(canonical.owner);
            return false;
          }
          true
        })
    })
  }
}

/// A function declaration reads its references when it is called, not when its module runs.
fn declares_only_functions(stmt_info: &StmtInfo, symbol_db: &SymbolRefDb) -> bool {
  !stmt_info.declared_symbols.is_empty()
    && stmt_info
      .declared_symbols
      .iter()
      .all(|declared| declared.inner().is_declared_by_function(symbol_db))
}

/// An `import` or `export … from` runs its target at the target's own position. A re-export that
/// merges dynamic exports keeps a `__reExport` call of its own, and a `require` runs in place.
fn is_plain_esm_import(stmt_info: &StmtInfo, module: &NormalModule) -> bool {
  !stmt_info.import_records.is_empty()
    && !stmt_info.meta.contains(StmtInfoMeta::ReExportDynamicExports)
    && stmt_info
      .import_records
      .iter()
      .all(|&record_idx| module.import_records[record_idx].kind == ImportKind::Import)
}
