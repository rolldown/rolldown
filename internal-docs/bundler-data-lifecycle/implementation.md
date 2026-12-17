# Bundler Data Lifecycle

## Summary

Rolldown data falls into two lifecycle tiers: **bundler-level** (lives across all builds) and **bundle-level** (scoped to a single build). Getting this wrong causes real bugs — lost plugin state between HMR rebuilds, unnecessary `ScanStageCache` materialization on non-incremental watch builds, mixed module metadata across full rebuilds. This doc defines which data belongs where and why.

## Background

The original design had `RolldownBuild` create a new `Bundler` for every `generate()`/`write()` call. This meant every build was a fully independent session — no shared state, no reuse. That's fine for one-shot builds, but makes incremental builds, HMR, and watch mode either impossible or fragile. The refactoring (rolldown/rolldown#6877 through rolldown/rolldown#6896) introduced the `BundleFactory`/`Bundle` split and `PluginDriverFactory` to give each piece of data a clear owner and lifetime.

## The Two Tiers

```
Bundler (long-lived)
  ├── BundleFactory (created once)
  │     ├── PluginDriverFactory
  │     ├── SharedResolver
  │     ├── SharedOptions
  │     ├── SharedFileEmitter
  │     ├── module_infos_for_incremental_build     ─┐
  │     └── transform_dependencies_for_incremental_build ─┤ shared via Arc with PluginDriver
  │
  ├── ScanStageCache (moves in/out of Bundle per build)
  │     ├── snapshot (NormalizedScanStageOutput)
  │     ├── module_id_to_idx
  │     ├── importers
  │     ├── modules_with_changed_importers
  │     ├── pending_rescans
  │     ├── deleted_paths
  │     ├── barrel_state
  │     ├── module_idx_by_abs_path
  │     └── module_idx_by_stable_id
  │
  ├── lost_hmr_update
  │
  └── Session (devtools tracing)

Bundle (per-build, consumed after use)
  ├── PluginDriver (fresh instance, created by PluginDriverFactory)
  │     ├── plugins / contexts (fresh)
  │     ├── watch_files (fresh)
  │     ├── module_infos (Arc → bundler-level)
  │     └── transform_dependencies (Arc → bundler-level)
  ├── warnings
  └── bundle_span
```

### Tier 1: Bundler-Level (Persistent)

Data that survives across all builds. It is either immutable configuration or incrementally-maintained shared state.

| Data                                           | Why bundler-level                                                                                                                                                                                                                                                                                        |
| ---------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SharedOptions`                                | Immutable config. No reason to recreate.                                                                                                                                                                                                                                                                 |
| `SharedResolver`                               | Expensive to construct; the resolver's internal cache improves rebuild speed.                                                                                                                                                                                                                            |
| `SharedFileEmitter`                            | File emission state must be consistent across builds (e.g. emitted asset dedup).                                                                                                                                                                                                                         |
| `PluginDriverFactory`                          | Plugin definitions don't change between builds. Only the per-build plugin _instances_ and _contexts_ do.                                                                                                                                                                                                 |
| `module_infos_for_incremental_build`           | Plugin-populated module metadata (via `this.getModuleInfo`). Must survive across incremental builds so plugins can query modules they didn't re-process.                                                                                                                                                 |
| `transform_dependencies_for_incremental_build` | `addWatchFile()` dependencies from plugins. Critical for HMR invalidation — must persist so the HMR stage knows which files affect which modules.                                                                                                                                                        |
| `ScanStageCache`                               | Module graph snapshot, module index maps, barrel state. Makes incremental builds possible — on `IncrementalBuild`, only changed modules are re-scanned and merged via `ScanStageCache::merge()`. Temporarily moved into `Bundle` during a build, then moved back (see "ScanStageCache Ownership" below). |

**Reset rules:** `module_infos` and `transform_dependencies` are reset to fresh `Arc::default()` on `FullBuild` and `IncrementalFullBuild` (via `BundleFactory::create_bundle`). They are preserved across `IncrementalBuild`.

**Resolver cache at close:** `ClassicBundler::close()` (`rolldown()`) clears the resolver cache on the deferred-drop worker after `closeBundle`, since no later build uses it. A hook's `BindingNormalizedOptions` that JS has not collected yet keeps the options, and the options keep a tsconfig resolver that shares the same cache. Without the clear, the JS thread frees the cache when V8 finalizes that object. When plugin contexts still kept the resolver, that free happened at CLI exit and took about 9 ms on a 25k-module build.

### Tier 2: Bundle-Level (Per-Build)

Data created fresh for each build and discarded (or consumed) when the build completes.

| Data              | Why bundle-level                                                                                                                                          |
| ----------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `PluginDriver`    | Plugin hooks carry per-build state (e.g. accumulated `watch_files`, per-module transform context). A stale driver from a previous build would leak state. |
| `watch_files`     | The set of files a build touched. Must be fresh — a file no longer imported shouldn't trigger rebuilds.                                                   |
| `warnings`        | Diagnostics are per-build output.                                                                                                                         |
| `bundle_span`     | Tracing span for this specific build.                                                                                                                     |
| Plugin `contexts` | `PluginContext` instances carry per-build references (resolver, file emitter handles).                                                                    |

### ScanStageCache Ownership

`ScanStageCache` is bundler-level data, but bundles need mutable access to it during a build. This is handled by temporarily moving it out of `Bundler` into `Bundle`, then moving it back. Managed by `with_cached_bundle_experimental`:

```
Bundler.cache (ScanStageCache) ──(move)──> Bundle.cache (temporary holder) ──(build)──> Bundle.cache ──(move)──> Bundler.cache
```

| `ScanStageCache` field           | Purpose                                                                                       |
| -------------------------------- | --------------------------------------------------------------------------------------------- |
| `snapshot`                       | Full module graph (modules, ASTs, symbols, entries)                                           |
| `module_id_to_idx`               | Module ID to index lookup                                                                     |
| `importers`                      | Reverse dependency graph                                                                      |
| `modules_with_changed_importers` | Modules whose `importers` records a partial scan mutated; drained by `merge`                  |
| `pending_rescans`                | Work queue: files of an aborted (and reverted) partial scan; retried by the next partial scan |
| `deleted_paths`                  | Files a delete removed; updates and rebuilds skip their modules                               |
| `barrel_state`                   | Barrel export optimization state                                                              |
| `module_idx_by_abs_path`         | Path-based lookup for watcher                                                                 |
| `module_idx_by_stable_id`        | Stable ID lookup for HMR                                                                      |

`Bundler::lost_hmr_update` lives next to the cache, not in it. An HMR update
sets it before it merges its rescan into the graph, and sets it back after
the last step that can fail. A lazy compile and a partial rebuild set it too
(see "Files that no entry reaches"). A lazy compile can do so after a task
decided not to reload. A full build of that task clears the flag, so `BundlingTask::rebuild` marks it again, and
the next task reloads every client. If the update fails in between, no client
heard of an edit that the graph already has, and the next update would not
list it. The
dev engine then reloads every client and runs a full build instead of the
next task, whatever its kind (`BundlingTask::run_inner`). It lives outside
the cache because a full scan drops the whole `ScanStageCache`
(`ModuleLoader::new`), even when the scan fails.

A successful full build clears it (`Bundler::incremental_bundle`). The task
that started that build has already sent every client a `FullReload`, and
Vite holds that reload until a build succeeds. So the tabs reload onto the
new output, which has the lost edit. If the full build fails, Vite keeps
the reload pending and the flag stays set, so the next task sends the
reload again, and the tabs reload after the first build that succeeds.

The check covers `FullBuild` tasks too. After a failed full build, a file
change queues a `FullBuild` (`FullBuildFailed` in `BundleCoordinator`). Vite
does not reload after that build unless a reload is pending, so without the
engine's `FullReload` the tabs would keep the code from before the lost
edit. A `FullBuild` has no changed files, and Vite ignores an update whose
`changedFiles` is empty, so the engine sends `["*"]` instead. `"*"` is not a
path. It is a workaround until Vite delivers a `FullReload` with no changed
files.

`Bundler::hmr_render_cache` also lives next to the cache. It keeps rendered
HMR factories, keyed by each module's stamp (see
[hmr/design.md](../hmr/design.md), "Render cache"). A build stamps nothing, so
`Bundler::incremental_bundle` updates it before the scan
(`forget_rendered_factories`): a full scan clears it, and a partial scan drops
the factories of its changed paths and of both queues of failed scans
(`pending_rescans`, `pending_build_rescans`). After a partial scan,
`after_marked_modules_refetch` drops the factories of the modules of
`fetch_when_reached` that the scan fetched again (see "Files that no entry
reaches").

### Cache integrity on a failed build

`ScanStageCache` must survive a _failed_ build whole, not just a successful one
— otherwise the next HMR/incremental build reads a broken cache and panics. The
invariant is: **between builds, `Bundler::cache` is always whole** — a `snapshot`
that is `Some` has a `symbol_ref_db` with real scoping.

A build mutates the cache through several non-atomic "tear → repair" steps. An
early `?` return landing between a tear and its repair used to leave the cache
permanently broken:

| Step               | Tear                                                                                        | Repair                                                                    |
| ------------------ | ------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| Ownership          | `with_cached_bundle` `mem::take`s `Bundler::cache`, leaving `default()` (`snapshot: None`)  | moves `Bundle::cache` back into `Bundler`                                 |
| Scoping            | `create_output` / `make_copy` clone `symbol_ref_db` _without_ scoping (a perf optimization) | `merge_immutable_fields_for_cache` reinstates scoping from the link stage |
| Side-effect writes | `ScanStageCache::apply_module_side_effects_overrides` `take`s the snapshot out              | `set_snapshot` puts it back                                               |

Once a large native build has instantiated its chunks, each module's linking metadata and statement table have had their last reader. Rayon frees them while `renderChunk` hooks and chunk minification run. A non-incremental build releases its symbol scopes in that job too. An incremental build keeps the scopes through generation so it can restore the scan cache even when a render hook fails. Small builds use the ordinary end-of-generation cleanup path.

The scan graph and plugin `ModuleInfo` snapshots share immutable slices of dependency IDs. Outgoing IDs keep the order of first import. Incoming IDs are sorted and deduplicated when the scan rebuilds the importer lists. A rebuild replaces the slices and keeps the separate module-index sets used for graph traversal. Full scans rebuild and publish incoming lists in parallel after every `moduleParsed` hook finishes. Dependency resolution updates the published snapshot’s outgoing lists using copy-on-write, so an earlier reader keeps its original view. Full scans with lazy barrel disabled can also update just the incoming lists and entry flag. Partial scans and lazy barrels rebuild the snapshot from the final import records. A plugin that retains its context may keep the module-info map after the build closes. Only its last owner releases the map. For large native graphs, the caller and up to three scoped helpers free disjoint shards, so a JavaScript finalizer can complete independently of other builds on Rayon.

Each repair therefore runs **unconditionally**:

- `with_cached_bundle` moves the cache back on every outcome — it never `?`-bails.
- `bundle_up` runs `merge_immutable_fields_for_cache` right after the link
  stage, _before_ the fallible `generate_bundle` / filename-check /
  `invalidate_js_side_cache` steps.
- `apply_module_side_effects_overrides` restores the snapshot before propagating an error.
- `scan_modules` runs `repair_cache_after_failed_build` when the build fails between updating the cache and `bundle_up`, in `apply_module_side_effects_overrides`, in `buildEnd`, or when the writes are applied again after `buildEnd`. After a partial scan it moves the scan output's `symbol_ref_db`, which `create_output` took out of the cache together with the scoping, back into the snapshot. After a full scan it empties the cache, so the next build is a full one. A full build that fails in `apply_module_side_effects_overrides` commits no snapshot in the first place.

A failed scan must also not leave the cache _out of sync_. Task results are
applied as they arrive, so an aborted partial scan has already flipped
re-scanned modules to `Seen` in `module_id_to_idx`, and may have mutated the
`importers` edge list for completed tasks and allocated indices for newly
discovered modules, while the snapshot never receives any of it (`merge` does
not run on the error path). Splicing the next partial scan onto that state
would serve stale module code silently and shift new module indices away from
their snapshot positions.

`ModuleLoader::revert_partial_scan` therefore restores the pre-scan state on
every abort. The snapshot is never touched by a scan, so it acts as the clean
master copy everything else is recovered from:

- existing `module_id_to_idx` entries end the scan at their pre-scan values
  (`Seen` -> `Invalidate` -> `Seen`); only the keys inserted for newly
  discovered modules are removed. The modules of
  `ScanStageCache::fetch_when_reached` end at `Invalidate` (see below);
- the `importers` edge list is re-derived from the snapshot
  (`ScanStageCache::derive_importers_from_snapshot`), since every edge is a
  resolved import record of some module;
- `modules_with_changed_importers` is cleared, `barrel_state` is restored
  from an upfront clone (taken only when lazy barrel is enabled);
- `transform_dependencies` entries of the newly allocated (and now freed)
  module indices are dropped, so a later module reusing an index does not
  inherit them;
- the scanned files go into `ScanStageCache::pending_rescans`, a work queue
  the next partial scan drains, so their errors keep surfacing until the
  files are fixed. Only files the graph still needs are queued
  (`ScanStageCache::still_needed`): configured entries, and files that an
  entry, configured or emitted, still reaches on the freshest edge state,
  but never a deleted file (see "Delete handling" in
  [dev-engine/implementation.md](../dev-engine/implementation.md)). The check
  walks the imports once for each failed scan. A broken file that no entry
  reaches is not queued: its retry would fail every later build that a
  fresh build of the same tree would pass. A lazy compile's scan
  (`ModuleLoader::set_retry_pending_rescans(false)`) takes from the queue
  only the proxy it fetches, and on failure adds that proxy back next to the
  files that were already queued, unless the route's file is deleted (see
  [lazy-compilation/design.md](../lazy-compilation/design.md#6-repeat-visits));
- a file that is not queued because no entry reaches it, and every module
  above it, go into `ScanStageCache::fetch_when_reached`
  (`ScanStageCache::mark_fetch_when_reached`). A deleted module is left out:
  an event fetches it when its file comes back. The code of these modules in
  the graph can be older than their files, so they stay
  `VisitState::Invalidate`. A later scan that resolves an import to one of
  them fetches it again (`ModuleLoader::try_spawn_new_task`; see "Files that
  no entry reaches" below).

Two consumers depend on the contents of `pending_rescans`:

- `HmrStage::compute_hmr_update` folds the pending files into its stale and
  changed sets, so an edit that was rolled back by a failed scan reaches the
  clients' pushes once the retry succeeds
  (not only the server-side graph);
- error enrichment (`trace_import_chain_from_modules`) runs **before** the
  revert, while the failed scan's modules still exist in `module_id_to_idx`
  and the live edge list.

A build that fails after its scan updated the cache has merged the scanned modules, so a later build would not fetch them again, and an error that depends on fetching them would not come back: a problem a plugin collects while transforming and reports in `buildEnd`, for example. `repair_cache_after_failed_build` therefore queues the files the scan fetched in `ScanStageCache::pending_build_rescans`, again only those the graph still needs (`ScanStageCache::still_needed`), and every build fetches them again, through `pending_rescans`, until one gets through its scan. It marks the other files like a failed scan does. A file deleted since then is dropped instead. HMR updates leave that queue alone, because they do not run `buildEnd`.

The invariant this buys: **between builds the cache is either empty or a
valid graph any partial scan can build on.** The cache is empty (`snapshot`
is `None`) in three cases:

- a fresh bundler;
- a full build that failed after its scan took the graph out of the cache
  and before `bundle_up` (a full scan drops the cache in `ModuleLoader::new`,
  and `repair_cache_after_failed_build` empties it). A full build that fails
  earlier, in `invalidate_js_side_cache` (`Bundler::with_cached_bundle`),
  keeps the snapshot;
- a full build whose output warnings `on_log` turned into an error
  (`Bundler::reset_cache_after_failed_full_build`, called by the dev engine's
  `BundlingTask::rebuild`).

Any other full build that fails after `bundle_up` (`renderChunk` or
`generateBundle` throws, for example) keeps the snapshot it committed.

`Bundler::incremental_bundle` picks the scan mode from that property alone
(`has_snapshot`). The HMR stage checks the same property before it reads the
graph:

- `HmrStage::compute_hmr_update_for_file_changes` returns a `FullReload` for
  every client, and the next build is a full one. Without the check, a change
  of an `addWatchFile` file would panic. `transform_dependencies` lives in the
  plugin driver, not in the cache. A full build resets it only when the next
  bundle is created (`BundleFactory::create_bundle`), so the failed build
  itself registers its entries, and emptying the cache does not remove them.
  They map the file to modules of the failed build's graph, which is gone.
  The dev engine does not reach this check: `BundlingTask::run_inner` turns an
  HMR task with no snapshot into a full build first (see
  [dev-engine](../dev-engine/implementation.md), §9b).
- `HmrStage::render_patch` answers `Reload`, for an update and for a lazy
  route: the graph the client would pull from is gone.

No other consumer needs to reason about failed builds.

**Why keep a cache from a failed build at all?** Committing a _torn_ cache is
worse than dropping it: an empty snapshot panics the next `get_snapshot()`, and
torn scoping makes `oxc_semantic` index out of bounds during the next link. A
whole-but-slightly-stale cache is recoverable; a broken one is not. The recovery
`BundleMode` is `IncrementalFullBuild` (see the table below) — it re-scans
everything, but still relies on the cache being structurally valid to merge into.

**Presence is not freshness.** Restoring the snapshot guarantees it is _present_
and _structurally valid_ — not that every field is current. `apply_module_side_effects_overrides`
(per-module side-effect re-analysis) is deliberately **best-effort**: a module
that fails to re-analyze is skipped — it keeps its prior `side_effects` — its
error is collected, and the remaining modules are still updated. So a failed
build can leave a module with stale `side_effects`. That is safe _only_ because
`side_effects` is an independent per-module field with no cross-module invariant:
a stale value is still a valid value, and the next successful build updates it again.
The general rule for a torn-window repair: restore a _structurally consistent_
cache; where content freshness can't be guaranteed under partial failure,
confine the staleness to fields that are safe to be stale.

### Files that no entry reaches

A file that a failed build does not queue keeps the code of its last
successful scan in the graph. `ScanStageCache::fetch_when_reached` makes sure
that this code is not used again without a new fetch: a scan that resolves an
import to a marked module fetches it again. So an import that comes back
fetches the chain down to the broken file, and its error comes back. Example:
`main.js` imports `a.js`, `a.js` imports `b.js`, and `b.js` is broken, so it
waits in `pending_rescans`.

```mermaid
flowchart LR
  main["main.js (entry)"] -. "import removed, then added back" .-> a["a.js (marked)"]
  a --> b["b.js (broken, marked)"]
```

1. An edit removes the import of `a.js`. The update retries `b.js` and fails
   once. No entry reaches `b.js` any more, so `b.js` is not queued, and
   `a.js` and `b.js` are marked. Later updates work, as a fresh build does.
2. An edit adds the import back. The scan meets `a.js` as `Invalidate` and
   fetches it, then `b.js`, so the update reports the error of `b.js` again.
   The edited `main.js` is queued, so every later update reports the error
   too, until `b.js` is fixed.

`ScanStageCache::merge` removes the modules that a scan fetched from
`fetch_when_reached`. The HMR stage counts them as changed, so a patch carries
their code, unless their output is the same (see steps 5 "Unchanged-output
suppression" and 6 "Refetch" of "Inside `compute_hmr_update_for_file_changes`"
in [dev-engine/implementation.md](../dev-engine/implementation.md)). Limits:

- A module fetched this way skips the resets that a changed module gets before
  its scan: the module options from its hooks (`module_side_effects_overrides`,
  `reset_js_module_options`) and `refresh_package_json`. No event changed its
  file since its last fetch, so its hooks see the same input, and the import
  that reaches it gives a fresh resolution. `ModuleLoader::fetch_modules` still
  drops the `barrel_infos` and the `this.load` state of every marked module.
  It does this before any task starts, because a reset after a `this.load`
  call would drop the call's waiter.
- A lazy pull scans a route whose target is marked, as it scans a route whose
  target is not in the graph (the `to_scan` filter in
  `HmrStage::render_patch`). The graph's copy of a marked target can be older
  than its file.
- A lazy pull that fetches a marked module again renders the module before
  and after the fetch (`HmrStage::scan_lazy_routes`). When the code changed,
  the pull counts as a lost HMR update (`Bundler::lost_hmr_update`), so every
  client reloads through the next full build. A tab that already ran the
  module cannot get the new code from a payload: the fetch does not move the
  module's stamp, so no payload carries the module again to a tab that holds
  it. The runtime also keeps the exports of the first run (`initModule` in
  `crates/rolldown_plugin_hmr/src/runtime/runtime-extra-dev-common.js`). The
  pull gets new code only after a change that no successful scan brought into
  the graph. Examples: the missing import of a marked broken file is created;
  an edit of a marked module comes in an update that fails on another file,
  so the revert marks the module again; a `hotUpdate` hook kept the edit out
  of the update; the visit comes after a save and before its watch event
  runs. The visiting tab still runs the route once before the reload
  arrives. A tab that never held the module reloads too.
- The reload comes with a full build. When another reached file is broken at
  that time, the full build fails and empties the cache, so every lazy visit
  fails with "the last full build failed" until that file is fixed. Any lost
  HMR update works this way.
- A rebuild usually fetches a marked module only after the HMR stage of its
  task fetched it. In rare cases a rebuild fetches one on its own: a
  `hotUpdate` hook kept the edited file out of the HMR stage, the HMR stage
  failed before its fetch, a save landed between the HMR stage and the
  rebuild, or a file that a partial rebuild retries imports it. A rebuild
  retries the files of `pending_build_rescans`, and the files of
  `pending_rescans` when no HMR stage ran before it (for example the proxy
  of a failed visit). No patch carries the new code then. So
  `Bundler::incremental_bundle` records the graph's source of each marked
  module before a partial scan (`record_marked_modules`), and compares it
  with the graph's after the build (`after_marked_modules_refetch`).
  When a source changed, the rebuild counts a lost HMR update, and the next
  task reloads every client through a full build. With a save in the window,
  the save queues that task. Otherwise the reload waits for the next task of
  any kind, which a pull also queues (see "Costs and gaps" of
  "Pulls before the rebuild" in
  [dev-engine/implementation.md](../dev-engine/implementation.md)).
- The HMR stage, a lazy pull and a partial rebuild each keep the stamp of a
  marked module they fetch again, unless the HMR stage finds that its code
  changed. So each of them drops the kept HMR factory of every marked module
  it fetched again (see [hmr/design.md](../hmr/design.md), "Render cache").
  Otherwise a pull could carry the factory of the graph's old copy.
- An edit of a module that no entry reaches fetches it, as before. When it
  imports a marked broken file, that update fetches the file and fails once,
  although a fresh build would not load either file. The failed scan marks
  both again.
- A visit of a lazy route whose proxy is marked, and whose target is in the
  graph and not marked, serves the graph's copy without a scan
  (`HmrStage::render_patch`). That copy is current: a failed build leaves old
  code only in the files it fetched, and `ScanStageCache::still_needed` queues
  each of them in `pending_rescans`, so the next update fetches it again, or
  marks it. Marks go up the importers, not down, so the mark of the proxy does
  not reach the target that it imports. Only a tab that runs old code visits
  such a route: when an import of the route comes back, the HMR update fetches
  the proxy and the route first.

Tests in `crates/rolldown_dev/src/dev_engine.rs`:
`dropped_file_reports_its_error_when_its_import_comes_back`,
`dropped_file_fetched_again_is_patched`,
`lazy_compile_reloads_when_a_marked_module_changed`,
`lazy_compile_keeps_clients_when_a_marked_module_is_unchanged`,
`a_marked_module_that_only_the_rebuild_fetches_again_reloads_the_clients`,
`lazy_pull_of_a_marked_target_scans_and_reloads`,
`a_lazy_scan_drops_the_cached_factory_of_a_marked_module_it_fetches_again`,
`an_update_drops_the_cached_factory_of_a_marked_module_it_fetches_again` and
`a_build_drops_the_cached_factory_of_a_marked_module_it_fetches_again`.

## BundleMode

`BundleMode` makes the three incremental states explicit. Before this enum, the code used `ScanMode` + `is_incremental_build_enabled` combinations that were ambiguous and bug-prone.

```rust
pub enum BundleMode {
    FullBuild,              // Fresh ScanStageCache for this build; discard it afterward.
    IncrementalFullBuild,   // Fresh ScanStageCache for this build; retain it for later incremental builds.
    IncrementalBuild,       // Reuse existing ScanStageCache; only rescan changed files.
}
```

| Mode                   | `ScanStageCache` in | `ScanStageCache` out | Shared state reset | Use case                                                                        |
| ---------------------- | ------------------- | -------------------- | ------------------ | ------------------------------------------------------------------------------- |
| `FullBuild`            | None                | Discarded            | Yes                | One-shot build, non-incremental watch                                           |
| `IncrementalFullBuild` | Fresh               | Saved                | Yes                | First build with `incremental: true`, or dev-mode recovery after a failed build |
| `IncrementalBuild`     | Existing            | Updated              | No                 | Subsequent builds with `incremental: true`                                      |

**Key distinction:** `IncrementalFullBuild` vs `FullBuild` — both do a full scan, but `IncrementalFullBuild` retains the resulting `ScanStageCache` for later incremental builds. Without this distinction, watch mode with `incremental: false` was silently paying the cost of materializing and retaining scan-stage state on every rebuild for no benefit.

## PluginDriverFactory

The `PluginDriverFactory` is what makes the bundler-level / bundle-level split work for plugins. It holds the plugin _definitions_ (bundler-level) and produces fresh `PluginDriver` _instances_ (bundle-level) for each build.

The factory also owns the `Arc`s for `module_infos` and `transform_dependencies`. When it creates a `PluginDriver`, it clones these Arcs into the driver. This means:

- Each bundle's `PluginDriver` writes into the **same** underlying `module_infos` map (for incremental builds)
- On full builds, the factory replaces its Arcs with fresh ones before creating the driver, so previous data is dropped

This is what fixed the bug where `this.getModuleInfo()` returned nothing on the second HMR rebuild — the old code created entirely new plugin contexts with no connection to the previous build's module info.

## Normalized options objects

**Rule:** the options objects that hooks get (`NormalizedInputOptionsImpl`, `NormalizedOutputOptionsImpl`) hold plain values, not the native `BindingNormalizedOptions`. Their constructors read every `@lazyProp` getter once, then set `inner` to `null` rather than delete it, so `Object.keys()` and `{...options}` keep the same keys.

**Why:** `BindingNormalizedOptions` owns an `Arc<NormalizedBundlerOptions>`, and the options own the JS option functions (`onLog`, `invalidateJsSideCache`, and user functions such as `external`). Each of those functions is held by a napi threadsafe function, which is a GC root. Three of them, `invalidateJsSideCache`, `resetJsModuleOptions` and `createJsModuleOptions`, are always passed and capture `PluginContextData`, which caches the options objects and the plugins. An options object that kept the native object would close a loop the GC cannot see:

```
GC root → option function → PluginContextData → options object → BindingNormalizedOptions → Arc<options> → GC root
```

That loop would keep every plugin of a build alive (rolldown/rolldown#11444). The release at `close()` removes the root of the loop (see [JS callback lifetime](#js-callback-lifetime)). But a build that the user never closes would keep its plugins alive forever. With plain values there is no loop: once the build object and the per-hook native objects are garbage, the options drop, the threadsafe functions are released, and a later GC frees the plugins.

**Test:** `packages/rolldown/tests/build-api/normalized-options.test.ts` checks the rule with a heap query.

A plugin that keeps `this` does not close the loop either. The plugin context owns the options (`NativePluginContextImpl.options` in `crates/rolldown_plugin/src/plugin_context/native_plugin_context.rs`), but `BindingPluginContext` holds the plugin context weakly (see [Build data that hooks get](#build-data-that-hooks-get)).

## Build data that hooks get

**Rule:** a native object that JS gets from a build reaches the build's data only through a `Weak`. Data lives as long as its owner: the build until it finishes, or an output that the build returned while JS keeps it. A use after that throws `This plugin context or build data can no longer be used because its build has finished` (code `Closing`, `build_finished` in `crates/rolldown_binding/src/types/build_scope.rs`). So the GC of the JS engine never decides when build data dies, on any target. On wasm this matters most: the GC does not see Wasm memory, a host such as workerd may not collect between requests, and Wasm memory never shrinks.

**The build scope:** `BuildScope` (`crates/rolldown_common/src/types/build_scope.rs`) is one per build. The build's `PluginContextMeta` holds the only strong reference, and the plugin driver keeps the meta, also for a build without plugins. A plugin context and a chunking context that JS keeps hold a `Weak` to it, and work while `BuildScope::is_live` is true. `BuildScope::retain` keeps each piece of data that JS gets until the build finishes, once per address. So a rendered chunk that the render stage frees stays readable in a later hook of the same build, and an output that a later hook changes is copied, not changed in place (`update_output_chunk`). That keeps `BindingOutputChunk.getCodeIdentity()` unique for `outputCodeCache` without a strong reference in JS. The scope also maps module ids to numbers for module info (see below).

**When a build finishes:**

- `rolldown()`: when its plugin driver drops, at `close()` or at the next `generate()`/`write()` of the same bundle (`last_bundle_handle`). A build that runs during `close()` keeps its driver until it ends.
- `watch()`: when the next build starts or the watcher closes. A build ends after its own `closeBundle`. When the next build starts, the watcher closes the previous event result on its own task if the user has not (`WatchTask::close_in_background`), so its `closeBundle` hooks run once, and the previous build finishes when its running close ends. As in Rollup, the next build does not wait for that close: a slow `closeBundle`, such as one of a close that Vite starts in `BUNDLE_END` and does not await, does not delay it, and a `closeBundle` hook can wait for the next build. The close does not clear the driver state that the next build shares (see [watch mode](../watch-mode/implementation.md#result-close-during-a-rebuild)). A `result.close()` that comes later does nothing. One that comes while a close runs returns at once, as in Rollup, because a `closeBundle` hook may await the close of its own result. An error of a close that the watcher runs (here or at `watcher.close()`) goes to `onLog` as a `PLUGIN_ERROR` warning of the plugin, as the Rollup CLI prints a failed `result.close()` and goes on. It is not an `ERROR` event, which says that a build failed. The `watchChange` hooks before a rebuild still run on the previous build, which has not finished then.
- `dev()`: when the next build starts (`Bundler::with_cached_bundle`) or the engine closes.
- `BundleHandle::finish` calls `PluginDriver::finish`, which calls `PluginContextMeta::finish`: the scope and the other values of the build drop. `close` and `finish` share one atomic state (`CloseState` in `crates/rolldown/src/bundle/bundle_handle.rs`). A `close` sets `CLOSED` and `CLOSING` in one step, and a `finish` that comes while the `closeBundle` hooks run is done by that `close` when they end. A second `close` returns at once, also while the first one runs, because a running `closeBundle` hook may await it. `begin_close` starts a close without awaiting it, so the watcher can finish the build right after it starts the close on its own task.

**What JS gets:**

| Object                                                                                                                              | How it reaches the build                                                                                                                                                               | Readable                                                                           |
| ----------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| `BindingPluginContext`                                                                                                              | `WeakPluginContext`: `Weak`s to the driver's context and to the scope, plus the skipped calls and the cache recorder of a forked one                                                   | until the build finishes                                                           |
| module info                                                                                                                         | a number (`getModuleInfoKey`, or the `moduleParsed` argument) that the scope maps to the module id; each field is read through the plugin context or the chunking context              | until the build finishes                                                           |
| `BindingChunkingContext`                                                                                                            | `WeakChunkingContext`: `Weak`s to the module infos, the side-effect overrides and the scope. A watch or dev bundler keeps the module infos across builds, so the scope is what ends it | until the build finishes                                                           |
| `BindingRenderedChunk` (`renderChunk`, `augmentChunkHash`, `banner`/`footer`/`intro`/`outro` functions), `BindingRenderedChunkMeta` | `Weak` to the retained chunk or map. A rendered chunk also has a `Weak` to its `modules`, an `Arc<Modules>` that the output chunk shares                                               | until the build finishes; `modules` also while an output that shares them is alive |
| the bundle of `generateBundle`/`writeBundle`                                                                                        | `DataRef::Weak` to the retained chunk or asset. Unless a later hook changed it, it is the same data as the output that the build returns                                               | until the build finishes, and while that output is alive                           |
| `BindingTransformPluginContext`                                                                                                     | `Weak<TransformPluginContext>`, which the driver keeps until the module's sourcemap chain changes                                                                                      | until the chain changes (the sourcemap chain errors)                               |
| `BindingModuleInfo` of the dev engine's `moduleGraph.getModuleInfo()`                                                               | its fields are copied when it is made; `code` is read through a `Weak<ModuleInfo>`                                                                                                     | `code` while the engine keeps that version of the module                           |

**Reads:** JS reads each field when it needs it and caches it (`@lazyProp`, the module info's `field`, the getters of `transformToRenderedModule`). So a value read during the build stays readable after it, whatever owns the data. `moduleSideEffects` asks the build on each read, because it can change, and after the build gives the last value it read. Rendered modules (`chunk.modules`) are read by their index in `getModuleKeys()`, so a chunk with many modules creates no native object per module.

**Why the outputs keep the modules:** Vite keeps `chunk.modules` of the first `renderChunk` call of each chunk and returns it as `modules` of the outputs of `build()`, after it closed the bundle (`injectChunkMetadata`). Rendered modules belong to the outputs, so they stay readable while JS keeps the outputs, with no copy. If JS drops the outputs, a read of such a module works until the GC collects the outputs, and throws after that. One Vite edge: with two outputs that give their chunks the same file name pattern (es + cjs), Vite keys its chunk metadata by the preliminary file name, so the chunks of output 2 get the `modules` of output 1 (a Vite bug: they show output 1's data). If JS keeps only the second result and the GC collects the first, an unread `modules[x]` field of output 2 throws; before the build scope it gave the values. Keeping the array that `build()` returns works. Tests: "as Vite reads them" and "stays readable after close()" in `packages/rolldown/tests/retained-build-context.test.ts`.

**Why a number for module info:** on wasm, a string that JS got from Wasm and passes back into Wasm makes emnapi's JS UTF-8 encoder (`lengthBytesUTF8`, `stringToUTF8`) slower for every later string, such as the code that `load` returns. Reading `importedIds` in `moduleParsed` through the module id cost about 15 ms per build of one copy of three.js (371 modules); through the number it costs about 2 ms.

**Outputs that a build returns:** `BindingOutputChunk` and `BindingOutputAsset` own their data (`DataRef::Owned`) on every target, and read a field when JS reads it. On native they tell V8 their size (`trackOutputExternalMemory`, rolldown/rolldown#11655). On wasm their data stays in Wasm memory until the GC collects them: a copy of every output into JS when the build returns made a threaded WASI `rolldown()` that reads nothing up to 11% slower. `build()` returns its outputs to the caller at once, so on wasm it moves the data out with `takeData()` (`RolldownOutputImpl.take`, `packages/rolldown/src/api/build.ts`), one call per output, and the outputs' Wasm memory is free when `build()` returns. It takes them after `close()`: until the build finishes, its scope keeps the outputs that its hooks got, so `takeData()` copied them (with a `generateBundle` hook that reads the bundle, the take of four copies of three.js with maps added 18.8 MiB to the Rust heap; after `close()` it adds 0.1 MiB). `takeData()` moves each field to JS once and frees it in Rust once it is converted. The code and each module's code reach JS with no copy in Rust first; only a module whose code has several pieces is joined, one module at a time. The chunk's map reaches JS as the object that `JSON.parse` of its JSON gives (`BindingSourceMapData`: the same keys in the same order), not as JSON for JS to parse: the build already wrote that JSON once, for the `.map` asset, and writing it again made a map-only build of four copies of three.js grow the Wasm memory by 10.5 MiB. Usually the map does not reach JS at all: when the chunk's `.map` asset still holds the JSON that the render wrote from that map, `chunk.map` parses the asset's string when it is read, so JS keeps the map once (a result of four copies of three.js with maps: 20.2 to 13.0 MiB while `chunk.map` is unread). The chunk keeps a `Weak` to that asset (`OutputChunk::map_asset`, set in `render_chunk_to_assets`), and `takeData(mapAsset)` gets the asset named `sourcemapFileName` and checks that it owns that allocation. A hook that sets `chunk.map` clears the link (`update_output_chunk`), and a hook that changes the asset replaces it with a new allocation. Tests: `packages/rolldown/tests/build-api/take-outputs.test.ts`. `packages/rolldown/src/utils/plain-output-data.ts` gives that plain data the binding methods.

**Asset bytes:** `getSource()` and the plain data give the bytes as a `Buffer` copied once from Wasm memory (`BufferSlice::copy_from`; emnapi keeps no Wasm-side pointer for it). The plain data hands that buffer to the output object without another copy.

**Conversion errors:** every async binding method converts its result to JS when its promise settles. A conversion that throws leaves the exception pending, and a settle while it is pending is refused by Node-API, so the promise never settled. napi-rs takes the exception and rejects with the thrown value itself since napi-rs/napi-rs#3768 (`build-api/conversion-error.test.ts`).

## One context per plugin per build

Each JS plugin has one context per build, as in Rollup. The first hook call of a build gets the context object, and JS keeps it for the plugin (`createPluginContext` in `packages/rolldown/src/plugin/plugin-context.ts`, `args.sharedContext`). `ack()` tells the binding that JS keeps it (`SharedContextSlot` of `JsPlugin`), and later calls pass `null`. The slot holds the context weakly, and its `Weak` keeps the allocation, so no other context can have its address. A context forked for one call (a `resolveId` call that skips plugins, or a call that the persistent cache records) is a new object each time, and JS does not keep it. `load` and `transform` get the context and their own part: the module's index for `addWatchFile`, and the `BindingTransformPluginContext`.

**Why:** a native object per hook call costs a napi wrap and a finalizer, and on wasm its native part waits for the GC. In workerd that was about 250 bytes per call that never came back.

**Not covered:** these native objects are still made per call, and each one's napi wrap waits for the GC: `BindingTransformPluginContext` (per `transform` call); `BindingNormalizedOptions`, `BindingRenderedChunk` and `BindingRenderedChunkMeta` (per call of the chunk hooks); `BindingOutputChunk` and `BindingOutputAsset` (per output per `generateBundle`/`writeBundle` call); a forked `BindingPluginContext`; `BindingChunkingContext` (per call of a `codeSplitting` group `name` function). The same holds for the objects of the outputs that a build returns, after `takeData()` gave up their data. None of them keeps build data. A `Weak` keeps the allocation of its target (not the data the target owns) until the GC collects the object. `BindingNormalizedOptions` keeps the bundler options, which are not build data. On a host that never collects, a build of one copy of three.js with every module behind `import()` (227 chunks), four `renderChunk` and three `generateBundle` hooks keeps about 0.9 MiB per build this way; one copy in one chunk with a plugin that has `transform`, `moduleParsed`, `renderChunk` and `generateBundle` hooks keeps about 0.2 MiB. The outputs that a build returns keep their data until the GC collects them, unless `takeData()` took it (see above). A native MagicString gives its content to Rust when it is sent, so only one that is never sent waits for the GC.

## Bugs Found by This Separation

1. **Lost `module_infos` across HMR rebuilds** (rolldown/rolldown#6891) — Each build created fully independent plugin contexts. `this.getModuleInfo()` in `transform` returned nothing on the second build because the new context had an empty module info map. Fix: `module_infos` became bundler-level, shared via Arc through `PluginDriverFactory`.

2. **No `ScanStageCache` on first incremental build** (rolldown/rolldown#6894) — With `incremental: true`, the first `generate()` called `create_bundle()` (i.e. `FullBuild`) instead of `IncrementalFullBuild`, so no `ScanStageCache` was retained. The second call to `incremental_generate()` panicked because it expected an existing `ScanStageCache`. Fix: `BundleMode` makes the distinction explicit.

3. **Mixed module infos between IncrementalFullBuild calls** (rolldown/rolldown#6894) — If too many files changed, dev mode triggers a second `IncrementalFullBuild`, but the code only cleared `module_infos` in `create_bundle()` (for `FullBuild`), not in the incremental bundle creation path. Two builds' metadata got mixed. Fix: single `create_bundle(BundleMode, Option<ScanStageCache>)` method that handles all modes.

4. **Unnecessary `ScanStageCache` materialization in non-incremental watch mode** (rolldown/rolldown#6894) — Earlier versions materialized scan-stage state even when watch mode ran with `incremental: false`, making the separation problem visible. `BundleMode` made this explicit. After `buildEnd`, a non-incremental build defers the drop of its owned `ScanStageCache`. Output hooks share the bundler’s resolver and can still call `this.resolve()`. Watch mode clears the resolver cache before a rebuild.

## JS callback lifetime

Rust keeps the JS functions of the bundler options only while their owner is open. The close of the owner releases them.

### The problem

- A JS function of the bundler options reaches Rust as a `JsCallback`. Examples are `external`, `onLog`, the file name functions, and the internal `invalidateJsSideCache`, `resetJsModuleOptions` and `createJsModuleOptions`. A `JsCallback` keeps a strong napi reference to its JS function. V8 treats that reference as a GC root ("Global handles" in a heap snapshot).
- JS can keep a native object that keeps the options alive. A hook's `this` used to be one. Its `BindingPluginContext` reached the options through `NativePluginContextImpl.options` and `FileEmitter.options`. It now holds the plugin context weakly (see [Build data that hooks get](#build-data-that-hooks-get)). The options objects that hooks get keep no native object (see [Normalized options objects](#normalized-options-objects)).
- A JS function of the options can reach such a native object. Then a cycle goes through native code: root → JS function → … → JS wrapper → `Arc<NormalizedBundlerOptions>` → `JsCallback` → root. The GC cannot see the native edge, so it never frees the cycle.
- The internal callbacks capture `pluginContextData`, which reaches every plugin of the build. So without the release, every plugin of the build stayed alive when one plugin kept `this`. Before rolldown/rolldown#11623, one empty `buildStart` hook had the same effect (rolldown/rolldown#11444).

### The rule

- Each function field of the bundler options uses `UntrackedJsCallback` (`crates/rolldown_binding/src/types/js_callback_release.rs`). That type has no call methods. `normalize_binding_options` creates one group (`JsCallbackRelease`) for each call. It gives each callback to `JsCallbackRelease::track`, which returns a `ReleasableJsCallback`. A `ReleasableJsCallback` keeps the callback in a shared slot, so that the release can take it out.
- The owner of the options gives each group to its `SharedJsCallbackRelease`. The close of the owner requests the release at its end. Each operation that the close does not wait for keeps a hold while it runs. The release runs when the last hold drops. After the release, the options keep no strong reference to a JS function, so the cycle has no root.

| Owner                           | Release point                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `BindingBundler` (`rolldown()`) | At the end of the `close()` future, after `closeBundle` and `report_plugin_timings()`. The release also runs when one of them fails. It can run later: `close()` does not wait for a `generate()`, `write()` or `scan()` that started before it. Each of them keeps a hold until it ends.                                                                                                                                                                  |
| `BindingWatcher` (`watch()`)    | At the end of `close()`, or later when an event result close still runs. Each `Watcher::close` call waits for the watcher to stop. It does not wait for an event result close (`BindingWatcherBundler::close`) that runs `closeBundle`. That close takes a hold on the `SharedJsCallbackRelease` of the watcher. The release waits for the last hold. The event result close does not request the release, because the next rebuilds use the same options. |
| `BindingDevEngine` (`dev()`)    | At the end of the first `close()`. A repeated `DevEngine::close` returns at once. This is also true inside a `closeBundle` hook of the first close. So each `close()` call takes a hold on the `SharedJsCallbackRelease` of the engine. The release waits for the last hold.                                                                                                                                                                               |

- The group keeps weak references to the slots. So it does not keep a callback alive after its options are gone.
- When a call starts before the release, the call keeps its own clone and ends normally. `onLog` still uses `invoke_eager`, which queues the JS call before it returns (rolldown/rolldown#11374).
- A call after the release gives an error with the message "A JS function of the bundler options was called after the bundle closed." A call of `watch.onInvalidate` after the release does nothing.
  - Example: a plugin keeps `this`, and the options have an `external` function. After a dev engine close, the plugin calls `this.resolve()`. Then `this.resolve()` rejects, and the `cause` of its error has the release message.
  - After `bundle.close()`, the same call fails before it gets to the option function, because that close drops the plugin driver.
- Option getters still work after the close, because each options object reads all its values in its constructor (see [Normalized options objects](#normalized-options-objects)).
- The compiler checks only the fields that use `UntrackedJsCallback`. So a new function option must use it too. Nothing checks a new field that uses `JsCallback` or `MaybeAsyncJsCallback` directly, because plugin hooks and the watcher event listener also use them.

### Limits

- An earlier build result can outlive its watcher's option callbacks. If closing that result runs `closeBundle`, the hooks run with those callbacks already released. Watcher shutdown closes the last build's handle.
- Some close calls return before other work ends:
  - `bundle.close()` during a build that started before it.
  - `watcher.close()` during an event result close.
  - A repeated dev engine `close()`.

  The release does not make them wait, because a wait deadlocks when a `closeBundle` hook awaits that close. Only the release waits for that work.

- Plugin hooks are not in the group. `PluginDriver` keeps them, and the plugin context keeps the driver only as a `Weak` pointer. `ClassicBundler::close()` removes `last_bundle_handle`, so a plugin that keeps the build object does not keep the driver after the close. But a plugin that keeps the dev engine object makes a cycle. The JS dev engine keeps the native engine, and the native engine keeps the plugin driver.
- A build that the user never closes never releases its callbacks. If JS keeps a native object that keeps its options alive, the GC never frees its plugins. A hook's `this` is not such an object, because `BindingPluginContext` holds the plugin context weakly. Without such an object, the GC frees the callbacks with the build object.
- The watcher event listener is not an option callback, so the release does not cover it.

### Tests

- `packages/rolldown/tests/build-api/close-bundle-gc.mjs`: GC cases for each kind of owner and callback. `close-callbacks.test.ts` runs this script.
- `packages/rolldown/tests/build-api/close-callbacks.test.ts`: a build that runs during `bundle.close()`, and option getters after the close.
- `packages/rolldown/tests/bundler-timings-options.test.ts`: the release order. The close calls `pluginTimings` and the native `onLog` before the release.
- `packages/rolldown/tests/dev/dev-close.test.ts`:
  - a `closeBundle` hook that awaits `engine.close()`,
  - a second dev engine close while `closeBundle` runs,
  - the error after the release.
- `packages/rolldown/tests/watch/watch.test.ts`: a rebuild after an event result close, and a watcher close while an event result close runs `closeBundle`.
- `packages/rolldown/tests/watch/kept-context/watch.test.ts`: the close of the previous result that the watcher runs when the next build starts (a late close, a `closeBundle` hook that awaits `watcher.close()`, an error of that close, a `closeBundle` hook that awaits the close of its own result).

## Synchronous hook returns

The TypeScript hook adapters and the shared error wrapper preserve synchronous returns. They normalize values inline and only create Promise chains for actual Promises or thenables; an unconditional `async` wrapper would force napi to create fulfillment and rejection handlers even for an empty synchronous hook. This is decided per invocation, because the same hook can return either kind of result. Void hooks discard returned values while still awaiting async completion, and the error wrapper annotates both synchronous throws and asynchronous rejections. Timing instrumentation must preserve this distinction too.

The binding keeps plain returns free of Promises too. Each hook is a `MaybeAsyncJsCallback`, whose return value is a `MaybePromise` (`crates/rolldown_binding/src/types/js_callback.rs`). `MaybePromise` checks for a Promise with `napi_is_promise` only and converts a plain value directly. napi's `Either<Promise<T>, T>` validates a plain value as a Promise first, and that validation creates and rejects a Promise for every plain value, which makes a synchronous hook slower than an `async` one. `Either` also drops the conversion error of a malformed result, such as `{ code: Buffer }` from `load`. `MaybePromise` returns the error that a Promise resolving to the same value gives, including an exception that the conversion throws.

## Unresolved Questions

- `Bundler::close()` still exists with a `closed` flag, but `closeBundle` is a per-build concern. It should move to `BundleHandle` — see [rust-bundler.md](../rust-bundler/implementation.md).

## Related

- [rust-bundler](../rust-bundler/implementation.md) — Bundler struct and build lifecycle
- [rust-classic-bundler](../rust-classic-bundler/implementation.md) — Rollup API compatibility wrapper (no shared state)
- rolldown/rolldown#6877 — Introduced Build abstraction
- rolldown/rolldown#6883 — BuildFactory for Bundler
- rolldown/rolldown#6886 — Build/BuildFactory renamed to Bundle/BundleFactory
- rolldown/rolldown#6891 — PluginDriverFactory
- rolldown/rolldown#6894 — BundleMode enum
