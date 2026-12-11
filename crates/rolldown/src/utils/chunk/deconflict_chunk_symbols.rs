use std::sync::OnceLock;

use oxc_str::CompactStr;

use crate::{
  stages::{
    generate_stage::{
      FileInlineNames, namespace_star_external_imports, order_wrap_state::OrderWrapState,
    },
    link_stage::LinkStageOutput,
  },
  utils::{
    external_import_interop::{
      ChunkAssignments, chunk_external_interop_modes, chunk_has_node_esm_reader,
    },
    renamer::{
      InnerBindingNames, NestedScopeRenamer, Renamer, RootBindingKind, cjs_wrapper_fixed_params,
      fixed_names_in_module_body,
    },
  },
};
use arcstr::ArcStr;
use oxc_index::IndexVec;
use rolldown_common::{
  Chunk, ChunkIdx, ChunkKind, ChunkModulesOrderBy, GetLocalDb, ImportKind, ModuleIdx, NormalModule,
  OutputFormat, StmtInfo, StmtInfos, SymbolRef, WrapKind,
};
use rolldown_utils::{concat_string, ecmascript::legitimize_identifier_name};
use rustc_hash::{FxHashMap, FxHashSet};

/// What `inlineChunks` adds to one file's naming. The modules and synthetic
/// statements of every record the file carries are named in the file's namespace, because their
/// factories are printed into it; the file also declares one bridge per record it reads, one per
/// record each carried factory reads, and the factories' `exports` parameter. See
/// internal-docs/inline-common-chunks/implementation.md ("Deconflicting").
#[derive(Debug)]
pub struct InlineNamingInput {
  /// The file's own modules and every carried record's, in ascending execution order.
  pub modules: Vec<ModuleIdx>,
  /// The file's chunk and every carried record.
  pub chunks: Vec<ChunkIdx>,
  /// Records the file reads directly, with the chunk name the bridge is named after.
  pub file_bridges: Vec<(ChunkIdx, ArcStr)>,
  /// Carried records, each with the records its factory reads.
  pub factories: Vec<(ChunkIdx, Vec<(ChunkIdx, ArcStr)>)>,
}

/// Give names to the bindings of one chunk. See internal-docs/renaming/implementation.md.
///
/// `inline` is `Some` for a file that reads the records of inline common chunks (see
/// [`InlineNamingInput`]).
#[tracing::instrument(level = "trace", skip_all)]
#[expect(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn deconflict_chunk_symbols(
  chunk_idx: ChunkIdx,
  chunk: &mut Chunk,
  link_output: &LinkStageOutput,
  order_wrap_state: &OrderWrapState,
  format: OutputFormat,
  chunk_modules_order: ChunkModulesOrderBy,
  node_require_ref: Option<SymbolRef>,
  index_chunk_id_to_name: &FxHashMap<ChunkIdx, ArcStr>,
  chunk_assignments: ChunkAssignments<'_>,
  finalized_cjs_ns_maps: &IndexVec<ChunkIdx, FxHashMap<SymbolRef, SymbolRef>>,
  inline: Option<&InlineNamingInput>,
  generated_source_phase_refs: Option<&FxHashSet<SymbolRef>>,
) -> Option<FileInlineNames> {
  // The modules and chunks whose root-scope declarations land in this file.
  let own_chunk = [chunk_idx];
  let mut own_modules;
  let (modules, chunks): (&[ModuleIdx], &[ChunkIdx]) = match inline {
    Some(inline) => (&inline.modules, &inline.chunks),
    None if matches!(chunk_modules_order, ChunkModulesOrderBy::ModuleId) => {
      // The renamer visits modules in reverse execution order. Module-id printing can move leaves.
      own_modules = chunk.modules.clone();
      own_modules.sort_unstable_by_key(|idx| link_output.module_table[*idx].exec_order());
      (&own_modules, &own_chunk)
    }
    None => (&chunk.modules, &own_chunk),
  };
  let inner_binding_names = InnerBindingNames::new(
    modules
      .iter()
      .filter_map(|&idx| {
        let scoping = link_output.symbol_db[idx].as_ref()?.ast_scopes.scoping();
        let root_is_inner = matches!(link_output.metas[idx].wrap_kind(), WrapKind::Cjs);
        // Modules with no inner scopes cannot contribute any inner binding names.
        (root_is_inner || scoping.scopes_len() > 1).then_some((scoping, root_is_inner))
      })
      .collect(),
  );
  let mut renamer = Renamer::with_capacity(
    &link_output.symbol_db,
    format,
    inner_binding_names,
    modules.len().saturating_mul(2),
  );
  for &module_idx in modules {
    if let Some(db) = &link_output.symbol_db[module_idx] {
      renamer.add_catch_var_name_groups(module_idx, db.ast_scopes.scoping());
    }
  }
  reserve_fixed_names(&mut renamer, modules, link_output, format);

  if matches!(format, OutputFormat::Iife | OutputFormat::Umd | OutputFormat::Cjs) {
    // deconflict iife introduce symbols by external
    // Also AMD, but we don't support them yet.
    chunk
      .direct_imports_from_external_modules
      .iter()
      .map(|(idx, _)| *idx)
      .chain(chunk.entry_level_external_module_idx.iter().copied())
      .filter_map(|idx| link_output.module_table[idx].as_external())
      .for_each(|external_module| {
        let canonical_ref = link_output.symbol_db.canonical_ref_for(external_module.namespace_ref);
        renamer.add_symbol_in_root_scope(
          external_module.namespace_ref,
          root_binding_kind(link_output, generated_source_phase_refs, canonical_ref),
        );
      });

    chunk
      .import_symbol_from_external_modules
      .iter()
      .filter_map(|idx| link_output.module_table[*idx].as_external())
      .for_each(|external_module| {
        let canonical_ref = link_output.symbol_db.canonical_ref_for(external_module.namespace_ref);
        renamer.add_symbol_in_root_scope(
          external_module.namespace_ref,
          root_binding_kind(link_output, generated_source_phase_refs, canonical_ref),
        );
      });
  }

  match chunk.kind {
    ChunkKind::EntryPoint { module, .. } => {
      let meta = &link_output.metas[module];
      meta.referenced_symbols_by_entry_point_chunk.iter().for_each(
        |(symbol_ref, came_from_cjs)| {
          if !came_from_cjs {
            let canonical_ref = link_output.symbol_db.canonical_ref_for(*symbol_ref);
            renamer.add_symbol_in_root_scope(
              *symbol_ref,
              root_binding_kind(link_output, generated_source_phase_refs, canonical_ref),
            );
          }
        },
      );
    }
    ChunkKind::Common => {}
  }

  // The renamer relies on `modules` being in ascending exec_order so that
  // `.rev()` yields entry-first / descending exec_order — the same priority as
  // `deconflict_order_key`. Enforce that invariant in debug builds (was only a
  // prose + pinned-SHA comment before).
  debug_assert!(
    modules
      .iter()
      .filter_map(|idx| link_output.module_table[*idx].as_normal().map(|m| m.exec_order))
      .is_sorted(),
    "modules must be in ascending exec_order for deconfliction"
  );

  let cjs_ns_maps = chunks.iter().map(|idx| &finalized_cjs_ns_maps[*idx]);
  let nonempty_cjs_ns_maps = cjs_ns_maps.filter(|map| !map.is_empty()).collect::<Vec<_>>();

  modules
    .iter()
    .copied()
    // Starts with entry module
    .rev()
    .filter_map(|id| link_output.module_table[id].as_normal())
    .for_each(|module| {
      if let Some(hmr_hot_ref) = module.hmr_hot_ref {
        renamer.add_symbol_in_root_scope(hmr_hot_ref, RootBindingKind::Synthesized);
      }
      // A CJS-wrapped module's top-level statements are printed inside its `__commonJS` closure, so
      // the bindings they declare are inner bindings, not chunk-level ones: they keep their names
      // unless they would capture a reference (`rename_shadowing_symbols_in_nested_scopes`).
      let meta = &link_output.metas[module.idx];
      let is_cjs_wrapped_module = matches!(meta.wrap_kind(), WrapKind::Cjs);
      // A parameter of the CJS closure, named like a top-level binding so that no inner binding
      // and no other top-level binding uses its name.
      if let Some(this_ref) = module.cjs_this_ref
        && is_cjs_wrapped_module
      {
        renamer.add_symbol_in_root_scope(this_ref, RootBindingKind::Synthesized);
      }

      link_output.stmt_infos[module.idx]
        .iter_enumerated()
        // A runtime statement tree-shaking excluded but order wrapping force-includes is rendered
        // and symbol-assigned, so it must reach the renamer too. Mirror the overlay-aware inclusion
        // test the other two consumers already use (`compute_cross_chunk_links` and the module
        // finalizer's `remove_unused_top_level_stmt`); without it a user top-level binding named
        // `__esmMin`/`__esm` co-hosted with the runtime collides with the forced helper declaration.
        .filter(|(idx, stmt_info)| {
          (*idx != StmtInfos::NAMESPACE_STMT_IDX || !meta.native_chunk_namespace)
            && (meta.stmt_info_included.has_bit(*idx)
              || order_wrap_state.forces_runtime_stmt(&link_output.runtime, module.idx, stmt_info))
            && !stmt_info.import_records.iter().any(|rec_idx| {
              order_wrap_state.has_order_cjs_carrier(
                crate::stages::generate_stage::order_wrap_state::OrderCjsCarrierKey {
                  importer: module.idx,
                  record: *rec_idx,
                },
              )
            })
        })
        .for_each(|(_, stmt_info)| {
          for declared_symbol in stmt_info.declared_symbols.iter().filter(|item| item.is_normal()) {
            let symbol_ref = declared_symbol.inner();
            let canonical_ref = link_output.symbol_db.canonical_ref_for(symbol_ref);
            // Import statement declared some symbols that come from other module, those symbol should be skipped
            // The first importer of a merged CommonJS namespace declares it (`merge_cjs_namespace`),
            // so the namespace is named there, also when a later importer owns its canonical symbol.
            let naming_owner = nonempty_cjs_ns_maps
              .iter()
              .find_map(|map| map.get(&canonical_ref))
              .map_or(canonical_ref.owner, |first| first.owner);
            if naming_owner != module.idx {
              continue;
            }
            // In a CJS-wrapped module only facade symbols (the `require_foo` wrapper, namespace
            // objects, ...) are printed at the chunk's top level. Since we merge external module
            // symbols, an external import binding declared in a CJS module is a top-level one too.
            // Every other symbol is a closure-local, renamed only if it would capture a reference.
            if is_cjs_wrapped_module
              && !link_output.symbol_db.is_facade_symbol(canonical_ref)
              && !is_external_import_declaration(link_output, module, stmt_info)
            {
              continue;
            }
            renamer.add_symbol_in_root_scope(
              symbol_ref,
              root_binding_kind(link_output, generated_source_phase_refs, canonical_ref),
            );
          }
        });
    });

  for synthetic in
    chunks.iter().flat_map(|idx| order_wrap_state.synthetic_statements_for_chunk(*idx))
  {
    for declared_symbol in synthetic.declared_symbols.iter().filter(|item| item.is_normal()) {
      renamer.add_symbol_in_root_scope(declared_symbol.inner(), RootBindingKind::Synthesized);
    }
  }

  // Import bindings are top-level bindings too. They are named after the modules' declarations,
  // as in Rollup: a declaration's name shows in `.name` and .d.ts output; an import alias does not.
  if matches!(format, OutputFormat::Esm) {
    chunk.direct_imports_from_external_modules.iter().for_each(|(module, _)| {
      let db = link_output.symbol_db.local_db(*module);
      db.classic_data.iter_enumerated().for_each(|(symbol, _)| {
        let symbol_ref = (*module, symbol).into();
        if link_output.used_external_symbols.contains(&symbol_ref) {
          let canonical_ref = link_output.symbol_db.canonical_ref_for(symbol_ref);
          renamer.add_symbol_in_root_scope(
            symbol_ref,
            root_binding_kind(link_output, generated_source_phase_refs, canonical_ref),
          );
        }
      });
    });
  }
  let imports_node_require = name_cross_chunk_imports(
    chunk,
    link_output,
    node_require_ref,
    generated_source_phase_refs,
    &mut renamer,
  );

  chunk.require_binding_names_for_other_chunks = chunk
    .imports_from_other_chunks
    .iter()
    .map(|(id, _)| {
      (
        *id,
        renamer
          .create_conflictless_name(&legitimize_identifier_name(&concat_string!(
            "require_",
            index_chunk_id_to_name[id]
          )))
          .to_string(),
      )
    })
    .collect();

  // Detect mixed-mode external imports (both ESM node-mode and non-ESM importers needing interop)
  // and IIFE/UMD externals that need both `__toESM` interop and the un-wrapped factory parameter
  // for non-entry `__reExport`.
  if matches!(format, OutputFormat::Iife | OutputFormat::Umd | OutputFormat::Cjs) {
    let mut node_mode_names = FxHashMap::default();
    let mut raw_external_ns_names = FxHashMap::default();
    let namespace_star_externals: FxHashSet<ModuleIdx> =
      if matches!(format, OutputFormat::Iife | OutputFormat::Umd) {
        modules
          .iter()
          .copied()
          .filter_map(|idx| link_output.module_table[idx].as_normal())
          .flat_map(|module| {
            namespace_star_external_imports(
              format,
              &link_output.module_table.modules,
              &link_output.metas,
              module,
            )
          })
          .collect()
      } else {
        FxHashSet::default()
      };
    // Externals the chunk only *references* (their importing module lives in another chunk or was
    // tree-shaken away) carry no `named_imports`, but the inclusion pass still recorded how they
    // are observed — so they can be mixed-mode too. See `chunk_recorded_external_interop`.
    //
    // Only the cjs renderer emits bindings for that indirect list; `render_chunk_external_imports`
    // walks the direct list alone, so a name planned from an indirect external under iife/umd would
    // have no `let` to bind it. Keep the two in step rather than plan a name nothing declares.
    let indirect_externals = matches!(format, OutputFormat::Cjs)
      .then(|| chunk.import_symbol_from_external_modules.iter())
      .into_iter()
      .flatten();
    let externals = chunk
      .direct_imports_from_external_modules
      .iter()
      .map(|(ext_idx, named_imports)| (*ext_idx, Some(named_imports.as_slice())))
      .chain(indirect_externals.map(|ext_idx| (*ext_idx, None)));
    for (ext_idx, named_imports) in externals {
      let ext =
        link_output.module_table[ext_idx].as_external().expect("Should be external module here");
      let Some(modes) = chunk_external_interop_modes(
        link_output,
        chunk_assignments,
        chunk_idx,
        ext.namespace_ref,
        named_imports,
      ) else {
        continue;
      };
      let canonical_ref = link_output.symbol_db.canonical_ref_for(ext.namespace_ref);
      // Both modes are needed *and* some module here will actually read the node one. Without the
      // second test the binding is dead on arrival and only its `__toESM(mod, 1)` call survives DCE.
      if modes.node_esm
        && modes.non_node_esm
        && chunk_has_node_esm_reader(
          link_output,
          chunk_assignments,
          chunk_idx,
          ext.namespace_ref,
          named_imports,
        )
      {
        let original_name = canonical_ref.name(&link_output.symbol_db);
        let node_name = renamer.create_conflictless_name(original_name);
        node_mode_names.insert(canonical_ref, node_name);
      }
      // Keep the raw external parameter untouched when non-entry `__reExport` reads it alongside
      // `__toESM` interop, so late properties added to the external before `__reExport` runs are
      // still copied instead of reading the stale `__toESM` wrapper.
      if namespace_star_externals.contains(&ext_idx)
        && link_output.used_external_symbols.contains(&ext.namespace_ref)
      {
        let original_name = canonical_ref.name(&link_output.symbol_db);
        let raw_name = renamer.create_conflictless_name(original_name);
        raw_external_ns_names.insert(canonical_ref, raw_name);
      }
    }
    chunk.node_mode_external_ns_names = node_mode_names;
    chunk.raw_external_ns_names = raw_external_ns_names;
  }

  let inline_names = inline.map(|inline| name_inline_bindings(&mut renamer, inline));

  if let Some(refs) = generated_source_phase_refs {
    split_catch_var_groups_for_generated_refs(refs, link_output, &mut renamer);
  }
  rename_shadowing_symbols_in_nested_scopes(modules, link_output, format, &mut renamer);

  if imports_node_require {
    chunk.node_require_factory =
      Some((renamer.create_conflictless_name("__createRequire"), OnceLock::new()));
  }
  chunk.canonical_names = renamer.into_canonical_names();
  inline_names
}

fn name_cross_chunk_imports(
  chunk: &Chunk,
  link_output: &LinkStageOutput,
  node_require_ref: Option<SymbolRef>,
  generated_source_phase_refs: Option<&FxHashSet<SymbolRef>>,
  renamer: &mut Renamer<'_>,
) -> bool {
  let mut imports_node_require = false;
  for item in chunk.imports_from_other_chunks.values().flatten() {
    let canonical_ref = link_output.symbol_db.canonical_ref_for(item.import_ref);
    renamer.add_symbol_in_root_scope(
      item.import_ref,
      root_binding_kind(link_output, generated_source_phase_refs, canonical_ref),
    );
    imports_node_require |= node_require_ref == Some(canonical_ref);
  }
  imports_node_require
}

fn split_catch_var_groups_for_generated_refs(
  refs: &FxHashSet<SymbolRef>,
  link_output: &LinkStageOutput,
  renamer: &mut Renamer<'_>,
) {
  for &sym in refs {
    let Some(db) = &link_output.symbol_db[sym.owner] else {
      continue;
    };
    let scoping = db.ast_scopes.scoping();
    let root_scope_is_inner = matches!(link_output.metas[sym.owner].wrap_kind(), WrapKind::Cjs);
    for (catch_sym, var_sym) in scoping.catch_var_bindings() {
      if var_sym == sym.symbol {
        renamer.rename_inner_binding(
          (sym.owner, catch_sym).into(),
          scoping.symbol_name(catch_sym),
          root_scope_is_inner,
        );
      }
    }
  }
}

/// Reserve the names that no top-level binding can take:
/// - each unresolved reference of the modules of the chunk (for example `console` and `window`),
///   because these references must resolve to globals;
/// - the fixed names that the bodies of the modules print (`fixed_names_in_module_body`), because
///   the body of an ESM module is at the top level;
/// - the fixed parameters of their CJS closures (`cjs_wrapper_fixed_params`), because a parameter
///   would capture a reference to a top-level binding with its name.
fn reserve_fixed_names(
  renamer: &mut Renamer<'_>,
  modules: &[ModuleIdx],
  link_output: &LinkStageOutput,
  format: OutputFormat,
) {
  modules
    .iter()
    .copied()
    .filter_map(|idx| {
      Some(
        link_output.symbol_db[idx]
          .as_ref()?
          .ast_scopes
          .scoping()
          .root_unresolved_references()
          .keys(),
      )
    })
    .flatten()
    .for_each(|name| {
      renamer.reserve_str(name);
    });
  modules.iter().filter_map(|&idx| link_output.module_table[idx].as_normal()).for_each(|module| {
    let wrapper_params = if matches!(link_output.metas[module.idx].wrap_kind(), WrapKind::Cjs) {
      cjs_wrapper_fixed_params(module)
    } else {
      &[]
    };
    for name in fixed_names_in_module_body(module, link_output, format)
      .into_iter()
      .chain(wrapper_params.iter().copied())
    {
      renamer.reserve_str(name);
    }
  });
}

/// Whether `stmt_info` is an `import` declaration of an external module. In a CJS-wrapped module,
/// rolldown moves that declaration out of the CJS closure. A `require('external')` initializer
/// stays in the closure, and its binding stays a local of the closure.
fn is_external_import_declaration(
  link_output: &LinkStageOutput,
  module: &NormalModule,
  stmt_info: &StmtInfo,
) -> bool {
  stmt_info.import_records.iter().any(|import_rec_idx| {
    let import_record = &module.import_records[*import_rec_idx];
    import_record.kind == ImportKind::Import
      && import_record
        .resolved_module
        .is_some_and(|module_idx| link_output.module_table[module_idx].is_external())
  })
}

/// Returns the kind of a top-level symbol. A symbol is synthesized if it is a runtime helper, a
/// target of a generated same-chunk `import.source()` reference, or a facade that a normal module
/// owns (for example a wrapper binding, a namespace object or an interop namespace). The finalizer
/// prints references to these symbols at any location in the body of a module.
///
/// A facade is authored if it represents a binding with a source name: a re-export binding, the
/// default export binding, or a shim for a missing export. Only the references of the source read
/// these facades, and `rename_shadowing_symbols_in_nested_scopes` checks those references at their
/// locations. The facades of an external module are also authored, because their names come from
/// the source that imports them.
fn root_binding_kind(
  link_output: &LinkStageOutput,
  generated_source_phase_refs: Option<&FxHashSet<SymbolRef>>,
  canonical_ref: SymbolRef,
) -> RootBindingKind {
  if canonical_ref.owner == link_output.runtime.id()
    || generated_source_phase_refs.is_some_and(|refs| refs.contains(&canonical_ref))
  {
    return RootBindingKind::Synthesized;
  }
  let Some(module) = link_output.module_table[canonical_ref.owner].as_normal() else {
    return RootBindingKind::Authored;
  };
  let is_synthesized = link_output.symbol_db.is_facade_symbol(canonical_ref)
    && !module.named_imports.contains_key(&canonical_ref)
    && module.default_export_ref != canonical_ref
    && !link_output.metas[module.idx]
      .shimmed_missing_exports
      .values()
      .any(|shim| *shim == canonical_ref);
  if is_synthesized { RootBindingKind::Synthesized } else { RootBindingKind::Authored }
}

/// A bridge is read wherever a record symbol was referenced, including inside nested scopes, so
/// its name must be free in every nested scope of the file's modules, like an import binding.
/// The factories' `exports` parameter avoids everything the file declares and reads.
fn name_inline_bindings(renamer: &mut Renamer<'_>, inline: &InlineNamingInput) -> FileInlineNames {
  let bridges = inline
    .file_bridges
    .iter()
    .map(|(record, name)| (*record, bridge_name(renamer, name)))
    .collect();
  let factory_bridges = inline
    .factories
    .iter()
    .map(|(record, reads)| {
      let names = reads.iter().map(|(other, name)| (*other, bridge_name(renamer, name))).collect();
      (*record, names)
    })
    .collect();
  let exports_param = if inline.factories.is_empty() {
    CompactStr::new_const("exports")
  } else {
    renamer.create_conflictless_name("exports")
  };
  FileInlineNames { exports_param, bridges, factory_bridges }
}

/// A bridge is a synthesized binding. Thus, like each synthesized binding, it avoids the names of
/// the inner bindings of the file. These include the root bindings of CJS-wrapped modules, because
/// the finalizer prints them inside their CJS closures.
fn bridge_name(renamer: &mut Renamer<'_>, chunk_name: &str) -> CompactStr {
  let hint_source = concat_string!("share_", chunk_name);
  let hint = legitimize_identifier_name(&hint_source);
  renamer.create_conflictless_name(&hint)
}

/// Rename the inner bindings that would capture a reference to a top-level symbol. Inner bindings
/// are the nested-scope bindings, and the root-scope bindings of CJS-wrapped modules.
///
/// An inner binding keeps its original name unless it would capture a reference. Synthesized
/// top-level bindings never have the name of an inner binding. Thus this function checks only the
/// references that the source contains. See internal-docs/renaming/design.md.
fn rename_shadowing_symbols_in_nested_scopes<'a>(
  modules: &[ModuleIdx],
  link_output: &'a LinkStageOutput,
  output_format: OutputFormat,
  renamer: &mut Renamer<'a>,
) {
  // Same as above, starts with entry module to give entry module symbols naming priority.
  for module_idx in modules.iter().copied().rev() {
    let Some(module) = link_output.module_table[module_idx].as_normal() else {
      continue;
    };
    let Some(db) = &link_output.symbol_db[module_idx] else {
      continue;
    };
    let scoping = db.ast_scopes.scoping();
    let root_scope_is_inner = matches!(link_output.metas[module_idx].wrap_kind(), WrapKind::Cjs);
    if !root_scope_is_inner && scoping.scopes_len() <= 1 {
      continue;
    }
    let root_scope_id = scoping.root_scope_id();
    let has_inner_bindings = if root_scope_is_inner {
      scoping.iter_bindings().any(|(_, bindings)| !bindings.is_empty())
    } else {
      scoping
        .iter_bindings()
        .any(|(scope_id, bindings)| scope_id != root_scope_id && !bindings.is_empty())
    };
    if !has_inner_bindings {
      continue;
    }

    let mut ctx = NestedScopeRenamer { module_idx, module, db, scoping, link_output, renamer };

    ctx.rename_bindings_shadowing_star_imports();
    ctx.rename_bindings_shadowing_named_imports();
    ctx.rename_bindings_shadowing_fixed_names(output_format);
  }
}
