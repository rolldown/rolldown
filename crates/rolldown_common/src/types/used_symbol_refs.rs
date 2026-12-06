use rustc_hash::FxHashSet;

use crate::ModuleIdx;

use super::symbol_ref::SymbolRef;

/// The sealed record of inclusion-fixpoint liveness: symbols the inclusion machinery
/// decided are needed as bindings — refs referenced by included statements (in both
/// their original and canonical forms) plus interface-policy retentions (entry exports,
/// CJS bailout, eval-kept imports). Constants that get inlined are deliberately absent
/// (never inserted — their use sites are replaced with the value; constants that must
/// stay bindings, e.g. entry exports, are present), and a normal module's namespace ref
/// is not authoritative here — the generate stage decides namespace retention
/// separately, on `LinkingMetadata::namespace_included`.
///
/// Read-only by construction: produced by [`UsedSymbolRefsBuilder::seal`] once the last
/// writer (the generate stage's unused-runtime-module sweep, after the chunk optimizer's
/// facade-elimination re-run of the inclusion pass) has finished. There is no way to
/// mutate it afterwards.
///
/// Purpose-specific views exist for common questions — prefer them:
/// `LinkingMetadata::namespace_included` for namespace retention,
/// `UsedExternalSymbols` for external bindings, and `RetainedExportSymbols` for
/// a module's retained export interface.
#[derive(Debug)]
pub struct UsedSymbolRefs {
  inner: UsedSymbolSet,
}

impl UsedSymbolRefs {
  #[inline]
  pub fn view(&self) -> UsedSymbolRefsView<'_> {
    UsedSymbolRefsView { inner: &self.inner }
  }

  #[inline]
  pub fn contains(&self, symbol_ref: &SymbolRef) -> bool {
    self.inner.contains(symbol_ref)
  }
}

/// A shared read-only borrow of either phase of used-symbol collection.
///
/// Keeping this view concrete lets readers shared by the mutable and sealed phases compile once
/// without exposing mutation or allowing a builder to satisfy an API that requires the sealed
/// [`UsedSymbolRefs`] artifact.
#[derive(Clone, Copy)]
pub struct UsedSymbolRefsView<'a> {
  inner: &'a UsedSymbolSet,
}

impl UsedSymbolRefsView<'_> {
  #[inline]
  pub fn contains(self, symbol_ref: &SymbolRef) -> bool {
    self.inner.contains(symbol_ref)
  }
}

/// The mutable phase of [`UsedSymbolRefs`], held only by the inclusion machinery
/// (the link-stage fixpoint, the chunk optimizer's re-run of it, and the generate
/// stage's unused-runtime-module sweep).
#[derive(Debug, Default)]
pub struct UsedSymbolRefsBuilder {
  inner: UsedSymbolSet,
}

impl UsedSymbolRefsBuilder {
  pub fn with_module_count(count: usize) -> Self {
    Self {
      inner: UsedSymbolSet { first_64_by_module: vec![0; count], overflow: FxHashSet::default() },
    }
  }

  #[inline]
  pub fn view(&self) -> UsedSymbolRefsView<'_> {
    UsedSymbolRefsView { inner: &self.inner }
  }

  #[inline]
  pub fn insert(&mut self, symbol_ref: SymbolRef) {
    self.inner.insert(symbol_ref);
  }

  #[inline]
  pub fn remove(&mut self, symbol_ref: SymbolRef) {
    self.inner.remove(symbol_ref);
  }

  #[inline]
  pub fn contains(&self, symbol_ref: &SymbolRef) -> bool {
    self.inner.contains(symbol_ref)
  }

  /// Drop every symbol owned by `owner`. Used by the generate stage's runtime
  /// module sweep when the runtime module turns out to be unused after the
  /// entry-level-external walk-back invalidated the link-time reasons for
  /// including it.
  pub fn remove_owned_by(&mut self, owner: ModuleIdx) {
    if let Some(bits) = self.inner.first_64_by_module.get_mut(owner.index()) {
      *bits = 0;
    }
    self.inner.overflow.retain(|symbol_ref| symbol_ref.owner != owner);
  }

  pub fn seal(self) -> UsedSymbolRefs {
    UsedSymbolRefs { inner: self.inner }
  }
}

/// Most modules use only their first few symbols. One word per module avoids hashing those
/// references during the inclusion fixpoint. Higher symbol IDs use the sparse set.
#[derive(Default, Debug)]
struct UsedSymbolSet {
  first_64_by_module: Vec<u64>,
  overflow: FxHashSet<SymbolRef>,
}

impl UsedSymbolSet {
  #[inline]
  fn insert(&mut self, symbol: SymbolRef) {
    if symbol.symbol.index() < 64
      && let Some(bits) = self.first_64_by_module.get_mut(symbol.owner.index())
    {
      *bits |= 1 << symbol.symbol.index();
    } else {
      self.overflow.insert(symbol);
    }
  }

  #[inline]
  fn remove(&mut self, symbol: SymbolRef) {
    if symbol.symbol.index() < 64
      && let Some(bits) = self.first_64_by_module.get_mut(symbol.owner.index())
    {
      *bits &= !(1 << symbol.symbol.index());
    } else {
      self.overflow.remove(&symbol);
    }
  }

  #[inline]
  fn contains(&self, symbol: &SymbolRef) -> bool {
    if symbol.symbol.index() < 64
      && let Some(bits) = self.first_64_by_module.get(symbol.owner.index())
    {
      *bits & (1 << symbol.symbol.index()) != 0
    } else {
      self.overflow.contains(symbol)
    }
  }
}

#[test]
fn removing_one_module_clears_its_low_and_high_symbols() {
  use oxc::semantic::SymbolId;

  let symbol =
    |owner, index| SymbolRef::from((ModuleIdx::from_raw(owner), SymbolId::from_usize(index)));
  let mut builder = UsedSymbolRefsBuilder::with_module_count(2);
  for owner in 0..3 {
    for index in [0, 63, 64, 129] {
      builder.insert(symbol(owner, index));
    }
  }
  builder.remove_owned_by(ModuleIdx::from_raw(1));
  builder.remove(symbol(0, 63));
  builder.remove(symbol(0, 129));
  let symbols = builder.seal();
  for owner in 0..3 {
    for index in [0, 63, 64, 129] {
      let expected = owner != 1 && !(owner == 0 && matches!(index, 63 | 129));
      assert_eq!(symbols.contains(&symbol(owner, index)), expected);
    }
    assert!(!symbols.contains(&symbol(owner, 62)));
  }
}
