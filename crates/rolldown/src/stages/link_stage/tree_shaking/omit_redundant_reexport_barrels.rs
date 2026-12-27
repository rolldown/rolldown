use oxc::ast::{Comment, ast::Statement};
use rolldown_common::{
  EcmaViewMeta, EntryPointKind, ImportKind, ImportRecordIdx, ImportRecordMeta, Module, ModuleIdx,
  StmtInfos, SymbolOrMemberExprRef, SymbolRef, WrapKind, side_effects::DeterminedSideEffects,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{stages::link_stage::LinkStage, utils::synchronous_cycle_modules};

impl LinkStage<'_> {
  /// Un-include pure re-export barrels whose sole side-effectful dependency is already loaded
  /// at the barrel's position by every included importer (issue #12400).
  ///
  /// Without this pass, `determine_side_effects` propagates the dependency's side-effect bit onto
  /// the barrel, so `include_statements` marks the codeless barrel `is_included: true`. When
  /// entries reach the dependency both directly and through the barrel, the barrel receives a
  /// distinct reachability bitset and emits a spurious chunk containing only `import "./impl.js"`
  /// (or an `init_barrel` wrapper that only calls `init_impl` under `strictExecutionOrder`).
  pub(in crate::stages::link_stage) fn omit_redundant_reexport_barrels(&mut self) {
    if self.options.treeshake.is_none()
      || self.options.preserve_modules
      || self.options.is_dev_mode_enabled()
    {
      return;
    }

    let mut structural_candidates = FxHashSet::default();
    for module_idx in self.module_table.modules.indices() {
      if self.is_pure_reexport_barrel_candidate(module_idx) {
        structural_candidates.insert(module_idx);
      }
    }
    if structural_candidates.is_empty() {
      return;
    }

    // A cyclic barrel acts as a visited-set barrier during ESM evaluation, so removing it can
    // reorder sibling dependencies within the cycle.
    let cyclic_modules = synchronous_cycle_modules(&self.module_table.modules, |_, _| true);
    structural_candidates.retain(|idx| !cyclic_modules.contains(idx));
    if structural_candidates.is_empty() {
      return;
    }

    let mut effective_se_deps: FxHashMap<ModuleIdx, Option<Vec<ModuleIdx>>> = FxHashMap::default();
    let mut candidate_targets: FxHashMap<ModuleIdx, ModuleIdx> = FxHashMap::default();
    for &idx in &structural_candidates {
      let Some(deps) =
        self.resolve_barrel_side_effect_deps(idx, &structural_candidates, &mut effective_se_deps)
      else {
        continue;
      };
      // Restrict to barrels with a single effective side-effectful dependency so dropping the
      // barrel can never reorder multiple side-effectful dependencies across importer specifiers.
      if let [target] = deps.as_slice() {
        candidate_targets.insert(idx, *target);
      }
    }
    if candidate_targets.is_empty() {
      return;
    }

    // Greatest fixed point: keep a candidate omitted only while every included importer is either
    // also omitted (a barrel chain) or already loads the sole side-effectful target at its first
    // static import of the barrel.
    let mut omitted: FxHashSet<ModuleIdx> = candidate_targets.keys().copied().collect();
    loop {
      let mut removed = Vec::new();
      for &barrel_idx in &omitted {
        let target = candidate_targets[&barrel_idx];
        let Module::Normal(barrel) = &self.module_table[barrel_idx] else { continue };
        let all_importers_covered = barrel.importers_idx.iter().all(|&importer_idx| {
          !self.metas[importer_idx].is_included
            || omitted.contains(&importer_idx)
            || self.importer_covers_barrel_target(importer_idx, barrel_idx, target)
        });
        if !all_importers_covered {
          removed.push(barrel_idx);
        }
      }
      if removed.is_empty() {
        break;
      }
      for idx in removed {
        omitted.remove(&idx);
      }
      if omitted.is_empty() {
        return;
      }
    }

    for barrel_idx in omitted {
      let meta = &mut self.metas[barrel_idx];
      meta.is_included = false;
      meta.stmt_info_included = rolldown_utils::IndexBitSet::new(self.stmt_infos[barrel_idx].len());
    }
  }

  fn is_pure_reexport_barrel_candidate(&mut self, idx: ModuleIdx) -> bool {
    let Module::Normal(module) = &self.module_table[idx] else {
      return false;
    };
    let meta = &self.metas[idx];
    if !meta.is_included
      || idx == self.runtime.id()
      || self.entries.contains_key(&idx)
      || self.user_defined_entry_modules.contains(&idx)
      || !module.exports_kind.is_esm()
      || !meta.wrap_kind().is_none()
      || meta.has_dynamic_exports
      || !meta.shimmed_missing_exports.is_empty()
      || !meta.module_namespace_included_reason.is_empty()
      || !meta.depended_runtime_helper.is_empty()
      || meta.has_side_effectful_runtime_dep
      || meta.wrapped_by_import_defer
      || meta.deferred_namespace_stmt_info.is_some()
      || meta.stmt_info_included.has_bit(StmtInfos::NAMESPACE_STMT_IDX)
      || matches!(module.side_effects, DeterminedSideEffects::NoTreeshake)
      || module.importers_idx.is_empty()
      || module.import_records.is_empty()
    {
      return false;
    }

    if meta
      .canonical_exports(false)
      .any(|(_, export)| self.symbols.canonical_ref_for(export.symbol_ref).owner == idx)
    {
      return false;
    }

    let Some(ast) = self.ast_table[idx].as_mut() else {
      return false;
    };
    let program = ast.program();
    if !program.directives.is_empty()
      || program.comments.iter().any(Comment::is_legal)
      || !is_pure_reexport_body(&program.body)
    {
      return false;
    }

    module.import_records.iter().all(|rec| {
      if rec.kind != ImportKind::Import || rec.is_defer_phase() || rec.is_source_phase() {
        return false;
      }
      let Some(importee_idx) = rec.resolved_module else {
        return false;
      };
      match &self.module_table[importee_idx] {
        Module::External(ext) => !ext.side_effects.has_side_effects(),
        Module::Normal(importee) => {
          importee.exports_kind.is_esm()
            && self.metas[importee_idx].wrap_kind().is_none()
            && !self.metas[importee_idx].has_dynamic_exports
        }
      }
    })
  }

  fn resolve_barrel_side_effect_deps(
    &self,
    idx: ModuleIdx,
    candidates: &FxHashSet<ModuleIdx>,
    cache: &mut FxHashMap<ModuleIdx, Option<Vec<ModuleIdx>>>,
  ) -> Option<Vec<ModuleIdx>> {
    if let Some(cached) = cache.get(&idx) {
      return cached.clone();
    }
    let Module::Normal(module) = &self.module_table[idx] else {
      cache.insert(idx, None);
      return None;
    };
    let mut deps = Vec::new();
    for rec in &module.import_records {
      let Some(importee_idx) = rec.resolved_module else {
        cache.insert(idx, None);
        return None;
      };
      let Module::Normal(importee) = &self.module_table[importee_idx] else {
        continue;
      };
      let order_relevant = importee.side_effects.has_side_effects()
        || (self.metas[importee_idx].is_included
          && importee.meta.contains(EcmaViewMeta::ExecutionOrderSensitive));
      if !order_relevant {
        continue;
      }
      if candidates.contains(&importee_idx) {
        let Some(nested) = self.resolve_barrel_side_effect_deps(importee_idx, candidates, cache)
        else {
          cache.insert(idx, None);
          return None;
        };
        for dep in nested {
          if !deps.contains(&dep) {
            deps.push(dep);
          }
        }
      } else if !deps.contains(&importee_idx) {
        deps.push(importee_idx);
      }
    }
    cache.insert(idx, Some(deps.clone()));
    Some(deps)
  }

  fn importer_covers_barrel_target(
    &self,
    importer_idx: ModuleIdx,
    barrel_idx: ModuleIdx,
    target: ModuleIdx,
  ) -> bool {
    let Module::Normal(importer) = &self.module_table[importer_idx] else {
      return false;
    };
    let mut first_barrel_rec: Option<ImportRecordIdx> = None;
    let mut has_earlier_direct_target = false;
    for (rec_idx, rec) in importer.import_records.iter_enumerated() {
      if rec.resolved_module == Some(barrel_idx) {
        if rec.kind != ImportKind::Import || rec.is_defer_phase() || rec.is_source_phase() {
          return false;
        }
        first_barrel_rec.get_or_insert(rec_idx);
      } else if first_barrel_rec.is_none()
        && rec.resolved_module == Some(target)
        && rec.kind == ImportKind::Import
        && !rec.is_defer_phase()
        && !rec.is_source_phase()
      {
        has_earlier_direct_target = true;
      }
    }
    let Some(first_rec_idx) = first_barrel_rec else {
      return true;
    };
    if has_earlier_direct_target {
      return true;
    }

    let meta = &self.metas[importer_idx];
    let is_live_ref = |reader_ref: SymbolRef, canonical_ref: SymbolRef| {
      self.used_symbol_refs_builder.contains(&canonical_ref)
        || self.kept_inlined_constant_reads.contains(&reader_ref)
        || self.kept_inlined_constant_reads.contains(&canonical_ref)
    };

    // 1. A binding imported on `first_rec_idx` is read by an included body statement of `importer`
    //    (including a static `ns.prop` member read) and canonically belongs to `target`.
    let mut target_local_refs: FxHashSet<SymbolRef> = FxHashSet::default();
    let mut star_local_refs: FxHashSet<SymbolRef> = FxHashSet::default();
    for (&local_ref, named_import) in &importer.named_imports {
      if named_import.record_idx != first_rec_idx {
        continue;
      }
      if named_import.imported.is_star() {
        star_local_refs.insert(local_ref);
      } else {
        let canonical_ref =
          self.symbols.canonical_ref_resolving_namespace(named_import.imported_as);
        if canonical_ref.owner == target && is_live_ref(local_ref, canonical_ref) {
          target_local_refs.insert(local_ref);
        }
      }
    }

    if !target_local_refs.is_empty() || !star_local_refs.is_empty() {
      for (stmt_idx, stmt_info) in
        self.stmt_infos[importer_idx].iter_enumerated_without_namespace_stmt()
      {
        if !meta.stmt_info_included.has_bit(stmt_idx) {
          continue;
        }
        for reference in &stmt_info.referenced_symbols {
          match reference {
            SymbolOrMemberExprRef::Symbol(sym) => {
              if target_local_refs.contains(sym) {
                return true;
              }
            }
            SymbolOrMemberExprRef::MemberExpr(member_expr) => {
              if target_local_refs.contains(&member_expr.object_ref) {
                return true;
              }
              if star_local_refs.contains(&member_expr.object_ref)
                && let Some(resolved) =
                  member_expr.represent_symbol_ref(&meta.resolved_member_expr_refs)
              {
                let canonical_ref = self.symbols.canonical_ref_resolving_namespace(resolved);
                if canonical_ref.owner == target && is_live_ref(resolved, canonical_ref) {
                  return true;
                }
              }
            }
          }
        }
      }
    }

    // 2. An ESM entry re-exporting a live binding owned by `target` on `first_rec_idx` (either
    //    `export { x } from './barrel'` or `export * from './barrel'`).
    if self.entries.contains_key(&importer_idx) && !matches!(meta.wrap_kind(), WrapKind::Cjs) {
      let entry_kind = if self.user_defined_entry_modules.contains(&importer_idx) {
        EntryPointKind::UserDefined
      } else {
        EntryPointKind::DynamicImport
      };
      let is_star_record =
        importer.import_records[first_rec_idx].meta.contains(ImportRecordMeta::IsExportStar);
      for (export_name, resolved_export) in meta.referenced_canonical_exports_symbols(
        importer_idx,
        entry_kind,
        &self.dynamic_import_exports_usage_map,
        false,
      ) {
        if resolved_export.came_from_commonjs {
          continue;
        }
        let canonical_ref =
          self.symbols.canonical_ref_resolving_namespace(resolved_export.symbol_ref);
        if canonical_ref.owner != target || !self.used_symbol_refs_builder.contains(&canonical_ref)
        {
          continue;
        }
        let from_first_record = importer
          .named_exports
          .get(export_name)
          .is_some_and(|local_export| target_local_refs.contains(&local_export.referenced))
          || (is_star_record
            && meta.star_export_record_by_name.get(export_name) == Some(&first_rec_idx));
        if from_first_record {
          return true;
        }
      }
    }

    false
  }
}

fn is_pure_reexport_body(body: &[Statement<'_>]) -> bool {
  !body.is_empty()
    && body.iter().all(|stmt| {
      matches!(
        stmt,
        Statement::ExportAllDeclaration(_)
          | Statement::ExportFromDeclaration(_)
          | Statement::ImportDeclaration(_)
          | Statement::ExportNamedDeclaration(_)
      )
    })
}
