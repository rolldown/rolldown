# Manual Code Splitting

## Summary

Manual code splitting lets users define chunk boundaries via `manualCodeSplitting.groups`. Each group has a `name`, a `test` pattern to match modules, and optional size/priority controls. Matched modules (and optionally their dependencies) are pulled into dedicated chunks instead of being split by the automatic algorithm.

## Important features

### JavaScript module information cache

All dynamic group-name callbacks in one manual splitting pass share a `ChunkingContextImpl`. It caches complete JavaScript `ModuleInfo` objects by module ID after their first native lookup. Scanning has completed before this pass, so dependency arrays and entry flags are stable. `meta` retains its shared JavaScript reference, `moduleSideEffects` reads and writes the value that Rust keeps for `getModuleInfo`, with one binding call each time (see [cache/implementation.md](../cache/implementation.md)), and `code` remains a lazy getter.

The binding supplies a private `internalInvalidateModuleInfoCache` callback on the manual splitting options. `apply_manual_code_splitting` invokes it after `split` returns, including errors. If both splitting and invalidation fail, the splitting error takes precedence. The callback drops the cache and disables caching on retained contexts; `moduleSideEffects` still reads and writes the value in Rust. The next splitting pass creates a fresh context. The plugin-context API and graph construction do not use this cache.

### `entriesAware`

When `entriesAware: true`, a group's modules are further split by **which entry points can reach them**. This produces per-entry-set chunks instead of one monolithic group chunk.

#### How it works

Each module has a **bitset** representing which entries can reach it. After collecting all modules into the group, we split them into subgroups by their bitset pattern:

```
Given: 3 entries (A, B, C) and a group matching shared-*.js

Module reachability:
  shared-abc.js  →  bits = {A, B, C}   (all entries)
  shared-ab.js   →  bits = {A, B}      (entries A and B)
  shared-a.js    →  bits = {A}         (entry A only)

Step 1: Build one flat group with all matching modules

  ┌─────────────────────────────────────────┐
  │ vendor group (flat)                     │
  │  shared-abc.js  shared-ab.js  shared-a  │
  └─────────────────────────────────────────┘

Step 2: Split by bitset → subgroups

  ┌──────────────────┐  ┌──────────────────┐  ┌──────────────────┐
  │ bits = {A, B, C} │  │ bits = {A, B}    │  │ bits = {A}       │
  │ shared-abc.js    │  │ shared-ab.js     │  │ shared-a.js      │
  └──────────────────┘  └──────────────────┘  └──────────────────┘

Step 3: Each subgroup → chunk

  vendor~entry-a~entry-b~entry-c.js   (loaded by all)
  vendor~entry-a~entry-b.js           (loaded by A and B only)
  vendor~entry-a.js                   (loaded by A only)
```

Entry A loads all three vendor chunks. Entry B loads the first two. Entry C loads only the first. Each entry only downloads what it actually needs.

A `/` in an entry name becomes `_` in the chunk name, so entries `pages/a` and `pages/b` give `vendor~pages_a~pages_b.js` and not a file in nested directories. A `/` in the group name stays.

#### Why flat-then-split matters

The split must happen **after** collecting all modules into a flat group. If subgroups are created during the build phase (per module's own bits), `includeDependenciesRecursively` adds shared dependencies to each subgroup independently:

```
BAD: subgroups during build (dependencies duplicated)

  lib-a.js (bits={A}) matches → subgroup {A}
    └─ deps: shared-dep.js added to subgroup {A}

  lib-b.js (bits={B}) matches → subgroup {B}
    └─ deps: shared-dep.js added to subgroup {B}  ← DUPLICATE

  subgroup {A} = [lib-a, shared-dep]  size: 150
  subgroup {B} = [lib-b, shared-dep]  size: 150
                          ^^^^^^^^^^
                    counted twice → inflated sizes

GOOD: flat group first, split after

  flat group = [lib-a, lib-b, shared-dep]   (each module once)

  split by bits:
    {A}     → [lib-a]       size: 30
    {B}     → [lib-b]       size: 30
    {A, B}  → [shared-dep]  size: 100   ← counted once, correct size
```

Inflated sizes break `entriesAwareMergeThreshold` — subgroups that should merge (because they're actually small) appear too large.

#### `entriesAwareMergeThreshold`

For groups containing deferred modules, the splitter checks the load dependencies between the merged subgroups. If they form a cycle, it keeps the original entry sets. Otherwise an entry can load one of its own importers, which reads an uninitialized binding even when the runtime helpers are in a separate chunk.

Splitting by bitset can produce many tiny subgroups. `entriesAwareMergeThreshold` merges subgroups below a size threshold into their nearest neighbor (by bitset similarity):

```
Before merge (threshold = 50):
  {A}     → [lib-a]       size: 30  ← below threshold
  {B}     → [lib-b]       size: 30  ← below threshold
  {A, B}  → [shared-dep]  size: 100

Merge: lib-a (30 < 50) merges into {A, B} (smallest symmetric difference)
Merge: lib-b (30 < 50) merges into {A, B}

After merge:
  {A, B}  → [lib-a, lib-b, shared-dep]  size: 160
```

The merge algorithm uses a min-heap to process smallest subgroups first. For each candidate, it finds the best target by minimizing **symmetric difference** of bitsets (prefer similar entry-point patterns), with size as tiebreaker. Both candidate and target ties are finally resolved by subgroup key. When merging is enabled, the group's modules are sorted by execution order before assigning subgroup keys, so module loading order cannot affect merge decisions. Sorting is limited to the group's modules and skipped when the merge threshold is disabled.

### `maxSize`

When a group exceeds `maxSize`, `GroupPlanner::try_split_oversized_group` skips lexical cuts that would create bidirectional static dependencies across the split chunks (using `load_dependencies`, plus `dependencies` under `strictExecutionOrder`). If no lexical cut is both acyclic and within `minSize`, it condenses SCCs with `tarjan_scc` (keeping source cycles intact) and splits along a deterministic lexically-guided topological order (dependency-first, then importer-first); a single SCC stays unsplit.

## Related

- [code-splitting.md](../code-splitting/implementation.md) — automatic code splitting
