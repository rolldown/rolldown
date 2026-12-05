# External star re-exports — Implementation

> [design.md](./design.md) gives the reasons and principles behind this implementation.

## Summary

One walk in the generate stage decides which live entry chunks re-export which externals at entry level. The import list of a chunk treats every external star record as an ordinary import unless the importer's namespace declaration renders it, a deferred CJS closure loads it lazily, the hosting chunk already re-exports it at entry level, or every entry reaching the importer already flattens it at entry level.

## Terms

- **External star record**: an `export * from '<external>'` import record.
- **At entry level**: an entry chunk re-exports an external at entry level when an unbroken chain of `export *` leads from the entry module to the external.
- **Entry-level star record**: an external star record that at least one live entry chunk re-exports at entry level.
- **Live chunk**: a chunk that post-chunk optimization did not remove (`ChunkGraph::chunk_is_live`).

## Facts

- `Chunk::entry_level_external_module_idx: Vec<ModuleIdx>`: the externals that this entry chunk re-exports at entry level, sorted by exec order. Each `(specifier, attributes)` combination is already a distinct `ExternalModule` (`internal-docs/import-attributes/implementation.md`).
- `ChunkGraph::entry_level_star_records`: the entry-level star records, as `(module, record)` pairs. Code reads the set through `ChunkGraph::is_entry_level_star_record`.
- `ChunkGraph::entry_level_star_records_needing_chunk_import`: subset of `entry_level_star_records` whose owning module is reachable from at least one included entry along kept static/require imports without crossing a live chunk that already re-exports that external at entry level. Code reads it through `ChunkGraph::external_star_needs_chunk_import`.

## Producer

`find_entry_level_external_module` (`stages/generate_stage/code_splitting.rs`) runs in `finalize_chunk_plan` before each cross-chunk analysis. `finalized_module_namespace_ref_usage` runs after it each time.

1. Clear all three facts.
2. Start a walk at the entry module of each live `EntryPoint` chunk. The walk follows the `export *` edges in breadth-first order.
3. Add each external star record that the walk finds to the set. Add its external to the list of the chunk.
4. Group side-effectful entry-level externals by the exact set of live chunks that re-export them at entry level. For each group with at least one non-reexporting included entry, mark modules that unconditionally load a live re-exporting chunk via eager kept static imports, then run one shared walk from those entries, stopping at re-exporting chunks and after any eager static edge that already loads one; add each reached `(owner, record)` to `entry_level_star_records_needing_chunk_import`.
5. Re-propagate `has_dynamic_exports`:
   - The seeds are the modules with an entry-level star record from this walk or from the previous walk. Thus a module whose record is no longer at entry level gets its dynamic exports back.
   - A module with an observed namespace (`Unknown`) is not a seed.
   - The function also re-propagates the flag to the transitive importers of the seeds.
   - An entry-level star record does not count as a dynamic export (`propagate_has_dynamic_exports`).

## Consumers

- **Namespace emission.** `LinkingMetadata::ns_star_external_re_export_emitted(is_entry_level, format)` decides if the namespace declaration merges the external at runtime. In ESM, the merge is `import * as` plus `__reExport`. In other formats, the merge is `__reExport(ns, require(...))`. Three parts call this function: the finalizer (`generate_declaration_of_module_namespace_object`), the runtime sweep (`runtime_helpers_still_demanded`), and `ChunkGraph::namespace_renders_external_star`.
- **Chunk imports** (`compute_cross_chunk_links.rs`).
  - `collect_external_import` adds the external of each static import record (including `export *` records) when `ChunkGraph::external_star_needs_chunk_import` is true and `is_lazy_external_import` is false.
  - `chunk_import_ranks` ranks an empty entry facade's entry-module host chunk ahead of direct re-export shortcut chunks when the facade has entry-level externals.
- **ESM** (`render_esm_chunk_imports`). `render_esm` prints `entry_level_external_module_idx` re-exports, and `has_evaluation_phase_import` mirrors `external_star_needs_chunk_import` so `experimental.importDefer` keeps bare imports for external star records that need a chunk import.
- **CJS, IIFE, UMD.** `render_cjs_chunk_imports` binds direct bare imports of entry-level externals so `Object.keys(<name>)` never hits `ReferenceError`. `render_chunk_exports` merges keys for CJS, IIFE, and UMD, skipping `var <name> = require(...)` when already bound.
- **Guards.** The order-wrap facade collapse, dynamic-entry namespace extraction, deferred-import facade selection, `preserveModules` export-mode selection, and inline common chunk selection check `entry_level_external_module_idx`.

## Tests

These fixtures check the import of an unused external star record:

- `issues/11092` (ESM and CJS)
- `issues/11092_shared_chunk`
- `issues/11092_strict_facade`
- `issues/11092_manual_group_namespace`
- `issues/11092_manual_group_cjs_sibling`
- `issues/11092_import_attributes`
- `issues/11092_import_defer`
- `issues/11092_cjs_mutual_group_cycle`
- `issues/11092_entry_reexport_stop`

These fixtures cover the walk-back, the runtime sweep, and the facades:

- `issues/9374`
- `function/external/export_star_dynamic_entry_manual_group`
- `topics/runtime/sweep_shared_chunk_exec_order`
- `function/experimental/strict_execution_order/*external_star*`

## Related

- [design.md](./design.md) — the principles and trade-offs behind this implementation
- `../code-splitting/implementation.md` — the chunk plan and the runtime sweep
- `../import-attributes/implementation.md` — import attributes as part of external module identity
- `../linking/reference-needed-symbols/implementation.md` — the link-stage view of external star records
