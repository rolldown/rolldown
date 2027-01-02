//! Checks the namespace reads that lazy barrel answered with only the members they name.

use oxc_str::CompactStr;
use rolldown_common::{
  BarrelState, ExportOrigin, ExportUse, ExportsKind, ImportRecordMeta, ImportedExports, Module,
  ModuleIdx, NamespaceReads, NormalModule, Specifier, SymbolRef,
};
use rustc_hash::FxHashSet;

use super::module_loader::IntermediateNormalModules;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Export {
  Namespace(ModuleIdx),
  Own(SymbolRef),
}

enum Lookup {
  Found(Export),
  Missing,
  /// The export can depend on something that is only known at run time.
  Unknown,
}

/// Returns what else to load for the reads that do not resolve statically. The linker may keep the
/// namespace object for such a read, and that object needs every export.
///
/// Call this when no module task is running, and again after the returned requests are loaded: they
/// can load a star re-export that makes another read depend on run time. `reads` keeps the reads
/// that this can still happen to.
pub fn unresolved_namespace_requests(
  reads: &mut Vec<(ModuleIdx, NamespaceReads)>,
  modules: &mut IntermediateNormalModules,
  barrels: &BarrelState,
) -> Vec<(ModuleIdx, ImportedExports)> {
  let has_deferred_records = |idx: ModuleIdx| {
    barrels
      .barrel_infos
      .get(&idx)
      .is_some_and(|info| info.as_ref().is_some_and(|info| !info.tracked_records.is_empty()))
  };
  let mut requests = vec![];
  reads.retain(|(importer, reads)| {
    let Some(importer) = normal_module(modules, *importer) else { return false };
    let Some(importee) = importer.import_records[reads.record_idx].resolved_module else {
      return true;
    };
    if !has_deferred_records(importee) {
      return false;
    }
    let namespace = match &reads.binding {
      None => importee,
      Some(binding) => match lookup(modules, importee, binding, &mut FxHashSet::default()) {
        Lookup::Found(Export::Namespace(idx)) => idx,
        Lookup::Found(Export::Own(_)) => return true,
        Lookup::Missing | Lookup::Unknown => {
          let whole = [(binding.clone(), ExportUse::Whole)];
          requests.push((importee, ImportedExports::named(whole)));
          return false;
        }
      },
    };
    if !has_deferred_records(namespace) {
      return false;
    }
    let is_static = !has_runtime_star(modules, namespace, &mut FxHashSet::default())
      && reads.members.iter().all(|member| is_static_member(modules, namespace, member));
    if !is_static {
      requests.push((namespace, ImportedExports::All));
    }
    is_static
  });
  requests
}

/// Whether a star re-export adds exports at run time. The linker then keeps the namespace object,
/// even if every member that is read resolves statically. It does not see a star that is still
/// deferred.
fn has_runtime_star(
  modules: &mut IntermediateNormalModules,
  idx: ModuleIdx,
  visited: &mut FxHashSet<ModuleIdx>,
) -> bool {
  if !visited.insert(idx) {
    return false;
  }
  let Some(module) = normal_module(modules, idx) else { return true };
  if !matches!(module.exports_kind, ExportsKind::Esm) {
    return true;
  }
  let stars = star_targets(module);
  stars.into_iter().flatten().any(|star| has_runtime_star(modules, star, visited))
}

/// The modules of the `export * from` records, with `None` for a deferred record.
fn star_targets(module: &NormalModule) -> Vec<Option<ModuleIdx>> {
  module
    .import_records
    .iter()
    .filter(|record| record.meta.contains(ImportRecordMeta::IsExportStar))
    .map(|record| record.resolved_module)
    .collect()
}

fn is_static_member(
  modules: &mut IntermediateNormalModules,
  namespace: ModuleIdx,
  member: &CompactStr,
) -> bool {
  match lookup(modules, namespace, member, &mut FxHashSet::default()) {
    Lookup::Found(_) => true,
    // Without a star, the module's own export list proves that the member does not exist.
    Lookup::Missing => {
      normal_module(modules, namespace).is_some_and(|module| !module.has_star_export())
    }
    Lookup::Unknown => false,
  }
}

fn normal_module(modules: &mut IntermediateNormalModules, idx: ModuleIdx) -> Option<&NormalModule> {
  modules.modules.get_mut(idx).as_ref().and_then(Module::as_normal)
}

/// Resolves an export through re-exports, like the linker does, but gives up where the result
/// depends on an external, CommonJS or unloaded module.
fn lookup(
  modules: &mut IntermediateNormalModules,
  idx: ModuleIdx,
  name: &CompactStr,
  visited: &mut FxHashSet<(ModuleIdx, CompactStr)>,
) -> Lookup {
  if !visited.insert((idx, name.clone())) {
    return Lookup::Missing;
  }
  let Some(module) = normal_module(modules, idx) else { return Lookup::Unknown };
  if !matches!(module.exports_kind, ExportsKind::Esm)
    || module.meta.has_eval()
    || module.meta.has_lazy_export()
  {
    return Lookup::Unknown;
  }

  if let Some(export) = module.named_exports.get(name) {
    let ExportOrigin::ReExport(import) = module.classify_export(export) else {
      return Lookup::Found(Export::Own(export.referenced));
    };
    let record = &module.import_records[import.record_idx];
    if record.is_defer_phase() {
      return Lookup::Unknown;
    }
    let Some(target) = record.resolved_module else { return Lookup::Unknown };
    return match import.imported.clone() {
      Specifier::Star => Lookup::Found(Export::Namespace(target)),
      Specifier::Literal(imported) => lookup(modules, target, &imported, visited),
    };
  }
  if name == "default" {
    return Lookup::Missing;
  }

  let stars = star_targets(module);
  let mut found = None;
  for star in stars {
    let Some(star) = star else { return Lookup::Unknown };
    match lookup(modules, star, name, visited) {
      Lookup::Missing => {}
      Lookup::Found(export) if found.is_none_or(|found| found == export) => found = Some(export),
      // The name is ambiguous if two stars export different bindings for it.
      Lookup::Found(_) | Lookup::Unknown => return Lookup::Unknown,
    }
  }
  found.map_or(Lookup::Missing, Lookup::Found)
}
