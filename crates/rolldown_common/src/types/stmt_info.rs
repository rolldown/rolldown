use bitflags::bitflags;
use oxc_index::IndexVec;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::{ImportRecordIdx, StmtEvalFlags, SymbolOrMemberExprRef, SymbolRef};

use super::symbol_or_member_expr_ref::TaggedSymbolRef;

/// Storage for the symbols a statement declares.
///
/// The overwhelming majority of statements declare zero, one, or two top-level symbols, so the
/// elements are kept inline (no heap allocation) for up to two and only spill to the heap beyond
/// that. With [`TaggedSymbolRef`] packed to 8 bytes this matches the 24-byte footprint of a `Vec`
/// on 64-bit targets, so `StmtInfo` doesn't grow there. On 32-bit targets (e.g. wasm32) the inline
/// buffer makes it 8 bytes larger than a `Vec`, which we accept in exchange for eliding the
/// per-statement heap allocation.
pub type DeclaredSymbols = SmallVec<[TaggedSymbolRef; 2]>;

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<DeclaredSymbols>() == size_of::<Vec<TaggedSymbolRef>>());

#[derive(Debug, Clone)]
pub struct StmtInfos {
  /// The first `StmtInfo` is used to represent the statement that declares and constructs Module Namespace Object
  pub infos: IndexVec<StmtInfoIdx, StmtInfo>,
  // Top-level symbols usually have only one declaration.
  symbol_ref_to_declared_stmt_idx: FxHashMap<SymbolRef, SmallVec<[StmtInfoIdx; 2]>>,
  /// When `PropertyWriteSideEffects` is `false`, property write access stmt should be included
  /// when the top level symbol is included.
  /// Allocate the map only when the module has such a write.
  symbol_ref_to_referenced_stmt_idx: Option<Box<FxHashMap<SymbolRef, Vec<StmtInfoIdx>>>>,
}

impl StmtInfos {
  pub const NAMESPACE_STMT_IDX: StmtInfoIdx = StmtInfoIdx::from_raw_unchecked(0);

  pub fn new() -> Self {
    Self {
      infos: IndexVec::from_iter([StmtInfo::default()]),
      symbol_ref_to_declared_stmt_idx: FxHashMap::default(),
      symbol_ref_to_referenced_stmt_idx: None,
    }
  }

  pub fn get(&self, id: StmtInfoIdx) -> &StmtInfo {
    &self.infos[id]
  }

  pub fn get_mut(&mut self, id: StmtInfoIdx) -> &mut StmtInfo {
    &mut self.infos[id]
  }

  pub fn add_stmt_info(&mut self, info: StmtInfo) -> StmtInfoIdx {
    let id = self.infos.push(info);
    for symbol_ref in &*self.infos[id].declared_symbols {
      self.symbol_ref_to_declared_stmt_idx.entry(symbol_ref.inner()).or_default().push(id);
    }
    id
  }

  /// # Panic
  /// Caller should guarantee the stmt is included in `stmts` before, or it will panic.
  pub fn declare_symbol_for_stmt(&mut self, id: StmtInfoIdx, symbol_ref: TaggedSymbolRef) {
    self.infos[id].declared_symbols.push(symbol_ref);
    self.symbol_ref_to_declared_stmt_idx.entry(symbol_ref.inner()).or_default().push(id);
  }

  /// # Panic
  /// Caller should guarantee the stmt is included in `stmts` before, or it will panic.
  #[inline]
  pub fn reference_stmt_for_symbol_id(&mut self, id: StmtInfoIdx, symbol_ref: SymbolRef) {
    self
      .symbol_ref_to_referenced_stmt_idx
      .get_or_insert_with(Default::default)
      .entry(symbol_ref)
      .or_default()
      .push(id);
  }

  pub fn replace_namespace_stmt_info(&mut self, info: StmtInfo) -> StmtInfoIdx {
    self.infos[Self::NAMESPACE_STMT_IDX] = info;
    for symbol_ref in
      self.infos[Self::NAMESPACE_STMT_IDX].declared_symbols.iter().filter(|item| item.is_normal())
    {
      self
        .symbol_ref_to_declared_stmt_idx
        .entry(symbol_ref.inner())
        .or_default()
        .push(Self::NAMESPACE_STMT_IDX);
    }
    Self::NAMESPACE_STMT_IDX
  }

  pub fn declared_stmts_by_symbol(&self, symbol_ref: &SymbolRef) -> &[StmtInfoIdx] {
    self.symbol_ref_to_declared_stmt_idx.get(symbol_ref).map_or(&[], SmallVec::as_slice)
  }

  pub fn iter_enumerated_without_namespace_stmt(
    &self,
  ) -> impl ExactSizeIterator<Item = (StmtInfoIdx, &StmtInfo)> {
    self.infos.iter_enumerated().skip(1)
  }

  pub fn referenced_stmts(&self) -> impl Iterator<Item = StmtInfoIdx> + '_ {
    self.symbol_ref_to_referenced_stmt_idx.iter().flat_map(|refs| refs.values().flatten().copied())
  }

  pub fn referenced_stmts_by_symbol(&self, symbol_ref: &SymbolRef) -> &[StmtInfoIdx] {
    self
      .symbol_ref_to_referenced_stmt_idx
      .as_ref()
      .and_then(|refs| refs.get(symbol_ref))
      .map_or(&[], Vec::as_slice)
  }
}

impl std::ops::Deref for StmtInfos {
  type Target = IndexVec<StmtInfoIdx, StmtInfo>;

  fn deref(&self) -> &Self::Target {
    &self.infos
  }
}

impl std::ops::DerefMut for StmtInfos {
  fn deref_mut(&mut self) -> &mut Self::Target {
    &mut self.infos
  }
}

oxc_index::define_index_type! {
  #[derive(Default)]
  pub struct StmtInfoIdx = u32;
}

bitflags! {
    #[derive(Debug, Default, Clone, Copy)]
    pub struct StmtInfoMeta: u8 {
        /// Flag for function/class declarations and expressions that need `__name` helper
        const KeepNamesType = 1;
        /// If this statement needs to reference `__require` runtime
        const HasDummyRecord = 1 << 1;
        /// see `has_dynamic_exports` in https://github.com/rolldown/rolldown/blob/8bc7dca5a09047b6b494e3fa7b6b7564aa465372/crates/rolldown/src/types/linking_metadata.rs?plain=1#L49
        const ReExportDynamicExports = 1 << 2;
        /// Statement contains non-static dynamic import like `import(foo)` or `import('a' + 'b')`
        const NonStaticDynamicImport = 1 << 3;
        /// Statement contains `import.meta` that stays native in the output. In dev mode the
        /// finalizer rewrites `import.meta.hot` to the module's own hot context, so it does not count.
        const ImportMeta = 1 << 4;
        /// Statement contains a top-level await, for await, or await using.
        const TopLevelAwait = 1 << 5;
        /// The only `UnknownSideEffect` of the statement comes from `require()` calls that have an
        /// import record. `reference_needed_symbols` removes it when no required module has side
        /// effects. See internal-docs/commonjs-require-tracking/implementation.md.
        const RequireOnlySideEffect = 1 << 6;
    }
}

#[derive(Default, Debug, Clone)]
pub struct StmtInfo {
  // currently, we only store top level symbols
  pub declared_symbols: DeclaredSymbols,
  // We will add symbols of other modules to `referenced_symbols`, so we need `SymbolRef`
  // here instead of `SymbolId`.
  /// Top level symbols referenced by this statement.
  pub referenced_symbols: Vec<SymbolOrMemberExprRef>,
  pub eval_flags: StmtEvalFlags,
  pub import_records: Vec<ImportRecordIdx>,
  #[cfg(debug_assertions)]
  pub debug_label: Option<String>,
  pub meta: StmtInfoMeta,
  // Some statements are generated by bundler, and they should be applied tree shaking to decide if they should be included in the final bundle.
  pub force_tree_shaking: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
  #[cfg(not(debug_assertions))]
  assert!(size_of::<StmtInfo>() == 80usize);
};

impl StmtInfo {
  /// Whether the statement gives its module side effects. A `require()` call does not count:
  /// `determine_side_effects` adds the side effects of the required module instead.
  /// See internal-docs/commonjs-require-tracking/implementation.md.
  #[inline]
  pub fn has_side_effect_for_module_verdict(&self) -> bool {
    self.eval_flags.contains(StmtEvalFlags::UnknownSideEffect)
      && !self.meta.contains(StmtInfoMeta::RequireOnlySideEffect)
  }

  #[must_use]
  pub fn with_declared_symbols(mut self, declared_symbols: DeclaredSymbols) -> Self {
    self.declared_symbols = declared_symbols;
    self
  }

  #[must_use]
  pub fn with_referenced_symbols(mut self, referenced_symbols: Vec<SymbolOrMemberExprRef>) -> Self {
    self.referenced_symbols = referenced_symbols;
    self
  }
}
