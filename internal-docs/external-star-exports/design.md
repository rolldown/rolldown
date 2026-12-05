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

- **Entry level is a fact about a chunk.** One walk computes the two facts below, and each new walk replaces both:
  - `Chunk::entry_level_external_module_idx`: the externals that this chunk re-exports at entry level.
  - `ChunkGraph::entry_level_star_records`: the records that at least one live entry chunk re-exports at entry level.

  No import record stores the fact. The old `ImportRecordMeta::EntryLevelExternal` flag was global, and nothing cleared it. But rolldown rendered the re-exports per chunk. Thus the readers of the flag and the readers of the chunk list could disagree.

- **Printers upgrade in place.** An entry-level external is part of the chunk imports. The printers upgrade its import where the import is:
  - ESM prints `export * from` in the place of the bare import, and hoists namespace-rendered `import * as` declarations into their `static_imports` slot.
  - CJS, IIFE, and UMD bind the external in the import section (also when `moduleSideEffects` is `false`). They merge its keys in the exports section in import order.

  The old printers caused two bugs:
  - ESM printed the re-export after all imports. This changed the evaluation order (`import "ext2"; export * from "ext1"`).
  - CJS printed the `require` next to the merge. Thus the `require` ran after the body, and the code could skip the binding (`ReferenceError`).

- **Entries preserve their own external order.** When an imported chunk (another entry, a shared/manual chunk, or a split facade host) evaluates side-effectful externals out of an entry's native DFS order, the entry ranks empty facade direct imports first and inserts each out-of-order external right before the earliest conflicting top-level import slot (keeping earlier setup chunks ahead of it). In CommonJS, when an entry has top-level externals that natively follow a same-chunk body `__reExport(ns, require(...))` merge, those `require()` statements are deferred right after that anchor module so earlier bundled setup modules stay ahead of both externals.

## Rejected alternatives

- **Keep a per-record flag.** See the principle "Entry level is a fact about a chunk" above.

## Related

- [implementation.md](./implementation.md) — the implementation of these principles
- `../code-splitting/implementation.md` — the place where the walk runs, and the runtime sweep that uses its result
