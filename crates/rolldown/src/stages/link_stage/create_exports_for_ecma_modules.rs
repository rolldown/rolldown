use std::collections::hash_map::Entry;

use rolldown_common::{
  DeclaredSymbols, EntryPoint, ExportsKind, ImportKind, ImportRecordMeta, Module, ModuleIdx,
  ModuleTable, OutputExports, OutputFormat, PreserveEntrySignatures,
  SharedNormalizedBundlerOptions, StmtInfo, StmtInfoMeta, SymbolRef, SymbolRefFlags,
  TaggedSymbolRef, WrapKind, dynamic_import_usage::DynamicImportExportsUsage,
  side_effects::DeterminedSideEffects,
};
use rolldown_utils::IndexBitSet;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::smallvec;

use crate::{
  types::linking_metadata::{InlinedDynamicNamespace, LinkingMetadata, LinkingMetadataVec},
  utils::chunk::normalize_preserve_entry_signature,
};

use super::{LinkStage, bind_imports_and_exports::record_star_reexport_path};

fn init_entry_point_stmt_info(
  meta: &mut LinkingMetadata,
  entry: &EntryPoint,
  namespace_object_ref: SymbolRef,
  dynamic_import_exports_usage_map: &FxHashMap<ModuleIdx, DynamicImportExportsUsage>,
  options: &SharedNormalizedBundlerOptions,
  overrode_preserve_entry_signature_map: &FxHashMap<ModuleIdx, PreserveEntrySignatures>,
  is_dynamic_imported: bool,
) {
  let mut referenced_symbols = vec![];

  // Include the wrapper if present
  if !matches!(meta.wrap_kind(), WrapKind::None) {
    // If a commonjs module becomes an entry point while targeting esm, we need to at least add a `export default require_foo();`
    // statement as some kind of syntax sugar. So users won't need to manually create a proxy file with `export default require('./foo.cjs')` in it.
    referenced_symbols.push((meta.wrapper_ref.unwrap(), false));
  }

  // A module of a deferred closure does not evaluate when its own chunk loads
  // (`ChunkGraph::lazy_dynamic_defer_host`). So `import('./x')` reads `init_x` and `x_exports`
  // from that chunk, and `import.defer('./x')` reads `x_deferred`. No statement of the importer
  // references these symbols, because that reference would import the chunk statically.
  if meta.wrapped_by_import_defer
    && matches!(meta.wrap_kind(), WrapKind::Esm)
    && is_dynamic_imported
  {
    referenced_symbols.push((namespace_object_ref, false));
  }
  if meta.dynamic_defer_target
    && let Some(deferred_ref) = meta.deferred_namespace_ref
  {
    referenced_symbols.push((deferred_ref, false));
  }

  let normalized_entry_signature =
    normalize_preserve_entry_signature(overrode_preserve_entry_signature_map, options, entry.idx);

  if !matches!(normalized_entry_signature, PreserveEntrySignatures::False) || is_dynamic_imported {
    for (_, resolved_export) in meta.referenced_canonical_exports_symbols(
      entry.idx,
      entry.kind,
      dynamic_import_exports_usage_map,
      true,
    ) {
      referenced_symbols.push((resolved_export.symbol_ref, resolved_export.came_from_commonjs));
    }
  }
  // Entry chunk need to generate exports, so we need reference to all exports to make sure they are included in tree-shaking.

  // The entry chunk copies the namespace object onto `exports`.
  if meta.entry_copies_namespace_to_exports {
    referenced_symbols.push((namespace_object_ref, false));
  }

  meta.referenced_symbols_by_entry_point_chunk.extend(referenced_symbols);
}

/// Returns `true` when `entry_idx` is an ES module whose chain of `export *` reaches a CommonJS
/// module in the bundle, and no other user-defined entry is on that chain. The namespace object
/// of such an entry would be exported from the chunk of that other entry.
fn star_export_chain_reaches_commonjs(
  module_table: &ModuleTable,
  metas: &LinkingMetadataVec,
  user_entries: &FxHashSet<ModuleIdx>,
  entry_idx: ModuleIdx,
) -> bool {
  let Some(entry) = module_table[entry_idx].as_normal() else { return false };
  if !matches!(entry.exports_kind, ExportsKind::Esm) || !metas[entry_idx].has_dynamic_exports {
    return false;
  }
  let mut reaches_commonjs = false;
  let mut visited = FxHashSet::from_iter([entry_idx]);
  let mut stack = vec![entry];
  while let Some(module) = stack.pop() {
    for importee_idx in module.star_export_module_ids() {
      if !metas[importee_idx].has_dynamic_exports || !visited.insert(importee_idx) {
        continue;
      }
      if user_entries.contains(&importee_idx) {
        return false;
      }
      let Some(importee) = module_table[importee_idx].as_normal() else { continue };
      if matches!(importee.exports_kind, ExportsKind::CommonJs) {
        reaches_commonjs = true;
      } else {
        stack.push(importee);
      }
    }
  }
  reaches_commonjs
}

impl LinkStage<'_> {
  #[tracing::instrument(level = "debug", skip_all)]
  #[expect(clippy::too_many_lines)]
  pub(super) fn create_exports_for_ecma_modules(&mut self) {
    // A partial scan can leave orphans in the module table, so only reachable importers count.
    let reachable = self.reachable_modules();
    for module in &mut self.module_table.modules {
      let Some(module) = module.as_normal_mut().filter(|module| reachable.has_bit(module.idx))
      else {
        continue;
      };
      let usages = std::mem::take(&mut module.ecma_view.dynamic_import_rec_exports_usage);
      for (rec_idx, usage) in usages {
        let Some(importee) = module.import_records[rec_idx].resolved_module else { continue };
        match self.dynamic_import_exports_usage_map.entry(importee) {
          Entry::Vacant(vac) => {
            vac.insert(usage);
          }
          Entry::Occupied(mut occ) => occ.get_mut().merge(usage),
        }
      }
    }

    // See internal-docs/code-splitting/implementation.md.
    let receiver_importees = self
      .module_table
      .modules
      .iter()
      .filter_map(Module::as_normal)
      .filter(|module| reachable.has_bit(module.idx))
      .flat_map(|module| {
        module.ecma_view.dynamic_import_called_names.iter().filter_map(|(rec_idx, names)| {
          let importee = module.import_records[*rec_idx].resolved_module?;
          names
            .iter()
            .any(|name| self.called_export_may_read_this(importee, name))
            .then_some(importee)
        })
      })
      .collect::<FxHashSet<_>>();
    for importee in receiver_importees {
      self.dynamic_import_exports_usage_map.insert(importee, DynamicImportExportsUsage::Complete);
    }

    let declared_side_effect_free = self
      .module_table
      .modules
      .iter()
      .filter(|module| matches!(module.side_effects(), DeterminedSideEffects::UserDefined(false)))
      .map(Module::idx)
      .collect::<FxHashSet<_>>();
    let prune_inline_exports = self.options.format.is_esm()
      && self.options.code_splitting.is_disabled()
      && self.options.treeshake.is_some();
    let mut uncertain_inline_importees = FxHashSet::default();
    for module in &mut self.module_table.modules {
      let Some(module) = module.as_normal_mut().filter(|module| reachable.has_bit(module.idx))
      else {
        continue;
      };
      for record in &mut module.import_records {
        if record.kind != ImportKind::DynamicImport {
          continue;
        }
        let Some(importee) = record.resolved_module else { continue };
        if prune_inline_exports
          && record.meta.contains(ImportRecordMeta::DynamicImportNamespaceUncertain)
        {
          uncertain_inline_importees.insert(importee);
        }
        // An unused top-level import of a module declared side-effect free is removed even when the
        // module exports `then`. With tree shaking, so is an unused `import.source()` (Principle 6
        // of internal-docs/source-phase-imports/design.md).
        if record.meta.contains(ImportRecordMeta::TopLevelPureDynamicImport)
          && (declared_side_effect_free.contains(&importee)
            || (self.options.treeshake.is_some() && record.is_source_phase()))
        {
          continue;
        }
        let meta = &self.metas[importee];
        // Promise resolution calls `then` with the namespace as its receiver.
        if meta.has_dynamic_exports || meta.resolved_exports.contains_key("then") {
          self
            .dynamic_import_exports_usage_map
            .insert(importee, DynamicImportExportsUsage::Complete);
          record.meta.remove(ImportRecordMeta::PureDynamicImport);
        }
      }
    }

    // See internal-docs/linking/reference-needed-symbols/implementation.md.
    if matches!(self.options.format, OutputFormat::Cjs)
      && matches!(self.options.exports, OutputExports::Auto | OutputExports::Named)
      && !self.options.preserve_modules
    {
      let user_entries = self
        .entries
        .iter()
        .filter(|(_, entries)| entries.iter().any(|entry| entry.kind.is_user_defined()))
        .map(|(idx, _)| *idx)
        .collect::<FxHashSet<_>>();
      for &idx in &user_entries {
        let names = &self.metas[idx].sorted_and_non_ambiguous_resolved_exports;
        // `exports: 'auto'` turns an entry that only exports `default` into `module.exports = ...`.
        let default_mode = matches!(self.options.exports, OutputExports::Auto)
          && names.len() == 1
          && names.contains_key("default");
        if default_mode
          || matches!(
            normalize_preserve_entry_signature(
              &self.overrode_preserve_entry_signature_map,
              self.options,
              idx,
            ),
            PreserveEntrySignatures::False
          )
        {
          continue;
        }
        self.metas[idx].entry_copies_namespace_to_exports =
          star_export_chain_reaches_commonjs(&self.module_table, &self.metas, &user_entries, idx);
      }
    }

    for m in &mut self.module_table.modules {
      let Some(ecma_module) = m.as_normal_mut() else { continue };
      let idx = ecma_module.idx;
      let linking_info = &mut self.metas[idx];
      let stmt_infos = &mut self.stmt_infos[idx];

      if let Some(entry) = self.entries.get(&idx).and_then(|entries| entries.first()) {
        init_entry_point_stmt_info(
          linking_info,
          entry,
          ecma_module.namespace_object_ref,
          &self.dynamic_import_exports_usage_map,
          self.options,
          &self.overrode_preserve_entry_signature_map,
          !ecma_module.dynamic_importers.is_empty(),
        );
      }

      // Create facade StmtInfo that declares variables based on the missing exports, so they can participate in the symbol de-conflict and
      // tree-shaking process.
      linking_info.shimmed_missing_exports.iter().for_each(|(_name, symbol_ref)| {
        let stmt_info = StmtInfo {
          declared_symbols: smallvec![TaggedSymbolRef::normal(*symbol_ref)],
          referenced_symbols: vec![],
          eval_flags: false.into(),
          import_records: Vec::new(),
          #[cfg(debug_assertions)]
          debug_label: None,
          meta: StmtInfoMeta::default(),
          ..Default::default()
        };
        stmt_infos.add_stmt_info(stmt_info);
      });

      // Generate export of Module Namespace Object for Namespace Import
      // - Namespace import: https://tc39.es/ecma262/#prod-NameSpaceImport
      // - Module Namespace Object: https://tc39.es/ecma262/#sec-module-namespace-exotic-objects
      // Though Module Namespace Object is created in runtime, as a bundler, we have stimulus the behavior in compile-time and generate a
      // real statement to construct the Module Namespace Object and assign it to a variable.
      // This is only a concept of esm, so no need to care about this in commonjs. A module without
      // module syntax (`ExportsKind::None`) still needs it when `import()` reads its namespace.
      if matches!(ecma_module.exports_kind, ExportsKind::Esm | ExportsKind::None) {
        let meta = &mut self.metas[ecma_module.idx];
        let dynamically_read = (prune_inline_exports
          && matches!(meta.wrap_kind(), WrapKind::Esm)
          && !meta.is_canonical_exports_empty()
          && !uncertain_inline_importees.contains(&idx))
        .then(|| {
          meta.dynamically_read_export_names(self.dynamic_import_exports_usage_map.get(&idx))
        })
        .flatten()
        .filter(|names| {
          // Reading an unused destructured key can still invoke a CommonJS property getter.
          meta.canonical_exports(false).all(|(name, export)| {
            names.contains(name)
              || self
                .symbols
                .get(self.symbols.canonical_ref_for(export.symbol_ref))
                .namespace_alias
                .is_none()
          })
        });
        let mut referenced_symbols = vec![];
        let mut declared_symbols: DeclaredSymbols = smallvec![];
        if !meta.is_canonical_exports_empty() || self.options.generated_code.symbols {
          referenced_symbols.push(self.runtime.resolve_symbol("__exportAll").into());
          referenced_symbols
            .extend(meta.canonical_exports(false).map(|(_, export)| export.symbol_ref.into()));
        }
        if let Some(names) = dynamically_read {
          let referenced_symbols =
            std::iter::once(self.runtime.resolve_symbol("__exportAll").into())
              .chain(meta.canonical_exports(false).filter_map(|(name, export)| {
                names.contains(name).then_some(export.symbol_ref.into())
              }))
              .collect();
          let alias = self.symbols.create_facade_root_symbol_ref(idx, "dynamic_namespace");
          self.symbols.link(alias, ecma_module.namespace_object_ref);
          meta.inlined_dynamic_namespace =
            Some(Box::new(InlinedDynamicNamespace { alias, referenced_symbols }));
        }
        if !meta.star_exports_from_external_modules.is_empty() {
          referenced_symbols.push(self.runtime.resolve_symbol("__reExport").into());
          match self.options.format {
            OutputFormat::Esm => {
              meta.star_exports_from_external_modules.iter().copied().for_each(|rec_idx| {
                let namespace_ref = ecma_module.import_records[rec_idx].namespace_ref;
                referenced_symbols.push(namespace_ref.into());
                declared_symbols.push(TaggedSymbolRef::normal(namespace_ref));
              });
            }
            OutputFormat::Cjs | OutputFormat::Iife | OutputFormat::Umd => {}
          }
        }
        // Create a StmtInfo to represent the statement that declares and constructs the Module Namespace Object.
        // Corresponding AST for this statement will be created by the finalizer.
        declared_symbols.push(TaggedSymbolRef::normal(ecma_module.namespace_object_ref));
        let namespace_stmt_info = StmtInfo {
          declared_symbols,
          referenced_symbols,
          eval_flags: false.into(),
          import_records: Vec::new(),
          #[cfg(debug_assertions)]
          debug_label: None,
          meta: StmtInfoMeta::default(),
          ..Default::default()
        };
        stmt_infos.replace_namespace_stmt_info(namespace_stmt_info);
      }
    }

    if !self.options.is_strict_execution_order_enabled() {
      return;
    }
    for (entry_idx, entries) in &self.entries {
      let Some(entry) = entries.first() else {
        continue;
      };
      let normalized_entry_signature = normalize_preserve_entry_signature(
        &self.overrode_preserve_entry_signature_map,
        self.options,
        *entry_idx,
      );
      let is_dynamic_imported = self.module_table.modules[*entry_idx]
        .as_normal()
        .is_some_and(|module| !module.dynamic_importers.is_empty());
      if matches!(normalized_entry_signature, PreserveEntrySignatures::False)
        && !is_dynamic_imported
      {
        continue;
      }
      let meta = &self.metas[*entry_idx];
      for (name, resolved_export) in meta.referenced_canonical_exports_symbols(
        *entry_idx,
        entry.kind,
        &self.dynamic_import_exports_usage_map,
        true,
      ) {
        record_star_reexport_path(
          *entry_idx,
          name,
          resolved_export.symbol_ref,
          &self.module_table.modules,
          &self.metas,
          &mut self.star_reexport_records_by_imported_symbol,
        );
      }
    }
  }

  /// Modules reachable from the non-dynamic entries, as in the module loader.
  fn reachable_modules(&self) -> IndexBitSet<ModuleIdx> {
    let mut reachable = IndexBitSet::new(self.module_table.modules.len());
    let mut stack = self
      .entries
      .iter()
      .filter(|(_, entries)| entries.iter().any(|entry| !entry.kind.is_dynamic_import()))
      .map(|(&idx, _)| idx)
      .collect::<Vec<_>>();
    while let Some(idx) = stack.pop() {
      if reachable.set_bit(idx) {
        stack.extend(
          self.module_table[idx].import_records().iter().filter_map(|rec| rec.resolved_module),
        );
      }
    }
    reachable
  }

  /// Whether calling `name` on `importee`'s namespace can observe the namespace through `this`.
  /// Only an export that resolves to a function marked `NeverReadsThis` cannot.
  fn called_export_may_read_this(&self, importee: ModuleIdx, name: &str) -> bool {
    if !self.module_table[importee].as_normal().is_some_and(|m| m.exports_kind == ExportsKind::Esm)
    {
      return true;
    }
    !self.metas[importee].resolved_exports.get(name).is_some_and(|export| {
      self
        .symbols
        .canonical_ref_for(export.symbol_ref)
        .flags(&self.symbols)
        .is_some_and(|flags| flags.contains(SymbolRefFlags::NeverReadsThis))
    })
  }
}
