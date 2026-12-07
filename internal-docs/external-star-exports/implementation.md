# External star re-exports — Implementation

> [design.md](./design.md) gives the reasons and principles behind this implementation.

## Summary

One walk in the generate stage decides which live entry chunks re-export which externals at entry level. Both the per-chunk list and the set of entry-level star records are rebuilt together on each call.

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

- **Namespace emission.** `LinkingMetadata::ns_star_external_re_export_emitted(is_entry_level, format)` decides if the namespace declaration merges the external at runtime. In ESM, the merge is `import * as` plus `__reExport`. In other formats, the merge is `__reExport(ns, require(...))`. The finalizer (`generate_declaration_of_module_namespace_object`) and the runtime sweep (`runtime_helpers_still_demanded`) call this function.
- **Renderers.** `render_esm` prints `export * from` for each external in `entry_level_external_module_idx`. `render_chunk_exports` merges keys for CJS, IIFE, and UMD.
- **Guards.** The order-wrap facade collapse, dynamic-entry namespace extraction, deferred-import facade selection, `preserveModules` export-mode selection, and inline common chunk selection check `entry_level_external_module_idx`.

## Tests

These fixtures cover the walk-back, the runtime sweep, and the facades:

- `issues/9374`
- `function/external/export_star_dynamic_entry_manual_group`
- `topics/runtime/sweep_shared_chunk_exec_order`
- `function/experimental/strict_execution_order/*external_star*`

## Related

- [design.md](./design.md) — the principles and trade-offs behind this implementation
- `../code-splitting/implementation.md` — the chunk plan and the runtime sweep
- `../import-attributes/implementation.md` — import attributes as part of external module identity
