use rolldown_common::{
  ImportKind, ImportRecordMeta, Module, ModuleIdx, ModuleType, OutputFormat, RuntimeHelper,
  StmtInfos, SymbolRef, dynamic_import_usage::DynamicImportExportsUsage,
};
use rolldown_utils::{
  index_vec_ext::IndexVecRefExt, indexmap::FxIndexSet, rayon::ParallelIterator,
};
use rustc_hash::FxHashSet;

use crate::{
  types::linking_metadata::unused_dynamic_entry_export_needs_eval,
  utils::external_import_interop::{import_record_needs_interop, specifier_needs_interop},
};

use super::LinkStage;

impl LinkStage<'_> {
  /// Sets `has_lazy_namespace_load` on each external module that a module of a deferred closure
  /// loads lazily in CommonJS output: an included import of the external that needs
  /// `__toESMCached` (`lazy_external_import_stmt`). The flag needs the result of tree shaking,
  /// because only an included import statement loads the external.
  ///
  /// A deferred import of an external (`import defer * as ns from 'ext'`, `import.defer('ext')`)
  /// also loads it with `__toESMCached`, but it does not set the flag. Native code cannot get the
  /// module namespace object through a deferred namespace object, so the eager bindings of the
  /// external do not have to give the same object.
  #[tracing::instrument(level = "debug", skip_all)]
  pub(super) fn mark_lazy_namespace_externals(&mut self) {
    if !self.options.experimental.is_import_defer_enabled()
      || !matches!(self.options.format, OutputFormat::Cjs)
    {
      return;
    }
    let mut externals = vec![];
    for (module_idx, meta) in self.metas.iter_enumerated() {
      if !meta.is_included || !meta.wrapped_by_import_defer {
        continue;
      }
      let Module::Normal(module) = &self.module_table[module_idx] else { continue };
      for (stmt_idx, stmt_info) in self.stmt_infos[module_idx].iter_enumerated() {
        if !meta.stmt_info_included.has_bit(stmt_idx) {
          continue;
        }
        for &rec_idx in &stmt_info.import_records {
          let rec = &module.import_records[rec_idx];
          let Some(importee_idx) = rec.resolved_module else { continue };
          if rec.kind == ImportKind::Import
            && !rec.is_defer_phase()
            && !rec.meta.contains(ImportRecordMeta::IsExportStar)
            && self.module_table[importee_idx].is_external()
            && import_record_needs_interop(module, rec_idx)
          {
            externals.push(importee_idx);
          }
        }
      }
    }
    for external_idx in externals {
      self.metas[external_idx].has_lazy_namespace_load = true;
    }
  }

  #[tracing::instrument(level = "debug", skip_all)]
  #[expect(clippy::too_many_lines)]
  pub(super) fn patch_module_dependencies(&mut self) {
    // Externals with an observer that inclusion could not attribute to a module that will get a
    // chunk. Chunks do not exist yet, so `is_included` stands in for "will have a chunk"; for such
    // an external, rendering falls back to wrapping every chunk emitting it, so every referencing
    // module must demand the helper. Resolved once up front: the answer only depends on the
    // external, and checking it inside the per-reference closure below would rescan a popular
    // external's whole observer set for every module referencing it, making this pass quadratic.
    let unattributable_externals: FxHashSet<SymbolRef> = self
      .used_external_symbols
      .iter_interop_uses()
      .filter(|(_, observers)| observers.keys().any(|observer| !self.metas[*observer].is_included))
      .map(|(namespace_ref, _)| *namespace_ref)
      .collect();
    // See `mark_lazy_namespace_externals`. A chunk renders its binding of such an external with
    // `__toESMCached` (`render_cjs_chunk_imports`), so each module that makes the chunk render
    // that binding with `__toESM` asks for `__toESMCached` too.
    let has_lazy_namespace_externals = self.options.experimental.is_import_defer_enabled()
      && matches!(self.options.format, OutputFormat::Cjs)
      && self.metas.iter().any(|meta| meta.has_lazy_namespace_load);

    let processed_module_results = self
      .metas
      .par_iter_enumerated()
      .map(|(module_idx, meta)| {
        let mut extended_dependencies = FxIndexSet::default();
        if !meta.depended_runtime_helper.is_empty() {
          extended_dependencies.insert(self.runtime.id());
        }

        // Set when this module's own included code reads an external module as an ES module. The
        // `__toESM` that renders it is requested by the import statement, which may sit in a
        // module tree-shaking already dropped, so the edge to the runtime has to be (re)derived
        // from the reference itself. See `chunk_recorded_external_interop` and issue #10069.
        let mut reads_external_as_esm = false;
        // Set with `reads_external_as_esm` when that external has `has_lazy_namespace_load`.
        let mut reads_lazy_loaded_external_as_esm = false;
        let mut note_external_interop = |canonical_ref: SymbolRef| {
          // Runs for every referenced symbol of every module; the flags are monotonic, so once
          // they are set there is nothing left to learn.
          if reads_external_as_esm
            && (reads_lazy_loaded_external_as_esm || !has_lazy_namespace_externals)
          {
            return;
          }
          let symbol = self.symbols.get(canonical_ref);
          let namespace_ref = match &symbol.namespace_alias {
            Some(ns) => self.symbols.canonical_ref_for(ns.namespace_ref),
            None => canonical_ref,
          };
          let Some(observers) = self.used_external_symbols.interop_uses_by_observer(&namespace_ref)
          else {
            return;
          };
          // Mirror `chunk_recorded_external_interop`, which puts the wrapper only in the chunks the
          // observers land in: a module that merely reads a *name* off the same external renders no
          // `__toESM` call and must not demand the helper, or its chunk gains a cross-chunk import
          // whose binding then dies in DCE, leaving a bare `require` of the runtime chunk behind.
          if unattributable_externals.contains(&namespace_ref)
            || observers.contains_key(&module_idx)
          {
            reads_external_as_esm = true;
            // The external module owns its namespace symbol.
            reads_lazy_loaded_external_as_esm |=
              self.metas[namespace_ref.owner].has_lazy_namespace_load;
          }
        };

        // The modules that a later `inlineConst` pass folded into the constants that this module
        // reads. Kept apart from `extended_dependencies`: no included statement names them, so
        // they only make the module load them. See `IncludeContext::inlined_constant_folded_owners`.
        let mut folded_constant_owners = FxIndexSet::default();
        let mut note_folded_constant_owners = |canonical_ref: SymbolRef| {
          if self.inlined_constant_folded_owners.is_empty() {
            return;
          }
          if let Some(owners) = self.inlined_constant_folded_owners.get(&canonical_ref) {
            folded_constant_owners.extend(owners.iter().copied());
          }
        };

        // Symbols from runtime are referenced by bundler not import statements.
        meta.referenced_symbols_by_entry_point_chunk.iter().for_each(
          |(symbol_ref, _came_from_cjs)| {
            let canonical_ref = self.symbols.canonical_ref_for(*symbol_ref);
            extended_dependencies.insert(canonical_ref.owner);
            // An entry export may resolve to a facade binding whose value lives on a CJS
            // module's namespace (e.g. re-exporting a name that a CJS module only provides
            // dynamically). Inclusion follows that alias (`follow_cjs_namespace_alias`), so the
            // aliased module is a real dependency of the entry, same as in the statement walk
            // below.
            let symbol = self.symbols.get(canonical_ref);
            if let Some(ns) = &symbol.namespace_alias {
              extended_dependencies.insert(ns.namespace_ref.owner);
            }
            // An entry export can be the *only* live reference to an external — no included
            // statement mentions it, and no `named_imports` entry of this chunk covers it either.
            // The observer recorded for it still lands here, so the chunk renders
            // `__toESM(require(...))`; without this edge the helper has no cross-chunk binding here
            // and finalization panics looking one up. Pinned by
            // `external_interop_default_reexport_only_reachable_via_entry_export`.
            note_external_interop(canonical_ref);
          },
        );

        let Module::Normal(module) = &self.module_table[module_idx] else {
          // External modules are not rendered, so they never need a runtime-helper edge.
          return (
            module_idx,
            extended_dependencies,
            RuntimeHelper::default(),
            folded_constant_owners,
          );
        };

        self.stmt_infos[module_idx]
          .iter_enumerated()
          .filter(|(idx, _)| meta.stmt_info_included.has_bit(*idx))
          .for_each(|(_, stmt_info)| {
            // We need this step to include the runtime module, if there are symbols of it.
            // TODO: Maybe we should push runtime module to `LinkingMetadata::dependencies` while pushing the runtime symbols.
            stmt_info.referenced_symbols.iter().for_each(|reference_ref| {
              match reference_ref {
                rolldown_common::SymbolOrMemberExprRef::Symbol(sym_ref) => {
                  let canonical_ref = self.symbols.canonical_ref_for(*sym_ref);
                  extended_dependencies.insert(canonical_ref.owner);
                  let symbol = self.symbols.get(canonical_ref);
                  if let Some(ns) = &symbol.namespace_alias {
                    extended_dependencies.insert(ns.namespace_ref.owner);
                  }
                  note_external_interop(canonical_ref);
                  note_folded_constant_owners(canonical_ref);
                }
                rolldown_common::SymbolOrMemberExprRef::MemberExpr(member_expr) => {
                  match member_expr.represent_symbol_ref(&meta.resolved_member_expr_refs) {
                    Some(sym_ref) => {
                      let canonical_ref = self.symbols.canonical_ref_for(sym_ref);
                      extended_dependencies.insert(canonical_ref.owner);
                      let symbol = self.symbols.get(canonical_ref);
                      if let Some(ns) = &symbol.namespace_alias {
                        extended_dependencies.insert(ns.namespace_ref.owner);
                      }
                      note_external_interop(canonical_ref);
                      note_folded_constant_owners(canonical_ref);
                    }
                    _ => {
                      // `None` means the member expression resolve to a ambiguous export, which means it actually resolve to nothing.
                      // It would be rewrite to `undefined` in the final code, so we don't need to include anything to make `undefined` work.
                    }
                  }
                }
              }
            });
          });
        // `eval` can read any imported binding, so tree shaking keeps every import of a module that
        // calls it (see `include_module`). The modules that declare those bindings are its
        // dependencies too, so they get a chunk even when no statement names a binding.
        if meta.is_included
          && module.meta.has_eval()
          && matches!(module.module_type, ModuleType::Js | ModuleType::Jsx)
        {
          for &local_ref in module.named_imports.keys() {
            let canonical_ref = self.symbols.canonical_ref_for(local_ref);
            note_folded_constant_owners(canonical_ref);
            let namespace_owner = self
              .symbols
              .get(canonical_ref)
              .namespace_alias
              .as_ref()
              .map(|ns| ns.namespace_ref.owner);
            for owner in std::iter::once(canonical_ref.owner).chain(namespace_owner) {
              if self.metas[owner].is_included {
                extended_dependencies.insert(owner);
              }
            }
          }
        }
        let needs_inherit_to_esm_runtime = meta.dependencies.iter().any(|dep_module_idx| {
          let Some(_) = self.module_table[*dep_module_idx].as_normal() else {
            return false;
          };
          if self.metas[*dep_module_idx].is_included {
            return false;
          }

          let dep_meta = &self.metas[*dep_module_idx];
          dep_meta.depended_runtime_helper.contains(RuntimeHelper::ToEsm)
        });
        let mut inherited_runtime = if needs_inherit_to_esm_runtime || reads_external_as_esm {
          RuntimeHelper::ToEsm
        } else {
          RuntimeHelper::default()
        };
        // An eager import with a default or namespace specifier puts the external in the
        // chunk-level bindings of this module's chunk, with the interop helper. A deferred import,
        // and each import of a module of a deferred closure, loads the external lazily instead.
        let imports_lazy_loaded_external = has_lazy_namespace_externals
          && meta.is_included
          && !meta.wrapped_by_import_defer
          && module.named_imports.values().any(|import| {
            let rec = &module.import_records[import.record_idx];
            specifier_needs_interop(&import.imported)
              && !rec.is_defer_phase()
              && rec.resolved_module.is_some_and(|importee_idx| {
                self.metas[importee_idx].has_lazy_namespace_load
                  && self.module_table[importee_idx].as_external().is_some_and(|external| {
                    self.used_external_symbols.contains(&external.namespace_ref)
                  })
              })
          });
        if reads_lazy_loaded_external_as_esm || imports_lazy_loaded_external {
          inherited_runtime |= RuntimeHelper::ToEsmCached;
        }
        (module_idx, extended_dependencies, inherited_runtime, folded_constant_owners)
      })
      .collect::<Vec<_>>();

    // inherit runtime helpers from dependencies
    // Dependencies may be eliminated by tree-shaking, but their runtime helpers might still need to be transitively included.
    // Example: see crates/rolldown/tests/rolldown/issues/4585 for a real-world case
    // ```js
    // // main.js
    // import { A } from './a.js' // a.js has side effects and requires runtime helper
    // console.log(A);
    // // a.js
    // export { A } from './lib.js'
    // // lib.js
    // export { resolve as A } from 'node:path' // generates
    // // `__toESM(require('node:path'))` which requires runtime helper `__toESM`
    // ```
    //
    // When `format: 'cjs'` and platform is set to `node`, external modules with `node:` prefix
    // are considered side-effect free. Therefore `a.js` and `lib.js` are skipped in the linking phase,
    // and only `main.js` is included.
    //
    // Since we're using `format: 'cjs'`, we need to generate code like `const path = __toESM(require('node:path'))`,
    // but runtime helpers are calculated in isolation (main.js didn't reference any runtime helpers at this point).
    // If we don't inherit runtime helpers from eliminated dependencies, the program will panic because
    // `"__toESM" is not in any chunk, which is unexpected.
    //
    // Currently, only the `toESM` helper needs to be transitively included.
    //
    //
    let tree_shaking = self.options.treeshake.is_some();
    let strict_execution_order = self.options.is_strict_execution_order_enabled();
    let placement_entries = self.placement_entries();
    for (module_idx, extended_dependencies, runtime_helper, folded_constant_owners) in
      processed_module_results
    {
      // Symbol-derived dependencies always force their owner module to be loaded. Import-record
      // targets (what `meta.dependencies` holds at this point) only do so when evaluating them
      // has side effects — the same edge semantics `include_side_effectful_dependencies` uses
      // during tree-shaking and `compute_cross_chunk_links` uses when emitting bare imports.
      //
      // Record edges into user-defined entries, and into dynamic entries whose included statements
      // only import or re-export, are kept even when side-effect-free. The entry's chunk exists
      // regardless, and letting static importers participate in its bit pattern keeps shared code
      // co-located with the entry chunk. For a user-defined entry, a module that an importer reads
      // through it then loads at the position of that import
      // (`code_splitting/chunk_import_order_kept_entry_reexport`). Rollup collapses code-less entry
      // facades onto the chunk holding their exports (e.g. a statically imported re-export barrel
      // that is also a dynamic entry must not push its re-export targets into a separate chunk, see
      // rollup's `entry-without-code-dynamic`). A dynamic entry with code of its own does not
      // collapse, and following the edge would mark everything that code imports as loaded by every
      // static importer, even one that only reads a re-exported binding.
      let execution_dependencies = strict_execution_order.then(|| {
        extended_dependencies
          .iter()
          .copied()
          .chain(self.metas[module_idx].dependencies.iter().copied().filter(|dep_idx| {
            !tree_shaking || self.module_table[*dep_idx].side_effects().has_side_effects()
          }))
          .collect::<FxIndexSet<ModuleIdx>>()
      });
      let load_dependencies: FxIndexSet<ModuleIdx> =
        if let Some(execution_dependencies) = &execution_dependencies {
          execution_dependencies
            .iter()
            .copied()
            .chain(
              self.metas[module_idx]
                .dependencies
                .iter()
                .copied()
                .filter(|dep_idx| placement_entries.contains(dep_idx)),
            )
            .collect()
        } else {
          extended_dependencies
            .iter()
            .copied()
            .chain(self.metas[module_idx].dependencies.iter().copied().filter(|dep_idx| {
              !tree_shaking
                || placement_entries.contains(dep_idx)
                || self.module_table[*dep_idx].side_effects().has_side_effects()
            }))
            .collect()
        };

      let extra_constant_loads: Vec<ModuleIdx> = folded_constant_owners
        .into_iter()
        .filter(|&dep| dep != module_idx && self.metas[dep].is_included)
        .collect();
      let meta = &mut self.metas[module_idx];
      meta.dependencies.extend(extended_dependencies);
      meta.load_dependencies = load_dependencies;
      meta.load_dependencies.extend(extra_constant_loads.iter().copied());
      if let Some(mut execution_dependencies) = execution_dependencies {
        execution_dependencies.extend(extra_constant_loads);
        meta.execution_dependencies = execution_dependencies;
      }
      meta.depended_runtime_helper |= runtime_helper;

      if !runtime_helper.is_empty() {
        meta.dependencies.insert(self.runtime.id());
        meta.load_dependencies.insert(self.runtime.id());
        if strict_execution_order {
          meta.execution_dependencies.insert(self.runtime.id());
        }
      }
    }

    // Keep `load_dependencies` aligned with `entry_exports_requiring_bindings`: when a pure
    // dynamic entry has an unused re-export whose owner is already included and reads an imported
    // binding at top level, that owner must participate in this entry's chunk placement so it
    // lands in a shared chunk instead of an unrelated dynamic entry's chunk.
    if tree_shaking && !strict_execution_order && !self.options.preserve_modules {
      for &entry_idx in self.entries.keys() {
        if self.user_defined_entry_modules.contains(&entry_idx)
          || !self.metas[entry_idx].is_included
        {
          continue;
        }
        let Some(DynamicImportExportsUsage::Partial(used)) =
          self.dynamic_import_exports_usage_map.get(&entry_idx)
        else {
          continue;
        };
        let entry_module = &self.module_table[entry_idx];
        let extra_owners: Vec<ModuleIdx> = self.metas[entry_idx]
          .canonical_exports(false)
          .filter(|(name, _)| !used.contains(name.as_str()))
          .filter_map(|(_, export)| {
            let owner = self.symbols.canonical_ref_resolving_namespace(export.symbol_ref).owner;
            unused_dynamic_entry_export_needs_eval(
              entry_module,
              &self.module_table[owner],
              self.metas[owner].is_included,
            )
            .then_some(owner)
          })
          .collect();
        self.metas[entry_idx].load_dependencies.extend(extra_owners);
      }
    }

    // If the runtime module has side effects (e.g. from a plugin transform) and is included,
    // ensure entry modules depend on it so the code splitter can reach it via BFS.
    let runtime_idx = self.runtime.id();
    if self.metas[runtime_idx].is_included {
      if let Some(runtime_module) = self.module_table[runtime_idx].as_normal() {
        if runtime_module.side_effects.has_side_effects() {
          for &entry_module_idx in self.entries.keys() {
            self.metas[entry_module_idx].dependencies.insert(runtime_idx);
            self.metas[entry_module_idx].load_dependencies.insert(runtime_idx);
            if strict_execution_order {
              self.metas[entry_module_idx].execution_dependencies.insert(runtime_idx);
            }
            self.metas[entry_module_idx].has_side_effectful_runtime_dep = true;
          }
        }
      }
    }
  }

  /// User-defined entries and dynamic entries whose included statements only import or re-export.
  fn placement_entries(&self) -> FxHashSet<ModuleIdx> {
    self
      .entries
      .iter()
      .filter_map(|(&entry_idx, entries)| {
        if entries.iter().any(|entry| entry.kind.is_user_defined()) {
          return Some(entry_idx);
        }
        let module = self.module_table[entry_idx].as_normal()?;
        let meta = &self.metas[entry_idx];
        let codeless = self.stmt_infos[entry_idx].iter_enumerated().all(|(stmt_idx, stmt_info)| {
          // Only `import` and `export … from` declarations hold `ImportKind::Import` records. A
          // declaration that contains `import()` or `require()` is code of the entry's own.
          let is_import_or_reexport = !stmt_info.import_records.is_empty()
            && stmt_info
              .import_records
              .iter()
              .all(|&rec_idx| module.import_records[rec_idx].kind == ImportKind::Import);
          stmt_idx == StmtInfos::NAMESPACE_STMT_IDX
            || !meta.stmt_info_included.has_bit(stmt_idx)
            || is_import_or_reexport
            || (stmt_info.declared_symbols.is_empty()
              && !stmt_info.eval_flags.has_side_effect_for_tree_shaking())
        });
        codeless.then_some(entry_idx)
      })
      .collect()
  }
}
