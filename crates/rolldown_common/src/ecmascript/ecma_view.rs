use std::sync::Arc;

use crate::{ConstExportMeta, DeferredWriteConstant, SourcemapChainElement};
use arcstr::ArcStr;
use bitflags::bitflags;
use oxc::{
  semantic::{NodeId, SymbolId},
  span::Span,
};
use oxc_index::IndexVec;
use oxc_str::CompactStr;
use rolldown_utils::indexmap::{FxIndexMap, FxIndexSet};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  ExportsKind, HmrInfo, ImportRecordIdx, ImporterRecord, LocalExport, MemberExprWriteKind,
  ModuleDefFormat, ModuleIdList, ModuleIdx, NamedImport, ResolvedImportRecord, StmtEvalFlags,
  StmtInfoIdx, SymbolRef, dynamic_import_usage::DynamicImportExportsUsage,
  side_effects::DeterminedSideEffects,
};

/// The scan results of a module that change when the build keeps the deferred evaluation of
/// `import defer`. The other fields of `EcmaView` and `StmtInfo` keep the results of an eager
/// import, as with `experimental.importDefer` off. Thus a build that does not support the deferral
/// can lower each deferred import to a normal import. See internal-docs/import-defer/implementation.md.
#[derive(Debug, Default, Clone)]
pub struct ImportDeferScan {
  /// The flags of each statement whose flags change when a property read of a deferred namespace
  /// is not pure. Such a read evaluates the deferred module. `StmtInfo::eval_flags` keeps the
  /// flags of an eager import.
  pub eval_flags: Vec<(StmtInfoIdx, StmtEvalFlags)>,
  /// The writes to a property of a deferred namespace (`ns.x = 1`). With an eager import, each
  /// write is an `assign_to_import` error. A build that keeps the deferral keeps the write: the
  /// namespace object rejects it at run time, and the write does not evaluate the module.
  pub namespace_writes: Vec<DeferredNamespaceWrite>,
}

/// The data of the `assign_to_import` error of a write to a deferred namespace.
#[derive(Debug, Clone)]
pub struct DeferredNamespaceWrite {
  pub span: Span,
  pub name: ArcStr,
  pub import_decl_span: Span,
  pub imported_name: ArcStr,
}

/// Candidate direct computed member writes/deletes on imported bindings recorded when
/// `experimental.importDefer` is enabled, so `resolve_member_expr_refs` can enforce `TypeError`
/// when the base resolves to a deferred namespace in sloppy non-ESM output.
#[derive(Debug, Default, Clone)]
pub struct DeferredComputedMemberWrites {
  /// Direct writes/deletes on a `named_imports` binding (`ns[k] = 2`, `delete ns?.[k]`).
  pub direct: Vec<(SymbolRef, NodeId, MemberExprWriteKind)>,
  /// Computed member writes/deletes immediately wrapping a static `MemberExprRef` chain
  /// (`eager.ns[k] = 2`, `delete eager.ns?.[k]`), keyed by the static chain's `NodeId`.
  pub on_member_chain: FxHashMap<NodeId, (NodeId, MemberExprWriteKind)>,
}

bitflags! {
    #[derive(Debug, Default, Clone, Copy)]
    pub struct EcmaViewMeta: u16 {
        const Eval = 1;
        const HasLazyExport = 1 << 1;
        const HasStarExport = 1 << 2;
        const SafelyTreeshakeCommonjs = 1 << 3;
        /// If a module has side effects or has top-level global variable access
        const ExecutionOrderSensitive = 1 << 4;
        /// If the module has top-level empty function, if any module has top level empty function, we need
        /// to apply cross module optimization.
        const TopExportedSideEffectsFreeFunction = 1 << 5;
        /// Module evaluation reads at least one imported binding.
        const TopLevelImportRead = 1 << 6;
        /// Local initialization creates data and functions without observing outside state.
        const IndependentInitialization = 1 << 7;
        /// A plugin set `moduleSideEffects: false` for this module, including via `getModuleInfo`.
        const PluginSetModuleSideEffectsFalse = 1 << 8;
    }
}

/// One occurrence of `import.meta.ROLLDOWN_FILE_URL_<referenceId>`.
#[derive(Debug, Clone)]
pub struct RolldownFileUrlReference {
  /// Cross-pass identity of the member expression; the key the module finalizer
  /// looks the replacement up by (see internal-docs/ast-mutation/implementation.md).
  pub node_id: NodeId,
  /// The enclosing top-level statement, so occurrences whose statement is
  /// tree-shaken away can be skipped when invoking the `resolveFileUrl` hook.
  pub stmt_info_idx: StmtInfoIdx,
  /// The `<referenceId>` suffix, as handed out by `emitFile`.
  pub reference_id: CompactStr,
  /// Optional `urlId`
  pub url_id: Option<CompactStr>,
}

/// One `new URL('path', import.meta.url)`.
#[derive(Debug, Clone)]
pub struct NewUrlReference {
  pub import_record_idx: ImportRecordIdx,
  /// The file emitted for the target. `None` for an external or ignored target, whose URL is left
  /// as written.
  pub file_ref: Option<ArcStr>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ThisExprReplaceKind {
  /// It depends on `context` set by the user. If it's unset, replace it with `undefined`.
  Context,
  /// The top-level `this` of a CommonJS module, which is the initial exports object of the module.
  /// If the finalizer prints the module inside a CJS closure, it prints `this` as
  /// `EcmaView::cjs_this_ref`. If the module is an unwrapped CommonJS entry, the finalizer keeps
  /// `this`, which is the module `this` of Node. The HMR finalizer prints its own exports reference
  /// instead.
  Exports,
}

#[inline]
#[expect(clippy::implicit_hasher)]
pub fn generate_replace_this_expr_map(
  set: &FxHashSet<NodeId>,
  kind: ThisExprReplaceKind,
) -> FxHashMap<NodeId, ThisExprReplaceKind> {
  set.iter().map(|node_id| (*node_id, kind)).collect()
}

impl EcmaViewMeta {
  #[inline]
  pub fn has_eval(&self) -> bool {
    self.contains(Self::Eval)
  }
  #[inline]
  pub fn has_lazy_export(&self) -> bool {
    self.contains(Self::HasLazyExport)
  }
  #[inline]
  pub fn has_star_export(&self) -> bool {
    self.contains(Self::HasStarExport)
  }
}

/// Where a named export's value comes from: the module's own declaration, or a re-export of an
/// import.
///
/// This classification is the contract between the lazy-barrel loader and tree shaking's
/// body-demand gating, and the two sides MUST agree: the loader loads every plain import record
/// of a barrel as soon as one of its *own* exports is requested (`BarrelInfo::local` in
/// `take_needed_records`), and tree shaking includes the module's gated side-effect statements as
/// soon as one of its *own* exports is used (`compute_body_demand_keys`). If they classified an
/// export differently, a retained statement could reference an import record that was never
/// loaded — a free identifier at runtime (the #9806 bug family). Keeping the classification in
/// one place makes that agreement hold by construction.
pub enum ExportOrigin<'a> {
  /// Declared by the module itself: `export const a = ...`, `export function f() {}`, or a plain
  /// `export { local }` of a local binding.
  Own,
  /// Re-exports an import: `export { a } from './x'`, `export * as ns from './x'`, or
  /// `import { a } from './x'; export { a }`.
  ReExport(&'a NamedImport),
}

impl EcmaView {
  /// Classify a named export as the module's own declaration or a re-export of an import.
  /// See [`ExportOrigin`] for why this must stay the single source of truth.
  pub fn classify_export(&self, local_export: &LocalExport) -> ExportOrigin<'_> {
    match self.named_imports.get(&local_export.referenced) {
      Some(named_import) => ExportOrigin::ReExport(named_import),
      None => ExportOrigin::Own,
    }
  }

  /// Lazy barrel and body-demand tree shaking both use this, so they agree. See [`ExportOrigin`].
  pub fn can_defer_body(&self) -> bool {
    matches!(self.side_effects, DeterminedSideEffects::UserDefined(false))
      && matches!(self.exports_kind, ExportsKind::Esm)
      && !self.meta.has_eval()
  }
}

#[derive(Debug, Clone)]
pub struct EcmaView {
  pub dummy_record_set: FxHashSet<NodeId>,
  pub source: ArcStr,
  /// A declared module size that [`crate::Module::size`] uses instead of the length of the code.
  /// It is not specific to plugins.
  ///
  /// It has two sources: `declaredModuleSize` returned by a `load` or `transform` hook, and Rolldown itself for native JSON, whose AST keeps no source text.
  ///
  /// When another kind of module cannot be measured by its code length, declare its size here too, rather than adding a field or a fallback.
  pub declared_module_size: Option<usize>,
  pub def_format: ModuleDefFormat,
  /// Represents [Module Namespace Object](https://tc39.es/ecma262/#sec-module-namespace-exotic-objects)
  pub namespace_object_ref: SymbolRef,
  pub named_imports: FxIndexMap<SymbolRef, NamedImport>,
  pub named_exports: FxHashMap<CompactStr, LocalExport>,
  pub cjs_literal_export_names: FxIndexSet<CompactStr>,
  pub import_records: IndexVec<ImportRecordIdx, ResolvedImportRecord>,
  /// Cross-pass AST-node side tables use post-semantic `NodeId`. See internal-docs/ast-mutation/implementation.md.
  ///
  /// The key is the `NodeId` of `ImportDeclaration`, `ImportExpression`,
  /// `ExportFromDeclaration`, or `ExportAllDeclaration`.
  /// and `CallExpression`(only when the callee is `require`).
  pub imports: FxHashMap<NodeId, ImportRecordIdx>,
  pub exports_kind: ExportsKind,
  pub default_export_ref: SymbolRef,
  /// Built once by the scan and only read after it. Shared so that cloning the
  /// module table for every incremental build does not deep-copy each module's
  /// source maps.
  #[expect(
    clippy::rc_buffer,
    reason = "the scan extends and reorders a fresh chain in place through `Arc::make_mut`, which `Arc<[T]>` cannot do"
  )]
  pub sourcemap_chain: Arc<Vec<SourcemapChainElement>>,
  /// Sorted, unique IDs shared with plugin module info. Rebuilds replace the whole slice.
  pub importers: ModuleIdList,
  pub importers_idx: FxIndexSet<ModuleIdx>,
  /// Sorted, unique IDs of dynamic importers, shared with plugin module info.
  pub dynamic_importers: ModuleIdList,
  // the idx of all modules that import this module via dynamic import()
  pub dynamic_importers_idx: FxIndexSet<ModuleIdx>,
  // the module ids statically imported by this module
  pub imported_ids: ModuleIdList,
  // the module ids imported by this module via dynamic import()
  pub dynamically_imported_ids: ModuleIdList,
  pub side_effects: DeterminedSideEffects,
  pub ast_usage: EcmaModuleAstUsage,
  pub self_referenced_class_decl_symbol_ids: FxHashSet<SymbolId>,
  // the range of hashbang in source
  pub hashbang_range: Option<Span>,
  pub directive_range: Vec<Span>,
  pub meta: EcmaViewMeta,
  /// `NodeId` of `new URL('path', import.meta.url)` -> its reference.
  pub new_url_references: FxHashMap<NodeId, NewUrlReference>,
  /// `NodeId` of `'key' in ns`, where `ns` is a namespace import -> `key`.
  pub namespace_in_checks: FxHashMap<NodeId, CompactStr>,
  /// Occurrences of `import.meta.ROLLDOWN_FILE_URL_<referenceId>[_<urlId>]`, in source order.
  /// One entry per occurrence: the `resolveFileUrl` hook is called per occurrence,
  /// matching Rollup, so duplicates are meaningful.
  pub rolldown_file_url_references: Vec<RolldownFileUrlReference>,
  pub this_expr_replace_map: FxHashMap<NodeId, ThisExprReplaceKind>,
  /// The facade symbol for the top-level `this` of a CommonJS module. The scanner makes it for each
  /// CommonJS module that reads its top-level `this`, and `determine_module_exports_kind` makes it
  /// for a module that reads its top-level `this` when it promotes the module from
  /// `ExportsKind::None` to `ExportsKind::CommonJs`. If the finalizer prints the module inside a
  /// CJS closure, the renamer gives the symbol a name, and the finalizer prints it as the third
  /// parameter of the closure. The runtime passes the initial exports object of the module to that
  /// parameter. The name is synthesized, so no binding of the module can capture it. An unwrapped
  /// CommonJS entry does not use this symbol. See internal-docs/renaming/design.md.
  pub cjs_this_ref: Option<SymbolRef>,

  pub hmr_hot_ref: Option<SymbolRef>,
  pub hmr_info: HmrInfo,
  pub constant_export_map: FxHashMap<SymbolId, ConstExportMeta>,
  /// Exported `let`s that become constants when no code can call their writers.
  /// See internal-docs/constant-branches/implementation.md.
  pub deferred_write_constants: Vec<DeferredWriteConstant>,
  /// Enum member constant values, keyed by the symbol of a top-level enum → member name → value.
  /// Used by the finalizer to inline `Direction.Up` style accesses across modules.
  /// Contains both const and regular enums.
  pub enum_member_value_map: FxHashMap<SymbolId, FxHashMap<CompactStr, ConstExportMeta>>,
  /// Use `Box` since it is rarely used also it could reduce the size of `EcmaView`, .
  pub json_module_none_self_reference_included_symbol: Option<Box<FxHashSet<SymbolRef>>>,
  /// Import record indices for `module.exports = require(...)` patterns.
  pub cjs_reexport_import_record_ids: Vec<ImportRecordIdx>,
  /// Members called on a dynamic import's namespace, e.g. `foo` in
  /// `import('mod').then(ns => ns.foo())`.
  pub dynamic_import_called_names: FxHashMap<ImportRecordIdx, FxHashSet<CompactStr>>,
  pub dynamic_import_rec_exports_usage: FxHashMap<ImportRecordIdx, DynamicImportExportsUsage>,
  /// `Some` only for a module with an `import defer` that the scanner kept.
  pub import_defer_scan: Option<Box<ImportDeferScan>>,
  /// Candidate direct computed member writes/deletes on imported bindings when
  /// `experimental.importDefer` is enabled.
  pub deferred_computed_member_writes: Option<Box<DeferredComputedMemberWrites>>,
}

impl EcmaView {
  /// Re-derives the importer sets from this module's `ImporterRecord`s.
  pub fn rebuild_importer_sets(&mut self, records: &[ImporterRecord]) {
    let mut importers = Vec::new();
    self.importers_idx.clear();
    let mut dynamic_importers = Vec::new();
    self.dynamic_importers_idx.clear();
    for record in records {
      if record.kind.is_static() {
        importers.push(record.importer_path.clone());
        self.importers_idx.insert(record.importer_idx);
      } else {
        dynamic_importers.push(record.importer_path.clone());
        // Only real `import()` edges join the walkable dynamic-importer set; `HotAccept`
        // and other non-static records are not import edges.
        if record.kind.is_dynamic() {
          self.dynamic_importers_idx.insert(record.importer_idx);
        }
      }
    }
    importers.sort_unstable();
    importers.dedup();
    dynamic_importers.sort_unstable();
    dynamic_importers.dedup();
    self.importers = importers.into_iter().collect();
    self.dynamic_importers = dynamic_importers.into_iter().collect();
  }
}

bitflags! {
    #[derive(Debug, Clone, Copy)]
    pub struct EcmaModuleAstUsage: u16 {
        const ModuleRef = 1;
        const ExportsRef = 1 << 1;
        /// If the module has `Object.defineProperty(module.exports, "__esModule", { value: true })` or it's variant
        const EsModuleFlag = 1 << 2;
        const AllStaticExportPropertyAccess = 1 << 3;
        /// module.exports = require('mod');
        const IsCjsReexport = 1 << 4;
        const TopLevelAwait = 1 << 5;
        const UnknownExportsRead = 1 << 6;
        /// Top-level return statement (only valid in CommonJS)
        const TopLevelReturn = 1 << 7;
        /// `import.meta.hot.acceptExports(...)` is called somewhere in the module
        const HmrAcceptExports = 1 << 8;
        /// The entire module is `module.exports = require(...)`.
        const DirectCjsReexport = 1 << 9;
        const ModuleOrExports = Self::ModuleRef.bits() | Self::ExportsRef.bits();
    }
}
