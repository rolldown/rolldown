use std::collections::hash_map::Entry;

use oxc_index::IndexVec;
use oxc_str::CompactStr;
use rolldown_utils::rustc_hash::{FxHashMapExt as _, FxHashSetExt as _};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
  EcmaView, ExportOrigin, ImportKind, ImportRecordIdx, ImportRecordMeta, ImportRecordStateInit,
  ModuleIdx, NormalModule, RawImportRecord, ResolvedId, Specifier, StmtInfos,
  SymbolOrMemberExprRef, SymbolRef,
};

/// State for lazy barrel optimization
#[derive(Debug, Default, Clone)]
pub struct BarrelState {
  pub barrel_infos: FxHashMap<ModuleIdx, Option<LazyBarrelInfo>>,
  pub requested_exports: FxHashMap<ModuleIdx, ImportedExports>,
  // Used for incremental updates to track which barrel modules have had their imports resolved
  pub resolved_barrel_modules: FxHashMap<ModuleIdx, Vec<(ImportRecordIdx, ModuleIdx)>>,
}

/// An import whose static member reads the loader answered with only those members. Before linking,
/// each member has to resolve without the exports that were skipped.
#[derive(Debug, Clone)]
pub struct NamespaceReads {
  pub record_idx: ImportRecordIdx,
  /// The export that may hold a namespace (`z` of `import { z }`), or `None` if the import is
  /// itself a namespace.
  pub binding: Option<CompactStr>,
  pub members: FxHashSet<CompactStr>,
}

impl BarrelState {
  /// Initialize barrel tracking for a module during the module loading phase.
  ///
  /// This method prepares the data structures needed for lazy barrel optimization by:
  /// 1. Building a map of all import records to their required imported exports
  /// 2. Determining which records need to be loaded initially vs deferred
  ///
  /// # Returns
  /// A tuple of two maps:
  /// - `imported_exports_per_record`: Remaining import records after `initial_needed_records`
  ///   consumes (fully or partially) from the original map. Used for tracking records
  ///   that may be loaded later on-demand.
  /// - `initial_needed_records`: Records that must be loaded immediately based on
  ///   the currently requested exports from this module.
  pub fn initialize_barrel_tracking(
    &self,
    module: &NormalModule,
    stmt_infos: &StmtInfos,
    raw_import_records: &IndexVec<ImportRecordIdx, RawImportRecord>,
    barrel_info: &mut Option<BarrelInfo>,
    mut namespace_reads: Option<&mut Vec<NamespaceReads>>,
  ) -> (FxHashMap<ImportRecordIdx, ImportedExports>, FxHashMap<ImportRecordIdx, ImportedExports>)
  {
    let mut member_reads = if namespace_reads.is_some() {
      collect_member_reads(module, stmt_infos, raw_import_records)
    } else {
      FxHashMap::default()
    };
    let mut imported_exports_per_record = FxHashMap::default();
    let mut has_namespace_import = false;
    for named_import in module.named_imports.values() {
      let idx = named_import.record_idx;
      if let Some(reads) = namespace_reads.as_deref_mut()
        && let Some(members) = member_reads.remove(&named_import.imported_as)
      {
        let (binding, request) = match &named_import.imported {
          Specifier::Star => (None, ImportedExports::whole(&members)),
          Specifier::Literal(name) => {
            let request = [(name.clone(), ExportUse::Members(members.clone()))];
            (Some(name.clone()), ImportedExports::named(request))
          }
        };
        reads.push(NamespaceReads { record_idx: idx, binding, members });
        ImportedExports::merge_into(&mut imported_exports_per_record, idx, request);
        continue;
      }
      match &named_import.imported {
        Specifier::Star => {
          let record = &raw_import_records[idx];
          if module.meta.has_eval()
            || record.is_defer_phase()
            || record.meta.contains(ImportRecordMeta::IsReExportOnly)
          {
            imported_exports_per_record.insert(idx, ImportedExports::All);
          } else {
            has_namespace_import = true;
          }
        }
        Specifier::Literal(name) => {
          ImportedExports::request_name(&mut imported_exports_per_record, idx, name, false);
        }
      }
    }

    if has_namespace_import {
      // A re-export exposes the namespace to other modules, even without any local reads.
      for export in module.named_exports.values() {
        if let ExportOrigin::ReExport(import) = module.classify_export(export)
          && import.imported.is_star()
        {
          imported_exports_per_record.insert(import.record_idx, ImportedExports::All);
        }
      }

      for reference in stmt_infos.iter().flat_map(|stmt| &stmt.referenced_symbols) {
        let Some(import) = module.named_imports.get(reference.symbol_ref()) else { continue };
        if !import.imported.is_star() {
          continue;
        }
        // Only the first property selects an export of this barrel. A bare reference,
        // computed key, write or call with the namespace as receiver can observe more.
        if let SymbolOrMemberExprRef::MemberExpr(member) = reference
          && !(member.is_write || (member.is_callee && member.prop_and_span_list.len() == 1))
          && let Some(prop) = member.prop_and_span_list.first()
        {
          ImportedExports::request_name(
            &mut imported_exports_per_record,
            import.record_idx,
            &prop.name,
            true,
          );
        } else {
          imported_exports_per_record.insert(import.record_idx, ImportedExports::All);
        }
      }
    }

    for (rec_idx, rec) in raw_import_records.iter_enumerated() {
      if rec.kind != ImportKind::Import {
        continue;
      }
      if rec.meta.contains(ImportRecordMeta::IsExportStar) {
        imported_exports_per_record.insert(rec_idx, ImportedExports::All);
      } else {
        imported_exports_per_record.entry(rec_idx).or_insert_with(|| ImportedExports::named([]));
      }
    }

    let initial_needed_records = match barrel_info {
      Some(barrel_info) => barrel_info.take_needed_records(
        self.requested_exports.get(&module.idx).unwrap_or(&ImportedExports::All),
        &mut imported_exports_per_record,
      ),
      None => std::mem::take(&mut imported_exports_per_record),
    };

    (imported_exports_per_record, initial_needed_records)
  }
}

/// What exports are needed from a module
#[derive(Debug, Clone)]
pub enum ImportedExports {
  All,
  Partial {
    names: FxHashMap<CompactStr, ExportUse>,
    // A namespace read may need the namespace object if the linker cannot resolve the property.
    namespace: bool,
  },
}

/// How an importer uses a requested export.
#[derive(Debug, Clone)]
pub enum ExportUse {
  Whole,
  /// Only these members are read. If the export is a namespace, the rest can stay unloaded.
  Members(FxHashSet<CompactStr>),
}

impl ExportUse {
  fn merge(&mut self, other: &Self) {
    match (&mut *self, other) {
      (Self::Whole, _) => {}
      (_, Self::Whole) => *self = Self::Whole,
      (Self::Members(lhs), Self::Members(rhs)) => lhs.extend(rhs.iter().cloned()),
    }
  }

  /// The part of `self` that `seen` does not cover yet.
  fn subtract(self, seen: &Self) -> Option<Self> {
    match (self, seen) {
      (_, Self::Whole) => None,
      (Self::Whole, Self::Members(_)) => Some(Self::Whole),
      (Self::Members(mut members), Self::Members(seen)) => {
        members.retain(|member| !seen.contains(member));
        (!members.is_empty()).then_some(Self::Members(members))
      }
    }
  }
}

/// The imports of `module` that are only read through static members, with those members.
///
/// A direct call is not such a read, because it passes the namespace to the member as `this`.
fn collect_member_reads(
  module: &NormalModule,
  stmt_infos: &StmtInfos,
  raw_import_records: &IndexVec<ImportRecordIdx, RawImportRecord>,
) -> FxHashMap<SymbolRef, FxHashSet<CompactStr>> {
  let mut reads = FxHashMap::default();
  if module.meta.has_eval() || module.named_imports.is_empty() {
    return reads;
  }
  // A re-export exposes the whole binding to other modules.
  let mut escaped = module
    .named_exports
    .values()
    .filter_map(|export| match module.classify_export(export) {
      ExportOrigin::ReExport(import) => Some(import.imported_as),
      ExportOrigin::Own => None,
    })
    .collect::<FxHashSet<_>>();
  for reference in stmt_infos.iter().flat_map(|stmt| &stmt.referenced_symbols) {
    let symbol = *reference.symbol_ref();
    let Some(import) = module.named_imports.get(&symbol) else { continue };
    if escaped.contains(&symbol) {
      continue;
    }
    if let SymbolOrMemberExprRef::MemberExpr(member) = reference
      && !(member.is_write || (member.is_callee && member.prop_and_span_list.len() == 1))
      && let Some(prop) = member.prop_and_span_list.first()
      && !raw_import_records[import.record_idx].is_defer_phase()
    {
      reads.entry(symbol).or_insert_with(FxHashSet::default).insert(prop.name.clone());
    } else {
      escaped.insert(symbol);
      reads.remove(&symbol);
    }
  }
  reads
}

impl ImportedExports {
  pub fn named(names: impl IntoIterator<Item = (CompactStr, ExportUse)>) -> Self {
    Self::Partial { names: names.into_iter().collect(), namespace: false }
  }

  fn whole<'a>(names: impl IntoIterator<Item = &'a CompactStr>) -> Self {
    Self::named(names.into_iter().map(|name| (name.clone(), ExportUse::Whole)))
  }

  fn merge_into(records: &mut FxHashMap<ImportRecordIdx, Self>, idx: ImportRecordIdx, other: Self) {
    match records.entry(idx) {
      Entry::Occupied(mut occ) => occ.get_mut().merge(&other),
      Entry::Vacant(vac) => {
        vac.insert(other);
      }
    }
  }

  fn request_name(
    records: &mut FxHashMap<ImportRecordIdx, Self>,
    idx: ImportRecordIdx,
    name: &CompactStr,
    through_namespace: bool,
  ) {
    if let Self::Partial { names, namespace } =
      records.entry(idx).or_insert_with(|| Self::named([]))
    {
      names.insert(name.clone(), ExportUse::Whole);
      *namespace |= through_namespace;
    }
  }

  pub fn merge(&mut self, other: &Self) {
    match (&mut *self, other) {
      (Self::All, _) => {}
      (_, Self::All) => *self = Self::All,
      (
        Self::Partial { names, namespace },
        Self::Partial { names: other_names, namespace: other_ns },
      ) => {
        for (name, other) in other_names {
          match names.entry(name.clone()) {
            Entry::Occupied(mut occ) => occ.get_mut().merge(other),
            Entry::Vacant(vac) => {
              vac.insert(other.clone());
            }
          }
        }
        *namespace |= other_ns;
      }
    }
  }

  pub fn subtract_and_merge_into(self, other: &mut Self) -> Option<Self> {
    match (self, other) {
      (_, Self::All) => None,
      (Self::All, other @ Self::Partial { .. }) => {
        *other = Self::All;
        Some(Self::All)
      }
      (Self::Partial { names, namespace }, other @ Self::Partial { .. }) => {
        let Self::Partial { names: seen, namespace: seen_ns } = &*other else { unreachable!() };
        let names: FxHashMap<_, _> = names
          .into_iter()
          .filter_map(|(name, usage)| match seen.get(&name) {
            Some(seen) => usage.subtract(seen).map(|usage| (name, usage)),
            None => Some((name, usage)),
          })
          .collect();
        // A later namespace read of an already requested name can still require a fallback.
        if names.is_empty() && (!namespace || *seen_ns) {
          return None;
        }
        let added = Self::Partial { names, namespace };
        other.merge(&added);
        Some(added)
      }
    }
  }
}

#[derive(Debug, Clone)]
pub struct ExportSource {
  imported: Specifier,
  record_idx: ImportRecordIdx,
  /// `true` for `export { a } from './x'` (dedicated re-export record).
  /// `false` for `import { a } from './x'; export { a }` (shared import record).
  is_direct_reexport: bool,
}

#[derive(Debug, Default, Clone)]
pub struct BarrelInfo {
  /// `export const a = 1`
  pub local: Vec<CompactStr>,
  /// `export * from './x'`
  pub star: Vec<ImportRecordIdx>,
  /// `export { a } from './x'` or `export * as ns from './x'`
  pub named: FxHashMap<CompactStr, ExportSource>,
}

impl BarrelInfo {
  /// Determine which import records need to be loaded based on requested exports.
  ///
  /// This method consumes entries from `imported_exports_per_record` and returns
  /// the records that must be loaded to satisfy `imports`.
  ///
  /// # Behavior
  /// - If `imports` is `All`: returns all records (takes entire `imported_exports_per_record`)
  /// - Namespace reads on barrels with star re-exports also require all records.
  /// - If `imports` is otherwise `Partial` with names:
  ///   - Named exports are resolved to their source records
  ///   - Missing names are searched in star re-exports
  ///   - If any local (own) export is used, all non-re-export import records must be loaded
  ///     (since the barrel module itself needs to execute)
  ///
  /// # Side effects
  /// - Consumes matched entries from `imported_exports_per_record`
  /// - Removes matched entries from `self.named`
  /// - Clears `self.local` if a local export is used
  pub fn take_needed_records(
    &mut self,
    imports: &ImportedExports,
    imported_exports_per_record: &mut FxHashMap<ImportRecordIdx, ImportedExports>,
  ) -> FxHashMap<ImportRecordIdx, ImportedExports> {
    match imports {
      ImportedExports::All => std::mem::take(imported_exports_per_record),
      // A star can lead to external or CommonJS exports through any number of barrels.
      // The linker may keep the whole namespace for a property it can only resolve at runtime.
      ImportedExports::Partial { namespace: true, .. } if !self.star.is_empty() => {
        std::mem::take(imported_exports_per_record)
      }
      ImportedExports::Partial { names, .. } if names.is_empty() => FxHashMap::default(),
      ImportedExports::Partial { names, .. } => {
        let has_local_export = self.local.iter().any(|name| names.contains_key(name));
        let mut needs_records = FxHashMap::with_capacity(names.len());
        let mut missing_names = FxHashMap::default();
        for (name, usage) in names {
          if let ExportUse::Members(members) = usage
            && let Some(export_source) = self.named.get(name)
          {
            // Keep the export and its record, so that a later request can still load the rest.
            let request = match &export_source.imported {
              Specifier::Star => ImportedExports::whole(members),
              Specifier::Literal(imported) => {
                ImportedExports::named([(imported.clone(), usage.clone())])
              }
            };
            ImportedExports::merge_into(&mut needs_records, export_source.record_idx, request);
          } else if let Some(export_source) = self.named.remove(name) {
            match export_source.imported {
              // `export * as ns from './x'` - request All from source
              Specifier::Star => {
                needs_records.insert(export_source.record_idx, ImportedExports::All);
                imported_exports_per_record.remove(&export_source.record_idx);
              }
              // `export { c as d } from './x'` - use imported_name "c", not export name "d"
              Specifier::Literal(ref imported_name) => {
                match imported_exports_per_record.entry(export_source.record_idx) {
                  Entry::Occupied(mut occ) => {
                    let ImportedExports::Partial { names: set, .. } = occ.get_mut() else {
                      unreachable!(
                        "If specifier is Literal, the imported specifiers must be Partial"
                      );
                    };
                    if set.len() <= 1 {
                      occ.remove();
                    } else {
                      set.remove(imported_name);
                    }
                  }
                  Entry::Vacant(_) => {}
                }
                match needs_records.entry(export_source.record_idx) {
                  Entry::Occupied(mut occ) => {
                    let ImportedExports::Partial { names: set, .. } = occ.get_mut() else {
                      unreachable!(
                        "If specifier is Literal, the imported specifiers must be Partial"
                      );
                    };
                    set.insert(imported_name.clone(), ExportUse::Whole);
                  }
                  Entry::Vacant(vac) => {
                    vac.insert(ImportedExports::named([(imported_name.clone(), ExportUse::Whole)]));
                  }
                }
              }
            }
          } else {
            missing_names.insert(name.clone(), usage.clone());
          }
        }
        if !missing_names.is_empty() {
          let missing = ImportedExports::named(missing_names);
          for rec_idx in &self.star {
            match needs_records.entry(*rec_idx) {
              Entry::Occupied(mut occ) => occ.get_mut().merge(&missing),
              Entry::Vacant(vac) => {
                vac.insert(missing.clone());
              }
            }
          }
        }
        if has_local_export {
          let mut reexports = FxHashSet::with_capacity(self.named.len() + self.star.len());
          reexports
            .extend(self.named.values().filter(|v| v.is_direct_reexport).map(|v| v.record_idx));
          reexports.extend(self.star.iter().copied());
          imported_exports_per_record.retain(|rec_idx, rec| match needs_records.entry(*rec_idx) {
            Entry::Occupied(mut occ) => {
              if reexports.contains(rec_idx) {
                true
              } else {
                occ.get_mut().merge(rec);
                false
              }
            }
            Entry::Vacant(vac) => {
              if reexports.contains(rec_idx) {
                vac.insert(ImportedExports::named([]));
                true
              } else {
                vac.insert(rec.clone());
                false
              }
            }
          });
          self.local.clear();
        }
        needs_records
      }
    }
  }

  pub fn into_barrel_module_state(
    self,
    tracked_records: FxHashMap<ImportRecordIdx, (ImportRecordStateInit, ResolvedId)>,
    remaining_imported_specifiers: FxHashMap<ImportRecordIdx, ImportedExports>,
  ) -> LazyBarrelInfo {
    assert!(
      tracked_records.len() == remaining_imported_specifiers.len(),
      "Tracked records and remaining specifiers must have the same length"
    );
    LazyBarrelInfo { info: self, tracked_records, remaining_imported_specifiers }
  }
}

#[derive(Debug, Clone)]
pub struct LazyBarrelInfo {
  pub info: BarrelInfo,
  pub remaining_imported_specifiers: FxHashMap<ImportRecordIdx, ImportedExports>,
  pub tracked_records: FxHashMap<ImportRecordIdx, (ImportRecordStateInit, ResolvedId)>,
}

/// Try to extract BarrelInfo from EcmaView for lazy barrel optimization
pub fn try_extract_lazy_barrel_info(
  ecma_view: &EcmaView,
  raw_import_records: &IndexVec<ImportRecordIdx, RawImportRecord>,
) -> Option<BarrelInfo> {
  if !ecma_view.can_defer_body() || raw_import_records.is_empty() {
    return None;
  }

  let mut barrel_info = BarrelInfo::default();

  // Find star exports from import records
  for (rec_idx, record) in raw_import_records.iter_enumerated() {
    if record.meta.contains(ImportRecordMeta::IsExportStar) {
      barrel_info.star.push(rec_idx);
    }
  }

  // Categorize exports into named re-exports and local (own) exports
  // - Re-exports: `export * as ns from './x'` or `export { c as d } from './x'`
  // - Local exports: `export const a = 1` or `export function foo() {}`
  //
  // This classification is shared with tree shaking's body-demand gating
  // (`ExportOrigin`); the loader's `local` case and the shaker's body-demand keys
  // must agree, or a retained statement could reference a never-loaded record.
  for (export_name, local_export) in &ecma_view.named_exports {
    match ecma_view.classify_export(local_export) {
      ExportOrigin::ReExport(named_import) => {
        let is_direct_reexport = raw_import_records[named_import.record_idx]
          .meta
          .contains(ImportRecordMeta::IsReExportOnly);
        barrel_info.named.insert(
          export_name.clone(),
          ExportSource {
            record_idx: named_import.record_idx,
            imported: named_import.imported.clone(),
            is_direct_reexport,
          },
        );
      }
      ExportOrigin::Own => {
        barrel_info.local.push(export_name.clone());
      }
    }
  }

  if barrel_info.star.is_empty() && barrel_info.named.is_empty() && barrel_info.local.is_empty() {
    None
  } else {
    Some(barrel_info)
  }
}
