use rolldown_common::{
  ExternalInteropUse, ImportRecordIdx, IndexModules, ModuleIdx, NormalModule, Specifier, SymbolRef,
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::{stages::link_stage::LinkStageOutput, types::linking_metadata::LinkingMetadataVec};

/// Check if a specific import specifier needs the `__toESM` helper.
/// Only namespace imports (`import * as foo`) and default imports (`import foo`)
/// need the `__toESM` helper. Named imports (`import { foo }`) do not need it.
pub fn specifier_needs_interop(specifier: &Specifier) -> bool {
  matches!(specifier, Specifier::Star)
    || matches!(specifier, Specifier::Literal(name) if name.as_str() == "default")
}

/// Check if an import record from a module needs the `__toESM` helper.
/// Only namespace imports (`import * as foo`) and default imports (`import foo`)
/// need the `__toESM` helper. Named imports (`import { foo }`) do not need it.
pub fn import_record_needs_interop(module: &NormalModule, rec_idx: ImportRecordIdx) -> bool {
  module
    .named_imports
    .values()
    .any(|import| import.record_idx == rec_idx && specifier_needs_interop(&import.imported))
}

/// Walks from `symbol_ref` through any named-import re-export chain to the normal module
/// that wrote `import * as ... from <external>` (or `export * as ... from <external>`).
pub fn external_namespace_import_origin(
  modules: &IndexModules,
  metas: &LinkingMetadataVec,
  mut symbol_ref: SymbolRef,
  external_idx: ModuleIdx,
) -> Option<ModuleIdx> {
  let mut visited = SmallVec::<[SymbolRef; 4]>::new();
  while !visited.contains(&symbol_ref) {
    visited.push(symbol_ref);
    let normal = modules[symbol_ref.owner].as_normal()?;
    let named_import = normal.named_imports.get(&symbol_ref)?;
    let target = normal.import_records[named_import.record_idx].resolved_module?;
    if target == external_idx {
      return matches!(named_import.imported, Specifier::Star).then_some(symbol_ref.owner);
    }
    let Specifier::Literal(imported_name) = &named_import.imported else {
      return None;
    };
    symbol_ref = metas[target].resolved_exports.get(imported_name)?.symbol_ref;
  }
  None
}

/// Resolves a live reference `symbol_ref` to `(external_idx, origin_is_node_esm, reads_node_esm)`
/// when it observes an external module as an ES module (default alias or whole namespace).
/// Named-only external reads (`import { x } from 'ext'`) read the raw `require()` binding and
/// return `None`.
///
/// `reader_is_node_esm` is `Some(...)` for references rendered inside a module body (where the
/// finalizer picks between mixed-mode bindings using the rendering module's format) and `None` for
/// entry-chunk exports (where the export renderer follows the import origin's format).
///
/// See internal-docs/runtime-helpers/implementation.md.
pub fn external_ref_interop(
  link_output: &LinkStageOutput,
  symbol_ref: SymbolRef,
  reader_is_node_esm: Option<bool>,
) -> Option<(ModuleIdx, bool, bool)> {
  let alias_holder = link_output.symbol_db.canonical_ref_for(symbol_ref);
  let alias = link_output.symbol_db.get(alias_holder).namespace_alias.as_ref();
  let target_ns = link_output
    .symbol_db
    .canonical_ref_for(alias.map_or(alias_holder, |ns_alias| ns_alias.namespace_ref));
  let external = link_output.module_table[target_ns.owner].as_external()?;
  if target_ns != link_output.symbol_db.canonical_ref_for(external.namespace_ref)
    || !link_output.used_external_symbols.contains(&target_ns)
  {
    return None;
  }
  let origin = match alias {
    Some(ns_alias) if ns_alias.property_name.as_str() == "default" => Some(alias_holder.owner),
    Some(_) => return None,
    None => external_namespace_import_origin(
      &link_output.module_table.modules,
      &link_output.metas,
      symbol_ref,
      target_ns.owner,
    ),
  };
  let origin_is_node_esm = origin
    .and_then(|idx| link_output.module_table[idx].as_normal())
    .is_some_and(NormalModule::should_consider_node_esm_spec_for_static_import);
  let reads_node_esm = reader_is_node_esm.unwrap_or(origin_is_node_esm);
  Some((target_ns.owner, origin_is_node_esm, reads_node_esm))
}

/// Fold one live external interop reference into a chunk's per-external `(modes, reads_node_esm)`.
pub fn record_external_ref_interop(
  map: &mut FxHashMap<ModuleIdx, (ExternalInteropUse, bool)>,
  link_output: &LinkStageOutput,
  symbol_ref: SymbolRef,
  reader_is_node_esm: Option<bool>,
) {
  let Some((ext_idx, origin_is_node_esm, reads_node_esm)) =
    external_ref_interop(link_output, symbol_ref, reader_is_node_esm)
  else {
    return;
  };
  let entry = map.entry(ext_idx).or_default();
  entry.0.node_esm |= origin_is_node_esm;
  entry.0.non_node_esm |= !origin_is_node_esm;
  entry.1 |= reads_node_esm;
}

/// Whether any public export of `entry_idx` requires `__toESM` for an external module.
pub fn entry_has_external_interop(link_output: &LinkStageOutput, entry_idx: ModuleIdx) -> bool {
  link_output
    .entry_export_external_interop
    .get_or_init(|| {
      let mut entries = FxHashSet::default();
      if !link_output.used_external_symbols.has_interop_use() {
        return entries;
      }
      for &entry_idx in link_output.entries.keys() {
        if link_output.metas[entry_idx]
          .referenced_symbols_by_entry_point_chunk
          .iter()
          .any(|&(symbol_ref, _)| external_ref_interop(link_output, symbol_ref, None).is_some())
        {
          entries.insert(entry_idx);
        }
      }
      entries
    })
    .contains(&entry_idx)
}
