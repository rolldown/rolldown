# External star re-exports — Design & Principles

## Summary

`export * from '<external>'` does two jobs:

- It requests a module. The external must load before the body of the importer runs, in source order.
- It re-exports names that rolldown cannot list.

An entry chunk re-exports an external **at entry level** when an unbroken chain of `export *` leads from the entry module to the external. Such a chunk prints the re-export itself:

- In ESM, it prints `export * from '<external>'`.
- In CJS, IIFE, and UMD, it binds the external with `require` (or a wrapper parameter) and merges the keys into `exports`.

Other code that reads these names reads them from the namespace object of the importer. That object merges the external with a runtime `__reExport` call. [implementation.md](./implementation.md) describes the implementation.

## Design principles

- **Each record is first an ordinary import of its own chunk.** The chunk that holds the importer imports the external at its source-order position, as for `import 'x'`. A bare chunk import is omitted only when:
  - the importer's namespace declaration or a deferred CJS closure loads the external itself,
  - the hosting chunk already re-exports the external at entry level, or
  - the record is flattened at entry level and every path from an entry to the importer passes through an entry or live chunk that already re-exports the external at entry level (so manual groups, facades, and shared chunks behind a re-exporting entry do not pull redundant bare imports that can shift evaluation order).

  The old rule (#2946) left every external star record out of the chunk imports. It assumed that another path printed the import. In #11092, and for a module in a shared chunk imported via `import`, no path printed it.

- **Entry level is a fact about a chunk.** One walk computes the facts below, and each new walk replaces them:
  - `Chunk::entry_level_external_module_idx`: the externals that this chunk re-exports at entry level.
  - `ChunkGraph::entry_level_star_records`: the records that at least one live entry chunk re-exports at entry level.
  - `ChunkGraph::entry_level_star_records_needing_chunk_import`: the subset of entry-level star records reachable from a non-reexporting entry without crossing a live chunk that already re-exports that external at entry level.

  No import record stores the fact. The old `ImportRecordMeta::EntryLevelExternal` flag was global, and nothing cleared it. But rolldown rendered the re-exports per chunk. Thus the readers of the flag and the readers of the chunk list could disagree.

## Trade-offs

- **Redundant loads on shared non-flattening paths.** When a module is reached both via `export *` from entry `a` and via `import` from entry `b`, both `a` and the shared chunk import the external. Module caching makes this harmless while keeping entry `b` working (#11092).
- **Eager under strict execution order.** As for every external, the chunk-level import loads at chunk load, even when the importer's body is wrapped.

## Rejected alternatives

- **Skip the import when every entry chunk in `chunk.bits` re-exports the external.** Chunk bits under-count loaders (a manual group takes its first module's bits, an order-wrap implementation chunk copies its entry's bits). Checking exact module-graph reachability from every entry in `self.link_output.entries` avoids that pitfall.
- **Keep a per-record flag.** See the principle "Entry level is a fact about a chunk" above.

## Related

- [implementation.md](./implementation.md) — the implementation of these principles
- `../code-splitting/implementation.md` — the place where the walk runs, and the runtime sweep that uses its result
