use std::{
  fmt::Debug,
  ops::{Deref, DerefMut},
};

use oxc::{semantic::NodeId, span::Span};
use oxc_str::CompactStr;

use crate::{ImportAttributes, ImportKind, ModuleIdx, StmtInfoIdx, SymbolRef};

oxc_index::define_index_type! {
  pub struct ImportRecordIdx = u32;
}

/// Information about a dynamic import expression, used to track the relationship
/// between an import record and its source location in the AST.
#[derive(Debug, Clone, Copy)]
pub struct DynamicImportExprInfo {
  /// Index of the top-level statement containing the dynamic import expression
  pub stmt_info_idx: StmtInfoIdx,
  /// Node ID of the `ImportExpression` node in the AST
  pub node_id: NodeId,
}

#[derive(Debug, Clone)]
pub struct ImportRecordStateInit {
  /// Span of the module request.
  pub span: Span,
  /// Span of the import site that created this record.
  pub importer_span: Span,
}

#[derive(Debug, Clone, Copy)]
pub struct ImportRecordStateResolved {
  /// Span of the import site that created this record.
  pub importer_span: Span,
  pub resolved_module: Option<ModuleIdx>,
}

impl ImportRecordStateResolved {
  /// We are extremely sure the import record is resolved when calling this method.
  pub fn into_resolved_module(self) -> ModuleIdx {
    self.resolved_module.expect("ImportRecordStateResolved: module not resolved")
  }
}

bitflags::bitflags! {
  #[derive(Debug, Clone, Copy)]
  pub struct ImportRecordMeta: u32 {
    /// the import is inserted during ast transformation, can't get source slice from the original source file
    const IsUnspannedImport = 1 << 0;
    /// `export * from 'mod'` only
    const IsExportStar = 1 << 1;
    ///  Tell the finalizer to use the runtime "__require()" instead of "require()"
    const CallRuntimeRequire = 1 << 2;
    ///  `require('mod')` is used to load the module only
    const IsRequireUnused = 1 << 3;
    /// if the import record is in a try-catch block
    const InTryCatchBlock = 1 << 4;
    /// Whether it is a pure dynamic import, aka a dynamic import only reference a module without using
    /// its exports e.g.
    /// ```js
    /// import('mod');
    /// import('mod').then(mod => {});
    /// const a = await import('mod'); // the a is never be referenced
    /// ```
    const PureDynamicImport = 1 << 5;
    /// Whether it is a pure dynamic import referenced a side effect free module
    const DeadDynamicImport = 1 << 6;
    /// Whether the import is a top level import
    const IsTopLevel = 1 << 7;
    const JsonModule = 1 << 8;
    /// A dynamic `import.source()` of a bundled `.wasm` file redirected directly to the external
    /// asset placeholder emitted by `builtin:source-phase-wasm` (`preserve` / `default-import`).
    const DirectWasmSourceDynamicImport = 1 << 9;
    /// The import record is solely for re-export purposes, created by
    /// `export { .. } from '..'` or `export * as ns from '..'`
    const IsReExportOnly = 1 << 10;
    /// A direct CommonJS star export lowered to named re-exports for a dynamic entry.
    const CjsStarNamedExports = 1 << 11;
    /// The record is a deferred import: `import defer * as ns from 'mod'` or `import.defer('mod')`.
    /// The scanner sets it only when `experimental.importDefer` is on. A build that does not
    /// support the deferral clears it before the link stage.
    const DeferPhase = 1 << 12;
    /// Use the cached runtime conversion for this bundled ESM require.
    const UseCachedEsmRequire = 1 << 13;
    /// Binding redeclarations or direct eval can expose more namespace keys.
    const DynamicImportNamespaceUncertain = 1 << 14;
    /// The record is a source phase import: `import source x from 'mod'` or `import.source('mod')`.
    /// See internal-docs/source-phase-imports/implementation.md.
    const SourcePhase = 1 << 15;
    /// The record imports or re-exports `"default"` (`import d from '...'`, `import { default as d }`,
    /// `export { default } from '...'`). Recorded during scanning so interop queries stay O(1).
    const ImportsDefault = 1 << 16;
    /// The record exposes the namespace object directly (`import * as ns from '...'` or
    /// `export * as ns from '...'`). Recorded during scanning so interop/tag queries stay O(1).
    const ImportsNamespace = 1 << 17;

    const TopLevelPureDynamicImport = Self::IsTopLevel.bits() | Self::PureDynamicImport.bits();
  }
}

#[derive(Debug, Clone)]
pub struct ImportRecord<State: Debug + Clone> {
  pub state: State,
  /// `./lib.js` in `import { foo } from './lib.js';`
  pub module_request: CompactStr,
  pub kind: ImportKind,
  /// We will turn `import { foo } from './cjs.js'; console.log(foo);` to `var import_foo = require_cjs(); console.log(importcjs.foo)`;
  /// `namespace_ref` represent the potential `import_foo` in above example. It's useless if we imported n esm module.
  pub namespace_ref: SymbolRef,
  pub meta: ImportRecordMeta,
  /// `{ type: 'json' }` in `import data from './data.json' with { type: 'json' }`.
  pub attributes: ImportAttributes,
  /// Information about the dynamic import expression, if this is a dynamic import.
  /// Contains the statement index and AST node ID for tracking purposes.
  ///
  /// Wrapped in `Box` to reduce the size of `ImportRecord` since this field is only
  /// used for dynamic imports (a minority of import records), keeping the common case small.
  pub dynamic_import_expr_info: Option<Box<DynamicImportExprInfo>>,
}

impl<State: Debug + Clone> ImportRecord<State> {
  pub fn is_unspanned(&self) -> bool {
    self.meta.contains(ImportRecordMeta::IsUnspannedImport)
  }

  pub fn is_defer_phase(&self) -> bool {
    self.meta.contains(ImportRecordMeta::DeferPhase)
  }

  pub fn is_source_phase(&self) -> bool {
    self.meta.contains(ImportRecordMeta::SourcePhase)
  }
}

impl<T: Debug + Clone> Deref for ImportRecord<T> {
  type Target = T;

  fn deref(&self) -> &Self::Target {
    &self.state
  }
}

impl<T: Debug + Clone> DerefMut for ImportRecord<T> {
  fn deref_mut(&mut self) -> &mut Self::Target {
    &mut self.state
  }
}

pub type RawImportRecord = ImportRecord<ImportRecordStateInit>;

impl RawImportRecord {
  pub fn new(
    specifier: CompactStr,
    kind: ImportKind,
    namespace_ref: SymbolRef,
    span: Span,
    importer_span: Span,
    dynamic_import_expr_info: Option<Box<DynamicImportExprInfo>>,
  ) -> RawImportRecord {
    RawImportRecord {
      module_request: specifier,
      kind,
      namespace_ref,
      meta: ImportRecordMeta::empty(),
      state: ImportRecordStateInit { span, importer_span },
      attributes: ImportAttributes::default(),
      dynamic_import_expr_info,
    }
  }

  pub fn with_meta(mut self, meta: ImportRecordMeta) -> Self {
    self.meta = meta;
    self
  }

  pub fn into_resolved(self, resolved_module: Option<ModuleIdx>) -> ResolvedImportRecord {
    ResolvedImportRecord {
      state: ImportRecordStateResolved { importer_span: self.state.importer_span, resolved_module },
      module_request: self.module_request,
      kind: self.kind,
      namespace_ref: self.namespace_ref,
      meta: self.meta,
      attributes: self.attributes,
      dynamic_import_expr_info: self.dynamic_import_expr_info,
    }
  }
}

pub type ResolvedImportRecord = ImportRecord<ImportRecordStateResolved>;
