use arcstr::ArcStr;
use rolldown_common::{
  Chunk, ComputedMemberWriteKind, IndexModules, MemberExprRef, MemberExprWriteKind, ModuleIdx,
  NormalModule, SymbolOrMemberExprRef, SymbolRef, SymbolRefDb,
};
use rolldown_error::BuildDiagnostic;

use crate::{
  ecmascript::format::utils::is_use_strict_directive,
  stages::link_stage::LinkStageOutput,
  types::linking_metadata::{LinkingMetadata, LinkingMetadataVec},
};

#[derive(Default)]
pub struct ChunkDeferredNamespaceWrites {
  /// Whether any included non-strict-scoped write or `delete` on a deferred namespace needs
  /// chunk-level `"use strict"` so `Proxy` traps returning `false` throw `TypeError`.
  pub needs_strict: bool,
  /// `ASSIGN_TO_IMPORT` diagnostics for non-strict-scoped writes that unconditionally fail on a
  /// module namespace (assignments and static `delete` of known ESM exports), reported only when
  /// chunk-level `"use strict"` cannot be emitted.
  pub diagnostics: Vec<BuildDiagnostic>,
}

enum MemberWriteEffect {
  AlwaysInvalid(BuildDiagnostic),
  NeedsStrictOnly,
}

fn is_deferred_namespace_ref(
  metas: &LinkingMetadataVec,
  symbol_db: &SymbolRefDb,
  module_idx: ModuleIdx,
  sym: SymbolRef,
) -> bool {
  if metas[module_idx].deferred_cjs_namespace_imports.contains_key(&sym) {
    return true;
  }
  let canonical = symbol_db.canonical_ref_for(sym);
  let owner_meta = &metas[canonical.owner];
  owner_meta.deferred_namespace_ref == Some(canonical)
    || owner_meta.deferred_cjs_namespaces.values().any(|ns| ns.symbol_ref == canonical)
}

/// Classifies a non-strict-scoped member write or `delete` on a deferred module namespace object
/// (or on a nested namespace reached through one, or on a deferred namespace reached through an
/// eager namespace).
fn analyze_deferred_namespace_member_write(
  modules: &IndexModules,
  metas: &LinkingMetadataVec,
  symbol_db: &SymbolRefDb,
  module: &NormalModule,
  member: &MemberExprRef,
) -> Option<MemberWriteEffect> {
  enum TargetWrite {
    Static(MemberExprWriteKind),
    Computed(ComputedMemberWriteKind),
  }

  if member.in_strict_scope {
    return None;
  }

  // - Direct static write (`ns.a = 2`, `ns.inner.a = 2`, `delete ns.a`): walk `props[..len - 1]`.
  // - Immediate computed write (`ns.inner[key] = 2`, `delete ns.inner[key]`): walk `props[..len]`.
  // - Deeper write (`ns.obj[key].sub = 2`): neither target is set here.
  let (prefix_len, target_write, target_prop) = if let Some(kind) = member.write_target {
    let prefix_len = member.prop_and_span_list.len().checked_sub(1)?;
    (prefix_len, TargetWrite::Static(kind), &member.prop_and_span_list[prefix_len])
  } else {
    let kind = member.computed_write_target?;
    (
      member.prop_and_span_list.len(),
      TargetWrite::Computed(kind),
      member.prop_and_span_list.last()?,
    )
  };

  let mut saw_deferred = is_deferred_namespace_ref(metas, symbol_db, module.idx, member.object_ref);
  let target_esm_meta: Option<&LinkingMetadata> = if prefix_len == 0 {
    if !saw_deferred {
      return None;
    }
    let canonical = symbol_db.canonical_ref_for(member.object_ref);
    (!metas[module.idx].deferred_cjs_namespace_imports.contains_key(&member.object_ref)
      && metas[canonical.owner].deferred_namespace_ref == Some(canonical))
    .then_some(&metas[canonical.owner])
  } else {
    let mut symbol = symbol_db.canonical_ref_for(member.object_ref);
    let start_module = modules[symbol.owner].as_normal()?;
    let start_meta = &metas[start_module.idx];
    if start_module.namespace_object_ref != symbol
      && start_meta.deferred_namespace_ref != Some(symbol)
    {
      return None;
    }
    let mut owner_idx = start_module.idx;
    let mut esm_meta = Some(start_meta);

    for (idx, prop) in member.prop_and_span_list[..prefix_len].iter().enumerate() {
      let meta = &metas[owner_idx];
      let export = meta.resolved_exports.get(&prop.name)?;
      if export.came_from_commonjs {
        return None;
      }
      symbol = symbol_db.canonical_ref_for(export.symbol_ref);
      let next_module = modules[symbol.owner].as_normal()?;
      let next_meta = &metas[next_module.idx];
      if next_meta.deferred_cjs_namespaces.values().any(|ns| ns.symbol_ref == symbol) {
        if idx + 1 != prefix_len {
          return None;
        }
        saw_deferred = true;
        esm_meta = None;
        break;
      }
      if next_meta.deferred_namespace_ref == Some(symbol) {
        saw_deferred = true;
      } else if next_module.namespace_object_ref != symbol {
        return None;
      }
      owner_idx = next_module.idx;
      esm_meta = Some(next_meta);
    }

    if !saw_deferred {
      return None;
    }
    esm_meta
  };

  // Operations that can succeed without mutating the namespace (computed deletes, short-circuiting
  // computed logical assignments, zero-iteration computed loops, and deletes on dynamic-export
  // namespaces) only request chunk-level `"use strict"` without emitting `ASSIGN_TO_IMPORT`, and
  // static deletes of unexported ESM keys are ignored altogether.
  match target_write {
    TargetWrite::Computed(ComputedMemberWriteKind::MayNoop) => {
      return Some(MemberWriteEffect::NeedsStrictOnly);
    }
    TargetWrite::Static(MemberExprWriteKind::Delete) => {
      let Some(esm_meta) = target_esm_meta else {
        return Some(MemberWriteEffect::NeedsStrictOnly);
      };
      let is_statically_exported = esm_meta
        .resolved_exports
        .get(&target_prop.name)
        .is_some_and(|export| !export.came_from_commonjs)
        && esm_meta.sorted_and_non_ambiguous_resolved_exports.contains_key(&target_prop.name);
      if !is_statically_exported {
        return esm_meta.has_dynamic_exports.then_some(MemberWriteEffect::NeedsStrictOnly);
      }
    }
    TargetWrite::Static(MemberExprWriteKind::Assign)
    | TargetWrite::Computed(ComputedMemberWriteKind::UnconditionalAssign) => {}
  }

  Some(MemberWriteEffect::AlwaysInvalid(BuildDiagnostic::assign_to_import(
    module.id.as_arc_str().clone(),
    module.source.clone(),
    target_prop.span,
    ArcStr::from(target_prop.name.as_str()),
    module.named_imports.get(&member.object_ref).map(|import| import.span_imported),
    Some(ArcStr::from(member.object_ref.name(symbol_db))),
  )))
}

/// Inspects included statements in `chunk` for non-strict-scoped writes or `delete` operations on
/// deferred module namespace objects.
pub fn analyze_chunk_deferred_namespace_writes(
  link_output: &LinkStageOutput,
  chunk: &Chunk,
) -> ChunkDeferredNamespaceWrites {
  let modules = &link_output.module_table.modules;
  let metas = &link_output.metas;
  let symbol_db = &link_output.symbol_db;
  let mut result = ChunkDeferredNamespaceWrites::default();

  for &module_idx in &chunk.modules {
    let Some(module) = modules[module_idx].as_normal() else {
      continue;
    };
    let meta = &metas[module_idx];
    for write in &module.ecma_view.dynamic_import_member_writes {
      if meta.stmt_info_included.has_bit(write.stmt_idx)
        && is_deferred_namespace_ref(metas, symbol_db, module_idx, write.symbol_ref)
      {
        result.needs_strict = true;
        if write.kind == ComputedMemberWriteKind::UnconditionalAssign {
          result.diagnostics.push(BuildDiagnostic::assign_to_import(
            module.id.as_arc_str().clone(),
            module.source.clone(),
            write.span,
            ArcStr::from(write.symbol_ref.name(symbol_db)),
            module.named_imports.get(&write.symbol_ref).map(|import| import.span_imported),
            None,
          ));
        }
      }
    }
    for (stmt_idx, stmt_info) in link_output.stmt_infos[module_idx].iter_enumerated() {
      if !meta.stmt_info_included.has_bit(stmt_idx) {
        continue;
      }
      for reference in &stmt_info.referenced_symbols {
        let SymbolOrMemberExprRef::MemberExpr(member) = reference else {
          continue;
        };
        match analyze_deferred_namespace_member_write(modules, metas, symbol_db, module, member) {
          Some(MemberWriteEffect::AlwaysInvalid(diag)) => {
            result.needs_strict = true;
            result.diagnostics.push(diag);
          }
          Some(MemberWriteEffect::NeedsStrictOnly) => {
            result.needs_strict = true;
          }
          None => {}
        }
      }
    }
  }
  result
}

/// Returns `true` when adding a chunk-level `"use strict"` directive cannot change the strictness
/// of any non-ESM module in `chunk` (e.g. a sloppy CommonJS module whose regular functions rely on
/// `this === globalThis`).
pub fn chunk_can_use_chunk_level_strict(
  modules: &IndexModules,
  runtime_id: ModuleIdx,
  chunk: &Chunk,
) -> bool {
  chunk.modules.iter().all(|&module_idx| {
    if module_idx == runtime_id {
      return true;
    }
    let Some(module) = modules[module_idx].as_normal() else {
      return true;
    };
    module.exports_kind.is_esm()
      || module.ecma_view.directive_range.iter().any(|range| {
        is_use_strict_directive(&module.source[range.start as usize..range.end as usize])
      })
  })
}
