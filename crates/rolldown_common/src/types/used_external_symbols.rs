use bitflags::bitflags;
use rustc_hash::{FxHashMap, FxHashSet};

use super::symbol_ref::SymbolRef;
use crate::ecmascript::module_idx::ModuleIdx;

bitflags! {
  /// How included code observes an external module as an ES module.
  ///
  /// `require("external")` hands back the raw CommonJS exports object, so non-ESM output formats
  /// must run it through `__toESM` whenever the bundle reads it as a namespace object
  /// (`import * as ns from 'external'`) or through `ns.default`. A named-only import
  /// (`import { foo }`) reads the CommonJS object directly and must *not* be wrapped.
  ///
  /// `NODE_ESM` / `NON_NODE_ESM` keep apart importers Node treats as ESM (rendered with bit 0 set
  /// in `__toESM(mod, flags)`) from the rest; one external can be observed both ways within a
  /// single chunk, which is rendered as two separate bindings. The `*_NAMESPACE` bits record
  /// whether the corresponding binding exposes the namespace object directly (e.g.
  /// `import * as ns` / `export * as ns`) and therefore needs `Symbol.toStringTag: 'Module'`.
  #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
  pub struct ExternalInteropUse: u8 {
    const NODE_ESM = 1 << 0;
    const NON_NODE_ESM = 1 << 1;
    const NODE_ESM_NAMESPACE = 1 << 2;
    const NON_NODE_ESM_NAMESPACE = 1 << 3;
  }
}

/// Symbols owned by external modules that are used by included code.
///
/// Keys are refs whose `owner` is an external module: an external module's
/// `namespace_ref`, or the per-name facade symbols created by the external
/// import binding merger. Importer-local bindings that link to them are not
/// recorded — query with the canonical (linked) ref.
///
/// Written by the inclusion pass (`include_symbol`) and by cross-chunk linking
/// (`mark_namespace_star_externals_used`) for live namespace-level external star
/// re-exports in IIFE/UMD output; read by output formats and chunk-level deconflicting.
#[derive(Debug, Default)]
pub struct UsedExternalSymbols {
  inner: FxHashSet<SymbolRef>,
  /// Subset of `inner`, restricted to external `namespace_ref`s, recording which of them need the
  /// `__toESM` interop wrapper and how. Tracked separately from the statically-written imports a
  /// chunk's own modules carry, because the module that wrote the import may itself have been
  /// tree-shaken away while the reference to it survived (issue #10069).
  ///
  /// Keyed by *observer* — the module whose included code holds the surviving reference, not the
  /// importer that wrote `import ... from 'external'`, which is routinely tree-shaken away. Keeping
  /// each observer's mode separate lets a chunk aggregate only the observations it actually
  /// contains, instead of inheriting another chunk's Node mode and emitting a second wrapper.
  ///
  /// Inclusion runs before chunking, so membership is resolved later against
  /// `ChunkGraph::module_to_chunk`. An observer that still ends up without a chunk cannot be
  /// attributed, and callers must fall back to honouring it in every chunk.
  interop_uses: FxHashMap<SymbolRef, FxHashMap<ModuleIdx, ExternalInteropUse>>,
}

impl UsedExternalSymbols {
  #[inline]
  pub fn insert(&mut self, symbol_ref: SymbolRef) {
    self.inner.insert(symbol_ref);
  }

  #[inline]
  pub fn contains(&self, symbol_ref: &SymbolRef) -> bool {
    self.inner.contains(symbol_ref)
  }

  /// Record that `namespace_ref` (an external module's canonical namespace ref) is observed as an
  /// ES module by an importer that Node does (`node_esm`) or does not treat as ESM. `observer` is
  /// the module whose included code holds the surviving reference.
  #[inline]
  pub fn note_interop_use(
    &mut self,
    namespace_ref: SymbolRef,
    node_esm: bool,
    observer: ModuleIdx,
  ) {
    let use_ = self.interop_uses.entry(namespace_ref).or_default().entry(observer).or_default();
    use_.insert(if node_esm {
      ExternalInteropUse::NODE_ESM
    } else {
      ExternalInteropUse::NON_NODE_ESM
    });
  }

  /// Record that `observer` exposes `namespace_ref` as a namespace object directly (not only
  /// through `.default`), reading either the Node-mode binding (`reads_node_binding = true`) or
  /// the plain binding (`reads_node_binding = false`). Kept separate from `note_interop_use` so
  /// recording which binding needs `Symbol.toStringTag` never changes which interop modes a chunk
  /// renders.
  #[inline]
  pub fn note_namespace_tag(
    &mut self,
    namespace_ref: SymbolRef,
    reads_node_binding: bool,
    observer: ModuleIdx,
  ) {
    let use_ = self.interop_uses.entry(namespace_ref).or_default().entry(observer).or_default();
    use_.insert(if reads_node_binding {
      ExternalInteropUse::NODE_ESM_NAMESPACE
    } else {
      ExternalInteropUse::NON_NODE_ESM_NAMESPACE
    });
  }

  /// All recorded interop uses with their per-observer modes.
  ///
  /// `patch_module_dependencies` asks about every external reference in the bundle, so any
  /// per-query answer it needs that folds over an external's observers (e.g. "is one of them not
  /// included?") must be precomputed over this iterator instead — folding on each query would make
  /// that walk quadratic in the number of modules observing a popular external.
  #[inline]
  pub fn iter_interop_uses(
    &self,
  ) -> impl Iterator<Item = (&SymbolRef, &FxHashMap<ModuleIdx, ExternalInteropUse>)> {
    self.interop_uses.iter()
  }

  /// Per-observer modes for `namespace_ref`. Absent when nothing observed it as an ES module.
  #[inline]
  pub fn interop_uses_by_observer(
    &self,
    namespace_ref: &SymbolRef,
  ) -> Option<&FxHashMap<ModuleIdx, ExternalInteropUse>> {
    self.interop_uses.get(namespace_ref)
  }

  #[inline]
  pub fn has_interop_use(&self) -> bool {
    !self.interop_uses.is_empty()
  }
}
