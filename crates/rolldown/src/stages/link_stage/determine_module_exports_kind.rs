use rolldown_common::{
  EcmaModuleAstUsage, ExportsKind, ImportKind, ImportRecordIdx, ImportRecordMeta, Module,
  ModuleIdx, OutputFormat, ThisExprReplaceKind, WrapKind,
};
use rolldown_utils::IndexBitSet;

use crate::utils::external_import_interop::import_record_needs_interop;

use super::LinkStage;

impl LinkStage<'_> {
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn determine_module_exports_kind(&mut self, eager: &IndexBitSet<ModuleIdx>) {
    // Iterate by index so that we can release the iterator borrow on `module_table`
    // before mutating an importee's `exports_kind` via `as_normal_mut`. Reads and
    // writes interleave in the same order as the original closure walk, preserving
    // the "earlier importer's promotion is observed by later importers" semantics.
    let importer_indices: Vec<_> = self
      .module_table
      .modules
      .iter_enumerated()
      .filter_map(|(idx, m)| matches!(m, Module::Normal(_)).then_some(idx))
      .collect();

    // Wrap every required module, and make one without module syntax CommonJS, before the walk,
    // whose order varies between builds. When code splitting is disabled, `import()` behaves like
    // a `require()` that returns a promise. See
    // internal-docs/linking/determine-module-exports-kind/implementation.md.
    let code_splitting_disabled = self.options.code_splitting.is_disabled();
    let required: Vec<(ModuleIdx, bool)> = self
      .module_table
      .modules
      .iter()
      .filter_map(Module::as_normal)
      .flat_map(|m| &m.import_records)
      .filter(|rec| {
        rec.kind == ImportKind::Require
          || (rec.kind == ImportKind::DynamicImport && code_splitting_disabled)
      })
      .filter_map(|rec| rec.resolved_module.map(|idx| (idx, rec.kind == ImportKind::Require)))
      .collect();
    for (module_idx, is_require) in required {
      // A static path from the entry already evaluates this target. A real require() or a
      // lazy importer may still wrap it. See internal-docs/linking/determine-module-exports-kind/implementation.md.
      if !is_require && eager.has_bit(module_idx) {
        continue;
      }
      if let Some(module) = self.module_table[module_idx].as_normal() {
        let wrap_kind = match module.exports_kind {
          ExportsKind::Esm => WrapKind::Esm,
          ExportsKind::CommonJs => WrapKind::Cjs,
          ExportsKind::None if !is_require && module.is_default_only_json_module() => {
            // A `with { type: 'json' }` module imported via `import()` stays ESM (default-only)
            // instead of becoming CommonJS, whose `__toESM` interop would expose top-level keys.
            // Keep `WrapKind::Esm` so the JSON object is allocated lazily on the first `import()`.
            WrapKind::Esm
          }
          ExportsKind::None => {
            self.promote_to_commonjs(module_idx);
            WrapKind::Cjs
          }
        };
        self.metas[module_idx].set_wrap_kind(wrap_kind);
      }
    }

    for importer_idx in importer_indices {
      let n_records = match &self.module_table[importer_idx] {
        Module::Normal(m) => m.import_records.len(),
        Module::External(_) => continue,
      };

      for rec_pos in 0..n_records {
        let (kind, importee_idx) = {
          let Module::Normal(m) = &self.module_table[importer_idx] else { continue };
          let rec = &m.import_records[ImportRecordIdx::from_usize(rec_pos)];
          let Some(importee_idx) = rec.resolved_module else { continue };
          (rec.kind, importee_idx)
        };
        let (importee_kind, has_lazy) = match &self.module_table[importee_idx] {
          Module::Normal(m) => (m.exports_kind, m.meta.has_lazy_export()),
          Module::External(_) => continue,
        };
        match kind {
          ImportKind::Import => {
            if matches!(importee_kind, ExportsKind::None) && !has_lazy {
              // `import`ing a module with `ExportsKind::None` promotes it to `ExportsKind::Esm`.
              if let Some(m) = self.module_table[importee_idx].as_normal_mut() {
                m.exports_kind = ExportsKind::Esm;
              }
            }
          }
          ImportKind::AtImport => {
            unreachable!("A Js module would never import a CSS module via `@import`");
          }
          ImportKind::UrlImport => {
            unreachable!("A Js module would never import a CSS module via `url()`");
          }
          ImportKind::Require
          | ImportKind::DynamicImport
          | ImportKind::NewUrl
          | ImportKind::HotAccept => {}
        }
      }

      let Module::Normal(importer) = &self.module_table[importer_idx] else { continue };
      let is_entry = self.entries.contains_key(&importer.idx);
      // A hoisting candidate skips the default wrapper. The overrides above still win. See
      // internal-docs/commonjs-hoisting/implementation.md.
      if matches!(importer.exports_kind, ExportsKind::CommonJs)
        && !self.commonjs_hoisting_candidates.contains(&importer.idx)
        && (!is_entry
          || matches!(self.options.format, OutputFormat::Esm)
          || (matches!(self.options.format, OutputFormat::Iife | OutputFormat::Umd)
            && importer.ast_usage.intersects(EcmaModuleAstUsage::ModuleOrExports)))
      {
        self.metas[importer.idx].set_wrap_kind(WrapKind::Cjs);
      }
    }
  }

  /// Builds the `safely_merge_cjs_ns_map` which groups ESM imports of the same CommonJS module.
  ///
  /// This optimization allows multiple ESM imports of the same CommonJS module to share
  /// a single namespace binding, reducing code size.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn determine_safely_merge_cjs_ns(&mut self) {
    // Merging moves the surviving `require` call to whichever importer statement stays included,
    // which can shift a CommonJS module's evaluation past later statements. Under strict execution
    // order that reordering is an observable correctness break that wrapping cannot repair, so we
    // keep every importer's own call site instead (the CJS wrapper memoizes, so the only cost is a
    // few extra bytes).
    if self.options.is_strict_execution_order_enabled() {
      return;
    }
    for importer in self.module_table.modules.iter().filter_map(Module::as_normal) {
      for (rec_idx, rec) in importer.import_records.iter_enumerated() {
        // A deferred import keeps its own binding: it gets its value at the first access, not
        // at the import statement.
        if !matches!(rec.kind, ImportKind::Import)
          || rec.meta.contains(ImportRecordMeta::IsExportStar)
          || rec.is_defer_phase()
        {
          continue;
        }

        if let Some(importee) =
          rec.resolved_module.and_then(|importee_idx| self.module_table[importee_idx].as_normal())
          && matches!(importee.exports_kind, ExportsKind::CommonJs)
        {
          let info = self.safely_merge_cjs_ns_map.entry(importee.idx).or_default();
          info.namespace_refs.push(rec.namespace_ref);
          info.needs_interop |= import_record_needs_interop(importer, rec_idx);
        }
      }
    }
  }

  /// Promotes a module with `ExportsKind::None` to `ExportsKind::CommonJs` and makes its top-level
  /// `this` its exports object, as the scanner does for a module with CommonJS syntax. See
  /// internal-docs/linking/determine-module-exports-kind/implementation.md.
  fn promote_to_commonjs(&mut self, module_idx: ModuleIdx) {
    let Some(m) = self.module_table[module_idx].as_normal_mut() else { return };
    m.exports_kind = ExportsKind::CommonJs;
    if m.ecma_view.this_expr_replace_map.is_empty() || m.ecma_view.cjs_this_ref.is_some() {
      return;
    }
    for kind in m.ecma_view.this_expr_replace_map.values_mut() {
      *kind = ThisExprReplaceKind::Exports;
    }
    // Top-level `this` is the module's exports object, an implicit `exports` reference.
    m.ecma_view.ast_usage.insert(EcmaModuleAstUsage::ExportsRef);
    m.ecma_view.cjs_this_ref = Some(self.symbols.create_facade_root_symbol_ref(module_idx, "this"));
  }
}
