# Persistent scan cache — Implementation

> The design, its rules and its open questions live in the
> [rolldown/cache](https://github.com/rolldown/cache) repository:
> [0002 Persistent scan cache](https://github.com/rolldown/cache/blob/main/design-docs/0002-persistent-scan-cache.md)
> and [0001 Restart validation](https://github.com/rolldown/cache/blob/main/design-docs/0001-restart-validation.md).

## Summary

With `experimental.cache`, each module task saves the result of its `load`,
`transform` and `resolveId` hooks to disk. After a restart, a full scan finds
the saved result of a module by two keys and reuses it: the hooks do not run,
parsing and `moduleParsed` run again. The in-memory `ScanStageCache` and
incremental builds do not change. An incremental build and HMR do not read
saved results, because the scan results in memory are faster; they only save
new ones. A lazy scan (`HmrStage::fetch_lazy_routes`) fetches modules that are
not in memory yet, so it reads saved results like a full scan.

```mermaid
flowchart TD
  T["ModuleTask::run_inner"] --> K["ScanCacheSession::module_key"]
  K --> L{"lookup: a dependency list<br/>whose dependency key has a saved result?"}
  L -- "hit" --> R["replay_cache_actions:<br/>actions of load and transform<br/>+ saved code, map, module type"]
  L -- "miss" --> H["load / transform<br/>with a ModuleCacheRecorder"]
  R --> P["parse, transform_ast, AstScanner"]
  H --> P
  P --> D["resolve_dependencies<br/>(Reuse, or Record: resolveId<br/>with the ModuleCacheRecorder)"]
  D -- "hit" --> R2["replay_cache_actions:<br/>actions of the resolve hooks"]
  D -- "miss" --> S["save_to_cache, if the recorder is cacheable"]
  R2 --> M["moduleParsed"]
  S --> M
```

## Components

| Concept                              | Code                                                                                                                          |
| ------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------- |
| Option `experimental.cache`          | `crates/rolldown_common/src/inner_bundler_options/types/cache_options.rs`                                                     |
| Options hash                         | `options_cache_hash` in `crates/rolldown_common/src/inner_bundler_options/cache_hash.rs`, computed in `prepare_build_context` |
| Cross-directory path relocation      | `CachePathRelocator` in `crates/rolldown_common/src/inner_bundler_options/cache_path_relocator.rs`                            |
| Per-hook `cache` flag                | `PluginHookMeta::cache` in `crates/rolldown_plugin/src/types/plugin_hook_meta.rs`                                             |
| Which plugins are cacheable per hook | `CacheableHooks` in `crates/rolldown_plugin/src/plugin_driver/mod.rs`                                                         |
| Counting the hook calls of a task    | `PluginDriver::check_cacheable_call` in `crates/rolldown_plugin/src/plugin_driver/build_hooks.rs`                             |
| Recording side effects               | `ModuleCacheRecorder` in `crates/rolldown_plugin/src/types/module_cache_recorder.rs`                                          |
| Replaying side effects               | `PluginDriver::replay_cache_actions` in `crates/rolldown_plugin/src/plugin_driver/mod.rs`. See [Replaying](#replaying)        |
| Saved `meta` of JavaScript hooks     | `JsModuleMeta` in `crates/rolldown_common/src/types/js_module_meta.rs`                                                        |
| Which `meta` values can be saved     | `toSavableMetaEntries` in `packages/rolldown/src/plugin/savable-meta.ts`                                                      |
| Giving the saved `meta` back to JS   | `createModuleOptions` in `packages/rolldown/src/plugin/plugin-context-data.ts`                                                |
| Module meta of Rust plugins          | `ModuleMetaStore` in `crates/rolldown_plugin/src/types/module_meta_store.rs`                                                  |
| Keys, lookup, save, flush            | `PersistentScanCache`, `ScanCacheSession` in `crates/rolldown/src/persistent_cache/mod.rs`                                    |
| What a saved result holds            | `SavedResult` in `crates/rolldown/src/persistent_cache/saved_result.rs`                                                       |
| Files on disk                        | `CacheStore` in `crates/rolldown_cache_store`                                                                                 |

## Lifetimes

- `PersistentScanCache` lives in `BundleFactory`. It holds the open
  `CacheStore`. Watch mode and the dev engine keep it across rebuilds.
  `ClassicBundler` creates a factory for each build, so it opens the store each
  time.
- `ScanCacheSession` lives for one scan. `ScanStage::scan` and the two HMR
  loaders in `hmr_stage.rs` create it with `start_scan`. It holds the module key without
  the module part, the start time of the scan, a short-lived `CacheReader` that
  keeps up to 64 segment files open and buffers `maxAge` usage marks for the scan,
  the paths that the scan has found to be files, and the state of each
  file that the scan has read, so each file is read once per scan. A module file
  is the one exception: `module_key` reads it again, so that the module key and
  the code come from one read. `finish` releases the reader's handles and flushes
  its usage marks before `start_flush` runs maintenance.
- `ModuleCacheRecorder` lives for one module task, and only when the task can
  get a saved result and did not find one.
- `ModuleMetaStore` lives in `BundleFactory`, as long as the bundler. It
  exists also without the cache. It is never cleared. See
  [Module meta of Rust plugins](#module-meta-of-rust-plugins).

## Recording

The driver forks the plugin context for each hook call of a recorded task
(`PluginContext::fork_for_call`), so every context method can reach the
recorder: `add_watch_file`, `emit_*`, `associate_module_with_file_ref`,
`set_module_meta`, the log methods and `load`. `LoadPluginContext` and
`TransformPluginContext` also record transform dependencies. A nested
`this.resolve` passes the recorder on through `resolve_id_check_external`.

An emit records the results of the `assetFileNames` and `sanitizeFileName`
functions with the file (`RecordedAction::EmitFile`), also when Rust calls the
functions itself (`emit_file_async`). The replay then renders the same file
name without calling them again. In dev mode the reference id of an asset is
seeded by its content and that file name (`FileEmitter::emit_dev_asset`), and saved code such
as the `__ROLLDOWN_ASSET__#<id>` placeholder of an asset module holds the id.

A JavaScript hook reaches Rust through the same forked context:
`BindingTransformPluginContext::inner` returns it. What Rust cannot see, the
JavaScript side reports with these methods of `BindingPluginContext`:

| Method             | The JavaScript side calls it for                                                                                                    |
| ------------------ | ----------------------------------------------------------------------------------------------------------------------------------- |
| `markNotCacheable` | `this.markNotCacheable`, `this.load`, a returned `meta` or a log that cannot be saved, a use of `meta` through `this.getModuleInfo` |
| `recordLog`        | A log sent to `onLog`                                                                                                               |
| `recordModuleMeta` | The `meta` that a `load` or `transform` hook returned                                                                               |
| `isCacheRecording` | Whether the cache records this hook call. Without it, the JavaScript side does no work for the cache                                |
| `cacheModuleId`    | The module of the task, for the warning. A hook inside `this.resolve` can get another module as its importer                        |

The `meta` that a `resolveId` or `resolveDynamicImport` hook returned goes to
Rust with the result itself (`BindingHookResolveIdOutput::meta_entries`). See
[Module meta and `moduleSideEffects` of JavaScript plugins](#module-meta-and-modulesideeffects-of-javascript-plugins).

Rust marks a read or a write of `moduleSideEffects` itself, in
`NativePluginContextImpl::get_module_side_effects`,
`get_module_side_effects_or_call` and `set_module_side_effects`. The JavaScript
getter and setter on a module info call them.

A recorded JavaScript log is replayed as a `Log` with only `js_log_json` set.
The `onLog` wrapper on the JavaScript side passes the parsed object on. So
`recordLogs` in `packages/rolldown/src/plugin/plugin-context.ts` records a log
only when it is the same after a JSON round trip (`isSavableAsJson`, the check
of saved `meta`). Otherwise the module task gets no saved result.

## Changes during a build

A hook reads a transform dependency by itself, and Rolldown reads it again for
its state in the dependency key. If the file changes between the two reads,
the code and the dependency key come from different contents. Three parts
handle this.

**What the scan knows at the registration.** `ModuleCacheRecorder::record`
calls `TransformDependencyObserver::registered` for each
`RecordedAction::TransformDependency`. The observer of a module task is a
`DependencyStateReader`, which calls `ScanCacheSession::register_dependency`.
`ModuleTask::watch_module_files` registers the governing tsconfig and the files
it extends in the same way. `register_dependency` keeps a `Registered` value for
the module in `registered`, by module id. It takes the first of these that exists:

1. `Registered::Stat` with the earlier stat of the path in this scan, from
   `stats`. A read after that stat could see a change that the stat shows.
2. `Registered::State`, when `file_states` has the state of the file, for
   example from a lookup or from `module_key`.
3. `Registered::Stat` with a new `FileStat` from one stat of the file
   (`FileSystem::stat`), which goes into `stats`. The stat runs outside the
   lock of the map.

The registration runs on the thread of the hook call, so for a JavaScript
plugin it runs on the JavaScript thread. A stat costs about 1.5 µs, and a read
and hash of a 4 KiB file about 30 µs. So the file is read later, in `finish`,
off the JavaScript thread. For example, `@tailwindcss/vite` registers every
file that it scans, in each CSS transform.

A `FileStat` holds four values of the file:

| Field      | Value                                    | What it shows                                                                                                 |
| ---------- | ---------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `modified` | The `mtime`: the time of the last write  | A normal write. A program can set it back to an old value.                                                    |
| `len`      | The size in bytes                        | A write that changes the length.                                                                              |
| `changed`  | The `ctime` (Unix only): the change time | Every write, also one that sets an old `mtime` back. No program can set it back. It is not the creation time. |
| `inode`    | The inode (Unix only)                    | A new file renamed over the path.                                                                             |

So on Unix, when the four values in `finish` equal those of the registration,
the file has the contents that it had at the registration, with two limits:

- On Linux, the `ctime` comes from the same coarse clock as the `mtime`. A
  write in the same tick as the change before it, with the same size and the
  old `mtime`, gives the same four values.
- Rust's std gives no change time on Windows and on wasm (WASI), so there a
  write that keeps both the old `mtime` and the size is not seen.

**Saving at the end of the scan.** `save_to_cache` calls
`ScanCacheSession::save`, which only queues the result with the `Registered`
values. `ScanCacheSession::finish` runs when the module tasks have ended, also
after a failed scan. `ScanStage::scan` and the two loaders in `hmr_stage.rs`
call it in place of `start_flush`. `check_files` handles each checked file
once, on one blocking task, with the files in parallel. For a file that a
module registered with a stat, it takes the state from `file_states` when the
scan read the file after that stat, and reads the file otherwise. Then it stats
the file. The stat comes after the read, so a write before the read gives
another `mtime`, size or `ctime`. Then `finish` drops a result when:

- one of its files changed during the scan (the `mtime` check below);
- a file that it registered with a stat has another `mtime`, size, `ctime` or
  inode in `finish`. The file changed after the registration.

Otherwise it computes the dependency key from the registered states and the
states that `check_files` read, puts the result into the store, and starts the
write.

**The `mtime` check.** The checked files are:

- the transform dependencies of each queued result;
- the module file, when a `load` hook gave the code (`is_read_from_disk` is
  false), because Rolldown read the file for the module key before the hook
  read it.

A path under `assumeUnchanged` is not checked. A result is dropped when the
`mtime` of one of its files plus the precision is later than `started_at`.
The check does not use the `ctime`: every write gives a new `ctime`, also the
write of a test or an install that sets an old `mtime` just before the scan.
`started_at` is 20 ms (`FILE_CLOCK_LAG`) before the real start of the scan,
because NTFS and Linux take file times from a clock that lags the system clock
by up to one tick. The check runs after every module task, so it is stricter
than a check at each save. `apply_file_time` estimates the precision as
webpack's `applyMtime` does, in one process-wide value
(`FILE_TIME_PRECISION_MS`) that starts at 2 seconds.

```mermaid
sequenceDiagram
  participant H as transform hook of a.js
  participant S as ScanCacheSession
  Note over S: start_scan sets started_at
  H->>H: reads theme.json
  H->>S: addWatchFile: register_dependency<br/>stats theme.json: mtime, size, ctime, inode
  Note over S: save_to_cache: save queues the result
  Note over S: the module tasks end: finish
  S->>S: check_files: read theme.json, then stat it
  S->>S: mtime + precision > started_at,<br/>or another mtime, size, ctime or inode?<br/>yes: drop the result.<br/>no: put it under the dependency key
```

For example, Vite's CSS plugin compiles a Sass file, and registers the files
that Sass read after the compilation. A user saves one of these files during
the compilation. Its `mtime` is later than `started_at`, so the CSS module
saves nothing, and the next build runs its hooks again.

Tests that write a file just before a build must give it an old `mtime`
(`set_old_mtime` in `crates/rolldown/tests/rolldown/topics/persistent_cache`,
`writeOld` in `packages/rolldown/tests/persistent-cache`). Otherwise the
modules that depend on it save nothing.

**A resolved file.** `resolve_dependencies` fills `SavedResolvedId::is_file`
right after each resolution. A reuse checks that the file is still there. Both
checks go through `ScanCacheSession::is_file`. It keeps each path that it found
to be a file for the rest of the scan, and `module_key` adds each module file
that it stats or reads. A path that is not a file is checked again each time,
because a plugin can write the file later in the same scan. So a file that is
removed during a scan, after its first check, still counts as there for the
rest of that scan.

## Replaying

A module task that runs its hooks works in this order:

```mermaid
flowchart LR
  A["load, transform"] --> B["parse, transform_ast"]
  B --> C["resolveId, resolveDynamicImport<br/>for the imports of the module"]
  C --> D["moduleParsed"]
```

`transform_ast` and `moduleParsed` also run on reuse. They must find the same
state as in a build without the cache. So a saved result keeps its actions in
two lists, and `ModuleTask::run_inner` replays each list at the place of the
hooks that it stands for:

| List                           | Actions of                                                    | Replayed                                            |
| ------------------------------ | ------------------------------------------------------------- | --------------------------------------------------- |
| `SavedResult::actions`         | `load`, `transform`, and the `this.resolve` calls inside them | Before the module is parsed                         |
| `SavedResult::resolve_actions` | The resolve hooks for the imports of the module               | After `resolve_dependencies`, before `moduleParsed` |

When `load_source` returns, the module task reads
`ModuleCacheRecorder::action_count`. `save_to_cache` splits the recorded
actions at this number. Inside a list, the actions keep their recorded order.

For example, `a.js` imports `./b.js`. The `resolve_id` hook of a Rust plugin
sets a meta value for `b.js`. The `transform_ast` hook of the same plugin
reads that value when it gets `a.js`. Without the cache, `transform_ast` runs
before `resolve_id`, so it reads nothing. On reuse, the value is in
`resolve_actions`, so `transform_ast` reads nothing again, and `moduleParsed`
of `a.js` reads the value.

## Module meta and `moduleSideEffects` of JavaScript plugins

How these values work without the cache is in
[`../cache/implementation.md`](../cache/implementation.md), section "5. JS-side
cache". In short:

- Only the resolution that creates a module sets its start `meta` and
  `moduleSideEffects`.
- `load` and `transform` results change them later.
- `this.resolve` returns only its own result.
- `moduleSideEffects` lives only in Rust, and `meta` only on the JavaScript
  side.

A skipped hook cannot set these values, so a saved result holds what the
skipped hooks returned:

| Value                                                    | Saved in                                             | On reuse                                                                                      |
| -------------------------------------------------------- | ---------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `meta` of `load` and `transform` of the module           | `SavedResult::js_meta`, merged                       | Merged into the `meta` of the module, as a hook result is (`createModuleOptions`)             |
| `moduleSideEffects` of `load` and `transform`            | `SavedResult::hook_side_effects`                     | Set in Rust (`PluginDriver::set_hook_side_effects`), as a hook value is                       |
| `meta` of a `resolveId` or `resolveDynamicImport` result | `SavedResolvedId::js_meta`, in the importer's result | `ResolvedId::js_meta`. If this resolution creates the module, it is the module's start `meta` |
| `moduleSideEffects` of such a result                     | `SavedResolvedId::side_effects`                      | `ResolvedId::side_effects`, as for a live resolution                                          |

```mermaid
flowchart TD
  R["resolveId returns meta"] -- "metaEntries" --> RI["ResolvedId::js_meta"]
  RI --> SR["SavedResolvedId::js_meta<br/>(in the importer's saved result)"]
  L["load / transform returns meta"] -- "recordModuleMeta" --> RE["RecordedEffects::js_meta<br/>(merged)"]
  RE --> S["SavedResult::js_meta"]
  SR -- "reuse of the importer" --> RR["restored ResolvedId::js_meta"]
  RR -- "this resolution creates the module" --> C["createModuleOptions(id, null, savedMeta, savedOwnMeta)"]
  S -- "reuse of the module" --> C
  C --> M["moduleOptionMap: start meta,<br/>then own meta merged"]
```

**The creating resolution.** On reuse, JS holds no receipt for a saved
resolution. So `TaskContext::create_js_module_options` passes the saved `meta`
of the resolution (`savedMeta`) when `ResolvedId::module_options_receipt` is
`None`. A live resolution keeps its receipt, and JS takes its `meta` from the
receipt as without the cache. A resolution that does not create the module,
such as the one of a second importer, changes nothing, as without the cache.

For example, `main.js` imports `./dep.js`, and `late.js` imports it too. A
`resolveId` hook returns `meta: { from: 'main' }` for the import in `main.js`
and `meta: { from: 'late' }` for the one in `late.js`. `main.js` creates
`dep.js`. After a restart, all three modules reuse their saved results. The
saved resolution of `main.js` creates `dep.js`, so it starts with
`{ from: 'main' }`. The saved resolution of `late.js` finds `dep.js` already
there, and its `meta` is not used.

**The module's own values.** `ModuleTask::run_inner` looks up the saved result
before it calls `create_js_module_options`. When the saved result has
`meta`, it passes it as `savedOwnMeta`, also when the module needs no call
for its start `meta`. JS merges it into the start `meta` with
`Object.assign`, as the hooks did.

**Merging.** `JsModuleMeta::merge` merges the results of one task as
`Object.assign` does: a replaced key keeps its place, and a new key goes to
the end. So `Object.keys(meta)` and `JSON.stringify(meta)` give the same
result as without the cache. A key with the value `undefined` gets an entry
without JSON text, so a reuse writes `undefined` over an older value too.
`JsModuleMeta::to_entries_json` gives JS the entries as one JSON text:
`[["key", value], ["key without a value"]]`.

**Uses through module info.** A recorded hook call that reads or writes
`meta` or `moduleSideEffects` through `this.getModuleInfo(id)` gives its module
task no saved result. `id` can be the module of the hook call or another
module: the start `meta` of a module comes from the creating resolution, which
is not part of the module key, and other module tasks can change both values at any
time.

- `meta`: `PluginContextData.getModuleInfo` makes `meta` a getter when the
  call is recorded. The getter calls `markNotCacheable`. A spread or
  `structuredClone` of the info reads `meta` too. The call
  `this.getModuleInfo(id)` alone is not a use.
- `moduleSideEffects`: the getter and the setter are binding calls, so Rust
  marks them (see [Recording](#recording)).
- A use after the module task saved its result changes nothing: the recorder
  is not read again.
- An info object made in a hook call that is not recorded, for example in
  `buildStart`, is not tracked, also when a later recorded hook call reads it.
- The getter marks the module task of the hook call that made the info
  object. When a plugin keeps the object and reads it in a hook call of
  another module task, that task is not marked.

`this.resolve` results are not module info: they carry only their own
resolution, so no rule is needed for them. `this.load` gives its module task
no saved result, because the loaded module is an input that the cache does not
track.

**Values that cannot be saved.** `PluginContextData.metaToSave` calls
`toSavableMetaEntries`, which turns a returned `meta` into one entry for each
own enumerable string key, or says that it cannot be saved. The module keeps a top-level copy of the `meta` of a hook
result, so the object itself can be of any kind: the copy of a `Map` is `{}`,
and so is its saved form. A property with a symbol key is copied too, but the
cache cannot save it. A `meta` that is not an object, such as a string, cannot
be saved either. Each value must be the same after a JSON round trip. A
top-level key must be well-formed UTF-16, because Rust holds it as UTF-8.

A `meta` that cannot be saved marks the module task as not cacheable and prints
`PERSISTENT_CACHE_UNSAVABLE_META` (`logPersistentCacheUnsavableMeta` in
`packages/rolldown/src/log/logs.ts`), once for each plugin and hook
(`PluginContextData.warnedCacheLogs`). Only a recorded hook call checks the
value and prints the warning. The warning names the module of the task
(`cacheModuleId`).

**Partial scans and lazy compilation.** An incremental build and HMR do not
read saved results. A changed module goes back to the options of its creating
resolution, as without the cache. When that resolution came from a saved
result, `originative_resolved_id` keeps its `js_meta`, and JS keeps the start
`meta` in `resolvedModuleOptionMap`. A lazy compile reads saved results like a
full scan. The lazy plugin's `resolve_id` is not cacheable, so the proxy
resolves the real module again with live hooks, and the real module gets its
start `meta` from that live resolution. Its own values come from its saved
result.

## Module meta of Rust plugins

A Rust plugin has its own meta for each module: bytes under a key, for a
module. `ModuleMetaStore` holds it. It is separate from the `meta` of
JavaScript plugins: JavaScript never reads it, and `ModuleInfo` does not hold
it.

| Method of `PluginContext`                       | What it does                                                       |
| ----------------------------------------------- | ------------------------------------------------------------------ |
| `set_module_meta(module_id, key, value)`        | Replaces the value under `key` of the module. The other keys stay. |
| `get_module_meta(module_id, key)`               | The value, from this build or from an earlier one.                 |
| `has_module_meta_in_this_build(module_id, key)` | Whether the value under `key` of the module was set in this build. |
| `module_ids_with_meta(key)`                     | The modules whose value under `key` was set in this build.         |
| `count_modules_with_meta(key)`                  | The number of these modules. It makes no copy of the ids.          |

`LoadPluginContext` and `TransformPluginContext` have the same methods,
because they give access to their `PluginContext`. The module id is the id
that the hooks get, for example `args.id` in `transform`. On a
`PluginContext::Napi`, which has no bundler, `set_module_meta` does nothing
and the read methods find nothing.

```mermaid
flowchart TD
  H["resolve_id, resolve_dynamic_import,<br/>load or transform of a Rust plugin<br/>calls set_module_meta"] --> M["ModuleMetaStore<br/>(by module and key, with a build number)"]
  H -- "the hook call is recorded" --> A["RecordedAction::RustModuleMeta"]
  A --> S["SavedResult of the module<br/>whose task ran the hook"]
  S -- "reuse: replay_cache_actions,<br/>before module_parsed" --> M
  M --> R["get_module_meta in any hook"]
  M --> C["has_module_meta_in_this_build,<br/>module_ids_with_meta,<br/>count_modules_with_meta"]
```

For example, the `transform` hook of Vite's reporter plugin
(`crates/rolldown_plugin_vite_reporter/src/lib.rs`) calls
`ctx.set_module_meta(args.id, "builtin:vite-reporter", [1u8])`. In the first
build, the hook runs for `a.js`. The store gets the value, and the saved
result of `a.js` gets one `RustModuleMeta` action. After a restart, the task
of `a.js` reuses its saved result, so `transform` does not run.
`replay_cache_actions` sets the value again. In `build_end`,
`count_modules_with_meta("builtin:vite-reporter")` counts `a.js`, as in a
build without the cache.

The progress line of the reporter counts a module in `transform`, as without
the cache. `transform` also runs for the runtime module, which gets no
`module_parsed`. A reused module runs no `transform`, so `module_parsed`
counts it. It counts only a module that has the mark of this build
(`has_module_meta_in_this_build`) and that `transform` did not count in this
build (`reported_in_transform`, cleared in `build_start`).

**Saving.** `NativePluginContextImpl::set_module_meta` records the call when
the context has a recorder. The context of a `resolve_id`,
`resolve_dynamic_import`, `load` or `transform` call of a recorded module
task has one. So the action goes into the saved result of the module whose
task ran the hook, also when the value is for another module. A call in
another hook, for example `module_parsed`, changes the store and is not
saved.

**Reuse.** The value of a `load` or `transform` call is set again before the
module is parsed. The value of a resolve hook is set again after the imports
are resolved. Both are there when `module_parsed` runs. See
[Replaying](#replaying).

**Lifetime.** The store is not cleared at the start of a module task and not
between builds. A store made in `create_plugin_driver` would be lost at every
build, so `BundleFactory` owns it and passes it to each new plugin driver, as
it does with `transform_dependencies`.

**The modules of this build.** A value can be from an earlier build of the
same bundler, and its module can be gone from the graph. So each value keeps
the number of the build that set it last. `create_plugin_driver` takes a new
number from `ModuleMetaStore::start_build`: each plugin driver is one build,
full or incremental. `has_module_meta_in_this_build`,
`module_ids_with_meta` and `count_modules_with_meta` look only at values that
have the number of this build. A hook set such a value in this build, or
`replay_cache_actions` did. `get_module_meta` does not look at the number.

For example, a bundler in watch mode makes a full build after each change.
`main.js` imports `a.js` and `b.js`, and the reporter prints "4 modules
transformed": the three files and the runtime module. A user removes the
import of `b.js`. The next build sets the mark of `main.js`, `a.js` and the
runtime module again, and prints "3 modules transformed". The mark of `b.js`
is still in the store, with the number of the first build.

In an incremental build, only the changed and the new modules run a module
task. So these methods give only those modules, as the `transform` hook runs
only for them.

## Writing

`save` queues the encoded result. At the end of a scan, `finish` puts the
queued results into the store's pending data, and `start_flush` writes the
pending data on a background thread while the build links and generates. `Bundle::write`, `generate` and `scan` wait for it
before they return, so a one-time build does not exit first. Incremental
builds and HMR do not wait. The next scan or `Bundler::close` waits and
prints a failed write as a warning; `Drop` only waits.

`CacheStore::flush` writes one new segment file. It never copies large
segments: it only merges many small ones, and copies a segment for `maxAge`
only when at least half of its data is expired.

## Cross-directory portability

Cache keys, dependency lists, and saved results relocate paths rooted under
`cwd` (and its canonicalized real path when `cwd` traverses a symlink, such as
macOS `/var` -> `/private/var`) via `CachePathRelocator`:

- `options_cache_hash` hashes `cwd`-rooted option paths (`input`, `dir`,
  `out_dir`, `file`, `preserve_modules_root`, `resolve.alias`,
  `resolve.modules`, `tsconfig`, `external`, `moduleSideEffects`, `watch`,
  `inject`, `globals`, `paths`) in portable `cwd`-relative form and omits raw
  `cwd`/`normalized_cwd` unless `cwd` is a filesystem root (where relocation is
  disabled).
- `build_dependencies`, `module_key`, and `dependency_key` hash portable paths,
  and `CacheStore` dependency lists store bijective portable strings that are
  restored against the current `cwd` on lookup.
- `SavedResult::encode` / `decode` relocate structured path fields across
  `SavedResolvedId`, `RecordedAction`, and `SourceMap` (`file`, `sourceRoot`,
  `sources`).
- **Safety for `cwd`-dependent results:** on `save` (cache miss), Rolldown
  checks whether the result references any absolute filesystem path outside
  `cwd` (such as an ancestor workspace file or parent `node_modules`) or retains
  literal occurrences of `cwd` anywhere in its encoded bytes (using precompiled
  `memchr::memmem` matchers covering logical, canonicalized, forward-slash, and
  JSON-escaped forms). Such modules are stored under a `cwd`-scoped sibling
  `key1` rather than the portable `key1`; `lookup` checks the portable key
  first and then the `cwd`-scoped key. This keeps portable modules reusable
  across moved projects, worktrees, and CI checkouts while ensuring
  `cwd`-dependent modules never leak stale paths and can coexist in a shared
  cache directory.

## Invariants

- A saved result is only added, never changed. A changed input gives other
  keys, so old data is not found. `maxAge` and segment merging in
  `CacheStore` are the only removals.
- A saved result is reused as a whole or not at all: if a `package.json` that
  its resolve results name cannot be read, or a resolved file that existed
  when the import was resolved is gone at its first check in the scan
  (`SavedResolvedId::is_file`), the module runs its hooks.
- A saved result holds the state of each transform dependency at the time it
  was registered: the scan read it before the registration, or the stat in
  `finish` gives the same `mtime`, size, `ctime` and inode as the stat of the
  registration. No module saves a result
  after one of its files changed during the scan with a newer `mtime`. See
  [Changes during a build](#changes-during-a-build).
- When a build dependency changes while a bundler runs, the cache is off for
  that bundler: its options and plugins come from the old build dependency.
- Any data that cannot be read or decoded is "not found". No cache error fails
  a build; a failed write prints a `PERSISTENT_CACHE_WRITE_FAILED` warning.
- A `SourcemapChainElement::MagicString` is saved as a plain transform map:
  `write_sourcemap_element` in `saved_result.rs` generates the map, or waits
  for the sourcemap worker to finish it. So native MagicString and the cache
  work together.
- The runtime module specifier is never saved in resolve results. A saved
  result without a key for an import falls back to resolving it normally.
- The module key hashes three inputs that say which Rolldown made a saved
  result (`hash_rolldown_identity` in `persistent_cache/mod.rs`):
  - the Rolldown crate version (`ROLLDOWN_VERSION`)
  - the `rolldown` package version (`cache_options.package_version`). A
    pkg.pr.new preview has the package version `X.Y.Z+commit.<sha>`.
  - the content hash of the native binary that holds the running code
    (`binary_identity.rs`). This is the `.node` file of the binding, or the
    executable when Rolldown is linked into it, as in Rust tests. Its path
    comes from `dladdr` on Unix and from `GetModuleHandleExW` on Windows.
- So a rebuilt local binary gets new keys, even when it keeps the version.
  Release and preview binaries have the same bytes after every install, so
  their keys stay across reinstalls and on CI. The file time is not used,
  because pnpm writes installed files with the install time.
- On wasm the code has no file, so the key holds only the two versions.
- The binary is read in 1 MiB parts and hashed with xxh3 once per process,
  the first time a bundler turns the cache on. On an Apple M4 Pro this takes
  about 1.5 ms for a 19 MB release binding and about 14 ms for a 153 MB local
  debug binding. The dev profile builds `xxhash-rust` with `opt-level = 3`;
  without it, the debug binding takes about 250 ms.

## Related

- [`../cache/implementation.md`](../cache/implementation.md) — the in-memory caches, including `ScanStageCache`
- [`../options/design.md`](../options/design.md) — how options flow from JavaScript to Rust
