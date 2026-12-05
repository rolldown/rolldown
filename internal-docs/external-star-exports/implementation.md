# External star re-exports — Implementation

> [design.md](./design.md) gives the reasons and principles behind this implementation.

## Summary

One walk in the generate stage decides which live entry chunks re-export which externals at entry level. Those externals join the chunk's direct external imports, and the printers upgrade them in place in `static_imports` order.

## Terms

- **External star record**: an `export * from '<external>'` import record.
- **At entry level**: an entry chunk re-exports an external at entry level when an unbroken chain of `export *` leads from the entry module to the external.
- **Entry-level star record**: an external star record that at least one live entry chunk re-exports at entry level.
- **Live chunk**: a chunk that post-chunk optimization did not remove (`ChunkGraph::chunk_is_live`).

## Facts

- `Chunk::entry_level_external_module_idx: Vec<ModuleIdx>`: the externals that this entry chunk re-exports at entry level, sorted by exec order. Each `(specifier, attributes)` combination is already a distinct `ExternalModule` (`internal-docs/import-attributes/implementation.md`).
- `ChunkGraph::entry_level_star_records`: the entry-level star records, as `(module, record)` pairs. Code reads the set through `ChunkGraph::is_entry_level_star_record`.

## Producer

`find_entry_level_external_module` (`stages/generate_stage/code_splitting.rs`) runs in `finalize_chunk_plan` before each cross-chunk analysis. `finalized_module_namespace_ref_usage` runs after it each time.

1. Clear both facts.
2. Start a walk at the entry module of each live `EntryPoint` chunk. The walk follows the `export *` edges in breadth-first order.
3. Add each external star record that the walk finds to the set. Add its external to the list of the chunk.
4. Re-propagate `has_dynamic_exports`:
   - The seeds are the modules with an entry-level star record from this walk or from the previous walk. Thus a module whose record is no longer at entry level gets its dynamic exports back.
   - A module with an observed namespace (`Unknown`) is not a seed.
   - The function also re-propagates the flag to the transitive importers of the seeds.
   - An entry-level star record does not count as a dynamic export (`propagate_has_dynamic_exports`).

## Consumers

- **Namespace emission.** `LinkingMetadata::ns_star_external_re_export_emitted(is_entry_level, format)` decides if the namespace declaration merges the external at runtime. In ESM, `render_esm_chunk_imports` hoists `import * as` into `static_imports` source order and the finalizer prints `__reExport`. In other formats, the merge is `__reExport(ns, require(...))`. Three parts call this function: the finalizer (`generate_declaration_of_module_namespace_object`), the runtime sweep (`runtime_helpers_still_demanded`), and `ChunkGraph::namespace_renders_external_star`.
- **Chunk imports** (`compute_cross_chunk_links.rs`).
  - `collect_depended_symbols` adds each entry-level external of a chunk to `imports_from_external_modules`, so `static_imports` orders it together with the other chunk and external imports.
  - `collect_external_import` also adds ESM `namespace_renders_external_star` externals so `render_esm_chunk_imports` hoists `import * as` in `static_imports` source order.
  - `chunk_import_ranks` expands an empty entry facade's entry module in source order so direct externals and directly imported chunks stay ahead of the facade's host chunk.
  - `preserve_entry_external_order` preserves each live entry chunk's native DFS order of side-effectful externals:
    - In CommonJS, defers top-level entry externals that natively follow a same-chunk body `__reExport(ns, require(...))` merge right after that anchor module (`ChunkGraph::cjs_deferred_external_requires`), keeping earlier bundled setup code ahead of both externals, ignoring non-eager (`import()` / deferred) records at the anchor, and preserving relative order between deferred and remaining eager externals.
    - Across ESM and CJS chunk imports, inserts each out-of-order external right before the earliest conflicting top-level import slot (keeping earlier setup chunks ahead of it, skipping promotion whenever it would jump ahead of an order-sensitive bundled initializer — as identified by `order_sensitive_modules` in `fold_execution_order.rs` or `EcmaViewMeta::ExecutionOrderSensitive` — that natively precedes that external, and recording hoisted pairs in `ChunkGraph::hoisted_entry_external_imports`).
- **ESM** (`render_esm_chunk_imports`).
  - Prints no bare import for an entry-level external. It prints `export * from` in its `static_imports` slot after any named imports of the external, with `ExternalModule::attributes`.
  - Prints `import * as` for namespace-rendered external star records in `static_imports` source order.
  - `has_evaluation_phase_import` checks `hoisted_entry_external_imports` so `experimental.importDefer` keeps bare imports hoisted onto entry chunks.
- **CJS, IIFE, UMD.**
  - `external_import_kind` treats an entry-level external as `Used` in non-ESM formats, so `render_cjs_chunk_imports` and `render_chunk_external_imports` bind it in place (also when its namespace symbol is unused or side-effect-free), and `ecma_generator` keeps it in `chunk.imports`.
  - `render_chunk_exports` prints only the key merge, iterating `direct_imports_from_external_modules` so merges stay in import order.
  - `determine_export_mode` resolves `auto` to `named` for a chunk with entry-level externals.
  - IIFE and UMD count these externals in `has_exports`.
- **Guards.** The order-wrap facade collapse, dynamic-entry namespace extraction, deferred-import facade selection, `preserveModules` export-mode selection, and inline common chunk selection (via direct external imports) skip chunks with entry-level externals.

## Tests

These fixtures check the position and binding at runtime:

- `function/external/export_star_keeps_import_order`
- `function/external/export_star_entry_cycle`
- `function/external/export_star_cjs_shared_dependency`
- `function/external/export_star_setup_before_external`
- `function/external/cjs_export_star_after_ns_star`
- `function/external/cjs_setup_before_ns_star`
- `function/external/cjs_deferred_external_with_lazy_import`
- `function/external/cjs_setup_and_conflict_share_slot`
- `function/external/cjs_capture_mutable_binding_before_ns_star`
- `function/external/cjs_export_star_loads_before_body`
- `function/external/cjs_export_star_with_bare_import`
- `function/external/export_star_side_effect_free`

These fixtures cover the walk-back, the runtime sweep, and the facades:

- `issues/9374`
- `topics/runtime/sweep_shared_chunk_exec_order`
- `function/experimental/strict_execution_order/*external_star*`

## Related

- [design.md](./design.md) — the principles and trade-offs behind this implementation
- `../code-splitting/implementation.md` — the chunk plan and the runtime sweep
- `../import-attributes/implementation.md` — import attributes as part of external module identity
