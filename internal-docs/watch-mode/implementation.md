# Watch Mode — Implementation

> The design principles and open questions live in [design.md](./design.md).
> This file is the implementation reference.

## Summary

Watch mode monitors source files and automatically rebuilds when changes are detected. The `rolldown_watcher` crate is the foundation, using a clean actor-based architecture. This doc is the authoritative reference for implementing and evolving watch mode.

## API Contract

### TypeScript API (Rollup-aligned)

```typescript
function watch(input: WatchOptions | WatchOptions[]): RolldownWatcher;
```

- Accepts a single config or an array of configs.
- Each config may have multiple `output` entries. Internally, **each output creates a separate bundler** (a `WatchTask`).
- Returns a `RolldownWatcher` immediately. The first build is deferred to `process.nextTick` so the caller can attach event listeners first. This matches Rollup's pattern: the constructor calls `process.nextTick(() => this.run())` where `run()` is private.
- A `close()` before the `options` hooks resolve emits `close` right away, and the watcher is never created. Rollup does the same.
- Errors thrown while preparing watcher options (e.g. `options`/`outputOptions` hooks or option validation) are isolated per task: valid sibling tasks still start and emit outputs, while failed tasks emit `ERROR` (with a no-op `result.close()`) at their original positions in the initial `START` → … → `END` cycle (or on `process.nextTick` when all tasks fail), unless `close()` has already been called.

```typescript
interface RolldownWatcher {
  on<E extends keyof RolldownWatcherEventMap>(
    event: E,
    listener: (...args: RolldownWatcherEventMap[E]) => MaybePromise<void>,
  ): this;
  off<E extends keyof RolldownWatcherEventMap>(
    event: E,
    listener: (...args: RolldownWatcherEventMap[E]) => MaybePromise<void>,
  ): this;
  clear<E extends keyof RolldownWatcherEventMap>(event: E): void;
  close(): Promise<void>;
}

type RolldownWatcherEventMap = {
  event: [data: RolldownWatcherEvent];
  change: [id: string, change: { event: ChangeEvent }];
  restart: [];
  close: [];
};

type ChangeEvent = 'create' | 'update' | 'delete';

type RolldownWatcherEvent =
  | { code: 'START' }
  | { code: 'BUNDLE_START' }
  | { code: 'BUNDLE_END'; duration: number; output: readonly string[]; result: RolldownWatchBuild }
  | { code: 'END' }
  | { code: 'ERROR'; error: Error; result: RolldownWatchBuild };
```

`BUNDLE_END.output` is `output.file` when set, otherwise `output.dir`, joined to `cwd` and resolved like Rollup's `path.resolve`.
`out_dir` alone is not enough. With `output.file` it holds the file's parent directory.

Event listeners are normally **awaited** before proceeding — blocking semantics matching Rollup.
The coordinator may stop waiting for an `event`, `change`, or `restart` listener only when a close
request wins the close-aware dispatch race described below. The JavaScript callback itself keeps
running, and `watcher.close()` still waits for the complete close sequence.

### Rust API

```rust
let watcher = Watcher::new(configs, handler, &watcher_config)?;
watcher.run();       // spawns the coordinator (non-blocking)
watcher.close().await?;  // sends Close, awaits completion
```

Follows the same `new → run → close` pattern as `DevEngine`. `new()` creates the coordinator future but doesn't spawn it. `run()` spawns it on the tokio runtime. `close()` sets the shared close signal, sends a fire-and-forget `Close` message, and awaits the shared completion future. `wait_for_close()` gives consumers a reliable way to await the watcher's completion without closing it.

### Known Divergences from Rollup

| Aspect               | Rollup                     | Rolldown               | Reason                                                              |
| -------------------- | -------------------------- | ---------------------- | ------------------------------------------------------------------- |
| Bundler per output   | One build, multiple writes | One bundler per output | Architecture constraint — Rolldown's bundler owns the full pipeline |
| `buildStart` calls   | Once per config            | Once per output        | Consequence of one-bundler-per-output                               |
| Module graph sharing | Shared across outputs      | Separate per output    | May change in the future                                            |
| `restart` event      | Per config change          | Per rebuild cycle      | Rolldown emits `restart` once per rebuild cycle                     |
| Module from `load`   | Not watched                | Watched if a file      | See "Which module files are watched" and [design.md](./design.md)   |

## Architecture

### Actor Pattern

```
Watcher (public API)
  ├── tx: mpsc::Sender ──→ WatchCoordinator (actor, owns everything)
  └── close_notify ──────→ wakes the coordinator while it awaits a consumer callback
                               ├── handler: H (WatcherEventHandler impl)
                               ├── state: WatcherState
                               └── tasks: IndexVec<WatchTaskIdx, WatchTask>
                                    ├── WatchTask 0
                                    │   ├── bundler: Arc<TokioMutex<Bundler>>
                                    │   ├── fs_watcher: FsWatcher (owned, per-task, holds the watched paths)
                                    │   └── needs_rebuild: bool
                                    └── WatchTask N ...

Data flow:
  FsWatcher ──(FsEvent: path + WatcherChangeKind)──→ TaskFsEventHandler ──→ WatcherMsg::FileChanges ──→ WatchCoordinator
  WatchCoordinator ──→ dispatch_event / dispatch_change / dispatch_restart
                         └── await_handler_or_close()
                               ├── handler.on_*().await ──→ Consumer (NAPI/Rust)
                               └── close_notify ─────────→ stop the callback wait and run handle_close()
```

**Ownership rules:**

- `Watcher` only holds lifecycle state (`tx`, the close signal, and `coordinator_state`) — lightweight, no bundler access.
- `WatchCoordinator` owns ALL mutable state. No external mutation.
- Each `WatchTask` owns its `FsWatcher`. Per-task watchers mean isolated watch sets and simpler ownership.
- Bundler is `Arc<TokioMutex<>>` because event data structs carry a clone for consumer access (e.g. `BUNDLE_END.result`).

### Three-Layer Stack

```
TypeScript API (packages/rolldown/src/api/watch/)
  ├── watch-emitter.ts   — WatcherEmitter: on/off/clear, dispatches to listeners
  ├── watcher.ts         — createWatcher: options → BindingWatcher, wire close
  └── index.ts           — watch() public function
       ↓
NAPI Bindings (crates/rolldown_binding/src/watcher.rs)
  ├── BindingWatcher     — wraps rolldown_watcher::Watcher
  └── NapiWatcherEventHandler — implements WatcherEventHandler, bridges to JS
       ↓
Rust Core (crates/rolldown_watcher/)
  └── Watcher → WatchCoordinator → WatchTask[] → Bundler
```

### Crate Layout

```
rolldown_watcher/
├── lib.rs                     // Public exports
├── watcher.rs                 // Watcher (public API) + WatcherConfig
├── watch_coordinator.rs       // WatchCoordinator (actor + event loop)
├── watch_task.rs              // WatchTask (bundler + fs watcher) + WatchTaskIdx + BuildOutcome
├── task_fs_event_handler.rs   // TaskFsEventHandler (FsEvent → FileChangeEvent)
├── handler.rs                 // WatcherEventHandler async trait
├── event.rs                   // WatchEvent, BundleStartEventData, BundleEndEventData, WatchErrorEventData
├── file_change_event.rs       // FileChangeEvent (path + kind)
├── watcher_state.rs           // WatcherState enum + transitions
└── watcher_msg.rs             // WatcherMsg enum (FileChanges, Close)

rolldown_fs_watcher/
├── lib.rs                     // Public exports: FsWatcher, FsWatcherConfig, FsEvent*
├── config.rs                  // FsWatcherConfig (enabled, use_polling, use_debounce, …)
├── filter.rs                  // IgnoreFilter: watch.exclude, also notify's ignore filter
├── event.rs                   // FsEvent (path + WatcherChangeKind), FsEventHandler
├── watcher.rs                 // FsWatcher: the watched paths, on top of a WatcherBackend
└── notify/                    // everything that speaks notify
    ├── mod.rs                 // WatcherBackend + PathsMut traits, create_backend() — selects backend from config
    ├── immediate.rs           // recommended / poll, no debounce
    ├── debounced.rs           // recommended / poll + notify-debouncer-full
    ├── noop.rs                // no-op backend when enabled: false
    └── event_map.rs           // map_notify_event: notify events → FsEvents, files only
```

## State Machine

```
Idle ──(FsEvent)──→ Debouncing
Debouncing ──(more FsEvents)──→ Debouncing (extend deadline, coalesce changes)
Debouncing ──(timeout)──→ run rebuild sequence → drain buffered → Idle or Debouncing
Any ──(Close)──→ Closing → Closed
```

**No explicit Building state.** The coordinator's event loop blocks during build (it `await`s). Fs events buffer in the mpsc channel. After build, `drain_buffered_events()` via `try_recv()` picks them up.

```rust
enum WatcherState {
    Idle,
    Debouncing { changes: FxIndexMap<String, WatcherChangeKind>, deadline: Instant },
    Closing,
    Closed,
}
```

**Debounce coalescing:** When multiple events arrive for the same path during the debounce window, the change kinds are consolidated rather than using simple last-write-wins. See "Kind Consolidation" below for details. The deadline resets on each new event.

## Debouncing

### Two Layers, One Default

There are two possible debounce layers:

1. **Coordinator-level** (`WatcherState::Debouncing`) — batches file changes across files before triggering a rebuild. Controlled by `buildDelay`. This is the primary mechanism.
2. **Fs-watcher-level** (`notify-debouncer-full`) — deduplicates rapid OS-level events for the same file (e.g. editors that write multiple times per save). Off by default. Watch mode turns it on with `watch.watcher.useDebounce` (`FsWatcherConfig.use_debounce`).

Only coordinator-level debounce is active by default. This matches Rollup, which implements its own `setTimeout`/`clearTimeout` debounce on top of chokidar (chokidar has no debounce option — only `awaitWriteFinish` for write completion detection).

### Rollup's Approach

Rollup's `buildDelay` option (default: **0ms**) controls a simple timer-reset pattern:

```javascript
// Each file change resets the timer
if (this.buildTimeout) clearTimeout(this.buildTimeout);
this.buildTimeout = setTimeout(() => {
  // emit all accumulated changes, trigger single rebuild
}, this.buildDelay);
```

Changes accumulate in an `invalidatedIds` Map during the delay window — both per-file deduplication and cross-file batching happen in one mechanism. Rollup also applies an `eventsRewrites` table for smarter coalescing (create+delete=null, delete+create=update, etc.).

### Rolldown's Approach

The `WatcherState::Debouncing` state does the same thing with a deadline reset. `wait_for_debounce_input()` uses a biased `tokio::select!` over the mpsc receiver (polled first) and `tokio::time::sleep_until(deadline)`:

- File change → `Idle` becomes `Debouncing { changes, deadline }`
- More changes → deadline resets, changes accumulate with kind consolidation per path
- Deadline fires → if changes are non-empty, passed to `run_build_sequence()`; if empty (all cancelled out by kind consolidation), silently return to Idle

One OS notification can reach the coordinator as several `FileChanges` messages, one per change kind of the file. A message already in the channel wins over a deadline that is already due, so all parts of the notification that have arrived join the current build instead of being drained after `END` into a follow-up build.

#### One Save, Two Events

`fs.writeFile` and most editors save a file in place: they empty it, then write it. The OS can report the two steps as two events, and with no build delay the second one can arrive after the build has started. Two rules in `process_file_changes` keep one save to one build:

- **An empty file waits.** A change that finds the file empty waits 10 ms (`EMPTY_FILE_DEBOUNCE`), or the build delay if that is longer, so a build does not read half a save. The next change, normally the write, sets the normal deadline again, so a normal save is not slower. A change of another file does that too; the build can then read the empty file, and the write starts one more build.
- **A change that is already built is dropped.** `run_build_sequence` keeps a `FileStat` (size, `mtime`, `ctime`, inode) of each changed file, taken before the `watchChange` hooks and the build read it. A later `Update` that finds the same `FileStat` starts no build. Each task keeps the stats of its own last rebuild, because another task may not have built the change yet. `Create` is never dropped: Windows gives no inode, so a file put in place of another can look the same. A change with a whole-second `mtime` is never dropped either: HFS+ and FAT32 store times in steps of 1 and 2 seconds, so a second save of the same size can look the same. One save can still start two builds there, but no save is missed.

Rollup does the same in its bundled chokidar (rollup/rollup#6637), with a 50 ms window for the second rule.

Limit: on other file systems, two writes of the same size within one tick of the file system clock (usually milliseconds) have the same `FileStat`. If a build starts between them, the second write is missed until the next save.

#### Kind Consolidation

Like Rollup's `eventsRewrites` table, rolldown consolidates change kinds when multiple events arrive for the same path during a debounce window (`merge_change_kind` in `watcher_state.rs`):

| Existing | New    | Result    | Rationale                                                          |
| -------- | ------ | --------- | ------------------------------------------------------------------ |
| Create   | Update | Create    | File is still new — modification doesn't change that               |
| Create   | Delete | _removed_ | File never existed from the observer's perspective                 |
| Delete   | Create | Update    | File was recreated — net effect is a modification                  |
| _other_  | _any_  | new kind  | Latest kind wins (e.g. Update+Update→Update, Update+Delete→Delete) |

This matters because plugins receive the `WatcherChangeKind` in `watchChange` hooks and may behave differently based on whether a file was created vs. modified.

The fs-watcher layer (`notify-debouncer-full`) is available as an option for users who need OS-level event deduplication (noisy editors, network drives), exposed through `watch.watcher.useDebounce` (`debounceDelay` / `debounceTickRate`). Polling is a separate backend choice (`usePolling` / `pollInterval`). Using both debounce layers adds latency and makes timing harder to reason about, so fs-level debounce is not the default.

### Default Delay

Rollup defaults `buildDelay` to 0ms. The new `rolldown_watcher` defaults to 0ms (`DEFAULT_DEBOUNCE_MS`), matching Rollup.

## Event Lifecycle

### Initial Build

```
Watcher spawns coordinator
  → run_initial_build()
  → on_event(START)
  → per task: on_event(BUNDLE_START) → build → on_event(BUNDLE_END or ERROR)
  → on_event(END)
  → enter event loop (Idle)
```

### File Change → Rebuild

```
File change detected by per-task FsWatcher
  → TaskFsEventHandler sends WatcherMsg::FileChanges
  → process_fs_event():
      - task.invalidate(path) → sets needs_rebuild = true
      - task.call_on_invalidate(path) → fires immediately, before debounce
      - State: Idle → Debouncing, or extends deadline
  → Debounce timer fires (tokio::select!)
  → run_build_sequence(changes):
      1. handler.on_change(path, kind) for each change
      2. task.call_watch_change(path, kind) for each task × each change
      3. handler.on_restart()
      4. handler.on_event(START)
      5. For each task with needs_rebuild:
         a. handler.on_event(BUNDLE_START)
         b. task.build():
            - bundler.with_cached_bundle_experimental(FullBuild, |bundle| { ... })
              1. bundle.scan_modules() → discover module graph
              2. bundle.get_watch_files() → register FS watches (before render, before checking scan result for error recovery)
              3. bundle.bundle_write() or bundle.bundle_generate() (if skip_write)
            - update_watch_files() again with any render-phase files
         c. handler.on_event(BUNDLE_END or ERROR)
      6. handler.on_event(END)
      7. drain_buffered_events() → process events that arrived during build
```

### Close

```
watcher.close() sends WatcherMsg::Close (fire-and-forget)
  → sets the close flag and notifies any in-progress consumer callback wait
  → awaits shared coordinator future (wait_for_close)
  → handle_close():
      1. State → Closing
      2. task.call_hook_close_watcher() for each task (plugin hook, awaited)
      3. task.close() for each task (bundler cleanup)
      4. handler.on_close() (awaited)
      5. State → Closed
      6. coordinator future completes → all wait_for_close() callers resolve
```

Consumer callbacks are normally blocking, but the coordinator waits for them together with the
dedicated close signal. If an `event`, `change`, or `restart` listener calls and awaits
`watcher.close()`, the close signal wins the wait and the coordinator drops only its Rust-side wait
for that callback. The JavaScript callback and its promise continue running. The coordinator then
runs the normal close hooks, closes every bundler, and emits `close`; only after that does the
original `watcher.close()` promise resolve. This breaks the self-wait cycle without weakening the
meaning of a resolved close promise.

### Result close during a rebuild

`result.close()` runs the `closeBundle` hooks, then clears the plugin driver. The driver shares the
file emitter and the module infos with the next build. Vite calls `result.close()` in `BUNDLE_END`
and does not await it, so a close can end during the next build. As in Rollup, the rebuild does not
wait for it. The watch task clears the previous driver when the next build starts
(`BundleHandle::clear_for_next_build`), and a close that ends after that does not clear it again.

### Error Recovery

Build errors do **not** stop the watcher. On error, `event('ERROR')` is emitted with the error details and a `result` handle. The watcher continues watching — when the user fixes the error and saves, a rebuild triggers.

When build error handling completes every `closeBundle` hook, closing the result skips those hooks and leaves the shared driver state intact. The next build clears stale driver state before it starts. At shutdown the watch task clears its last driver after closing the bundler, even if an event result still holds the handle. The coordinator then drops its watch tasks, and the binding releases the watcher's option callbacks. If a hook fails during build error handling, the first close of the result starts the hook sequence again.

## Plugin Hooks

All watch-related hooks are **blocking** — the coordinator awaits their completion. This matches Rollup.

| Hook                         | When                           | Purpose                                                |
| ---------------------------- | ------------------------------ | ------------------------------------------------------ |
| `watchChange(id, { event })` | After debounce, before rebuild | Let plugins react to file changes (cache invalidation) |
| `closeWatcher()`             | During watcher close           | Let plugins clean up resources                         |

Plugin context additions in watch mode:

- `this.meta.watchMode` — `true` when running in watch mode
- `this.addWatchFile(id)` — Add a file to the watch set (not in module graph)

### onInvalidate Callback

Configured via `WatcherOptions`, fires **immediately** on file change (before debounce completes). Unlike `watchChange`, this fires per-event, not per-build-cycle.

## File Watching

### Which module files are watched

`ModuleTask::watch_module_files` (`crates/rolldown/src/module_loader/module_task.rs`) adds the file of a module to `PluginDriver::watch_files` in every build, also a build that nothing watches, so `bundle.watchFiles` is the same in every mode. The `watch()` coordinator and bundled dev read the same set.

| How the module got its code | Watched                                                                 |
| --------------------------- | ----------------------------------------------------------------------- |
| Rolldown read the file      | Always, also when the read failed, so that a rebuild can recover        |
| A `load` hook threw         | Always, the same as a failed read                                       |
| A `load` hook returned code | Only if the id is an absolute path, has no `?`, and is an existing file |

- The watched path is `raw_id`: the id without Rolldown's import-attributes suffix.
- Example: a plugin loads `/src/logo.png` and returns `export default "/assets/logo.png"`. The file exists, so it is watched, and an edit runs the `load` hook again. `\0virtual:x`, `/src/logo.png?raw` and `/@react-refresh` (no such file) are not watched.
- The file check is one `metadata` call, made when the watch files are read: `ModuleTask` adds the path with `WatchFiles::insert_if_file`, and `WatchFiles::files` (`crates/rolldown_plugin/src/types/watch_files.rs`) checks it. Every reader goes through `files`: `bundle.watchFiles`, the `watch()` task and coordinator, and the dev engine. So a build whose watch files nothing reads makes no file system call for this: `generate()` of 3,000 files that a `load` hook returns took about 9% less time. `files` checks the paths in parallel, so a `watch()` rebuild takes as long as when each module task checked its path. The check is skipped when the persistent cache made a module key (the key is made only for a file) or when a plugin already watches the path, as the builtin asset-module plugin does.
- An id with a `?` is left out without a stat. A query names another module than the file, and whether `/a.svg?raw` should follow `/a.svg` is open in [#10962](https://github.com/rolldown/rolldown/issues/10962).
- The check runs when the watch files are read, which `watch()` and the dev engine do right after a build. A file that is created later at that id is not seen until the next build.
- The persistent cache gives the same answer: a reused result runs the same check with the saved `is_read_from_disk`. A changed file changes the module key, because the key hashes the file before any hook runs.
- In bundled dev, the HMR stage and a rebuild find the changed module by its id (`module_idx_by_abs_path`) and fetch it again, which runs the `load` hook again.

### Files of emitted assets

`NativePluginContext::emit_file` and `emit_file_async` watch the `originalFileName` of an emitted asset, as Rollup does. The name is resolved against `cwd`, like a path passed to `addWatchFile`. An empty name is skipped; it would resolve to `cwd` itself.

- Example: Vite's `vite:asset` loads `/src/logo.png?url` and emits the asset with `originalFileName: 'src/logo.png'`, relative to Vite's root. The module id has a `?`, so it is not watched, but `<cwd>/src/logo.png` is. This is the right file only when Vite's root is `cwd`, the same limit as in Rollup, where chokidar resolves the name against `process.cwd()`.
- In `watch()`, a change starts a rebuild, and the hook emits the asset again. With `experimental.cache`, a module whose key did not change reuses its saved result instead, and the replay emits the old asset.
- In bundled dev, a changed path that is not a module and not a transform dependency reaches `watchChange` and `hotUpdate`, but no module is fetched again unless a `hotUpdate` hook names one.
- So a plugin that reads the file in `load` or `transform` should still call `this.addWatchFile` there. That makes the file a transform dependency of the module: it is part of the saved result's key, and bundled dev fetches the module again when the file changes.
- A cache replay of a saved result emits the asset again, so the file is watched again without a separate recorded action.

### Registering paths

- After each build, `bundler.watch_files()` returns the current set.
- `WatchTask::update_watch_files()` hands the set to the per-task `FsWatcher`, which registers the paths it does not watch yet. `FsWatcher::is_watched` answers whether a changed path is one of them, or lies below one.
- `exclude` becomes `FsWatcherConfig::ignored`, compiled once per watcher into an `IgnoreFilter` (`rolldown_fs_watcher/src/filter.rs`, globs via `globstar`). `FsWatcher::watch_paths` skips ignored paths, and notify gets the same filter through `Config::with_ignored`, so an ignored path is never scanned or reported. `map_notify_event` applies it too when it expands a created directory into its files.
- `exclude` is about files, as in Rollup. The filter gets notify's `EntryKind`: a file is ignored if it matches (`Glob::is_match`). A directory is ignored only if everything below it matches (`DirMatch::matches_all_below`). A path of unknown kind (a missing path, or every event on Windows) could be either, so it is ignored if one of the two holds. So `dist/**` skips `dist` as a whole, and `**/*.log` does not hide `foo.log/a.js` below a directory named `foo.log`. A regex cannot tell whether it matches everything below a directory, so it never ignores one. Its files are still ignored one by one.
- Why a directory that merely matches is not ignored: inotify, kqueue and poll never look below an ignored directory, while FSEvents and Windows ask about every path below it. The backends only agree if ignoring a directory and ignoring each path below it give the same result.
- `include`/`exclude` still decide which discovered files are registered (via `pattern_filter`), so an excluded path is filtered twice: by the caller at registration and by the watcher.
- Paths are watched **recursively** (`RecursiveMode::Recursive`), so watched directories include their descendants.
- `FsWatcher::watch_paths` filters and deduplicates new paths before opening a notify batch. If none remain, it leaves the backend untouched: on macOS, opening a batch stops the FSEvents stream, and committing even an empty batch restarts it from "now", potentially losing edits in between. A path is recorded only after registration and commit succeed, so a skipped path is tried again with the next build.

### Edits between the read and the watch

A build reads a file before the file is watched: the watch is added only after the build (or the
HMR task, or the lazy compile) ends. The watcher does not report an edit made in between. In
bundled dev this is where an edit was lost with no later recovery: during the first build, after
the scan; or to a file that an HMR task just started to import.

```mermaid
sequenceDiagram
  participant B as Build
  participant F as File x.js
  participant W as Watcher
  B->>F: stamp (size, mtime)
  B->>F: read
  F-->>F: edit (no watch yet)
  B->>W: add watch for x.js
  W->>F: stat: stamp moved?
  W-->>B: yes: report as a change
```

The dev engine closes the gap with stamps:

- `Bundler::stamp_watch_files` makes each build's `WatchFiles` keep a stamp per path: a size and
  modification time. `DevEngine::new` calls it only when the watcher is on; without a watcher
  nothing compares the stamps.
- A module task stamps its file first (`ModuleTask::stamp_module_file`), before the persistent
  cache reads the file for the module key and before `load`. It adds the path with that stamp
  after `load` (`WatchFiles::insert_with_stamp`). So a save while a `load` hook runs shows as a
  moved stamp: the module has the code from before the save.
- Every other path is stamped when it is added (`WatchFiles::insert`). With stamps,
  `insert_if_file` checks the path at once, not when the files are read.
- `FsWatcher::watch_paths` returns the paths it newly watches.
- After the watch is added, `BundleCoordinator::register_watch_files` stats each new path once (in
  parallel) and compares it with its stamp (`WatchFiles::change_since_added`). A moved stamp is an
  `Update`; a file that is gone is a `Delete`; a path that was missing and is now a file is a
  `Create`. The coordinator handles these like watcher events.
- An edit after the watch was added is reported by the watcher and may also show as a moved stamp.
  The engine then gets the same change twice, which costs at most one more update.

Limits:

- A path that is not a module file is stamped when it is added, which can be after its read. An
  edit in between is missed:
  - `addWatchFile`, and the original file of an emitted asset: the plugin read the file at a time
    the build does not know.
  - The tsconfig of a module: the resolver and the transform read it once and keep it, maybe
    before the first module it governs starts.
  - The watch files that a persistent-cache hit replays: the cache checked them when it looked up
    the module, a moment before the replay. No plugin hook runs in between; only
    `TaskContext::create_js_module_options` may.
  - A `new URL()` asset is added before it is read, so it has no gap.
- A module id with a query is stamped when it is added, as above.
- Two writes of the same size within one tick of the file system clock leave the stamp unchanged.
- `watch()` (`rolldown_watcher`) does not use stamps yet.
- On macOS, adding a path restarts the FSEvents stream. In `rolldown-notify` 11.0.1 the restart
  drops events that were still on their way for paths that were already watched. Stamps do not
  cover this: those paths are not new. rolldown/notify#173 keeps them: the old stream runs for
  500 ms after the new one starts.

Tests in `rolldown_dev/src/dev_engine.rs`: `an_edit_during_the_first_build_after_the_scan_is_seen`,
`an_edit_to_a_file_that_an_hmr_task_starts_to_import_is_seen`, `an_edit_inside_a_load_hook_is_seen`
and `watch_files_keep_stamps_only_with_the_watcher_on`.

### Backend selection

Each `WatchTask` builds its watcher with `FsWatcher::new(handler, &config)`.
`FsWatcher` is a concrete type; the notify implementations stay crate-private.
`WatchTask::new` maps the task's own `watch.watcher`, `exclude` and `cwd` onto
`FsWatcherConfig`, and construction picks the backend:

| `use_polling` | `use_debounce` | Backend                               |
| ------------- | -------------- | ------------------------------------- |
| false         | false          | notify `RecommendedWatcher` (default) |
| true          | false          | notify `PollWatcher`                  |
| false         | true           | debounced `RecommendedWatcher`        |
| true          | true           | debounced `PollWatcher`               |

Rust `WatchOption.watcher` and `DevWatchOptions.watcher` use the shared
`WatcherFileWatcherOptions` type. Unset fields use each mode's defaults:
filesystem debouncing is off for build watch and on for dev mode.

Watch mode leaves `enabled` at its default (`true`). The no-op backend is a
dev-engine concern (`disable_watcher` → `FsWatcherConfig.enabled: false`).

### Split-Phase Build for Watch Mode

`Bundler::write()` runs scan → render → write atomically. But the watcher needs to register FS watches for discovered files BETWEEN scan and write — otherwise changes made during render hooks (e.g. `renderStart` modifying a file) are missed because the FS watcher isn't watching yet.

The watcher uses `Bundler::with_cached_bundle_experimental()` to get `&mut Bundle` access, allowing manual orchestration of the build phases:

1. **Scan** — `bundle.scan_modules()` discovers module graph and populates watch files
2. **Watch registration** — `bundle.get_watch_files()` → register FS watches BEFORE render hooks fire.
   This happens before checking the scan result — so files are watched even on scan error.
   This is critical for error recovery: if a user introduces a syntax error, the watcher must
   still be watching the broken file so that saving a fix triggers a rebuild.
3. **Write/Generate** — `bundle_write()` or `bundle_generate()` (if `skip_write`)

This matches the legacy watcher's approach (`with_cached_bundle`), where `watch_files()` was called between scan and write phases.

### Missing File Recovery

When an import resolves to a non-existent file, the build errors. Watch mode relies on the resolver cache being cleared before each rebuild (`bundler.clear_resolver_cache()`). The expected recovery workflow is: create the missing file, then manually edit a watched file (e.g. noop edit to the importer) to trigger a rebuild. The resolver re-evaluates the import with a fresh cache and succeeds. This matches Rollup's behavior — Rollup only watches successfully loaded modules.

### Notify Event Mapping

`rolldown_fs_watcher` translates notify events into `FsEvent`s (`path` + `WatcherChangeKind`) in `map_notify_event`, before they reach `rolldown_watcher` or bundled dev.
Do not re-implement this table in `rolldown_dev` or `rolldown_watcher`.

```
notify::EventKind::Create(_)                              → WatcherChangeKind::Create   (disk-checked)
notify::EventKind::Modify(Name(RenameMode::To))           → WatcherChangeKind::Create   (disk-checked)
notify::EventKind::Modify(Name(RenameMode::Any | Other))  → WatcherChangeKind::Create   (disk-checked; FSEvents/kqueue do not tell the side)
notify::EventKind::Modify(Name(RenameMode::Both))         → per-path (see below)
notify::EventKind::Modify(Name(RenameMode::From))         → WatcherChangeKind::Delete
notify::EventKind::Remove(_)                              → WatcherChangeKind::Delete
notify::EventKind::Modify(Metadata(Any | WriteTime))      → WatcherChangeKind::Update   (disk-checked)
notify::EventKind::Modify(Metadata(_))  (other)           → None (permissions, ownership, extended attributes, access time)
notify::EventKind::Modify(_)  (other)                     → WatcherChangeKind::Update   (disk-checked)
notify::EventKind::Access(_)                              → None (ignored — prevents infinite rebuild loops on Linux)
```

**Disk-checked:** the backends' kinds are not always right — FSEvents reports `Name(Any)` for both sides of a rename and repeats earlier flags of a path (a `Create` for the old name of a renamed file), and no backend reports the files of a directory that appears. So for a kind that says the path exists now, the disk decides: a missing path is reported as `Delete`; a directory is reported as `Create` of every file below it (for `Create`), or not at all (for `Update`).

**Directories:** only files are reported, like chokidar's `add`/`change`/`unlink`. A directory that appears is expanded into its files, because the backends do not report the files of a moved-in directory and can miss a file written right after `mkdir`. A directory that disappears is reported as `Delete` of the directory itself, since its files are unknown by then; consumers match it against watched paths by ancestors. A modified directory is not reported.

**Rename handling:** Linux inotify can emit `Modify(Name(Both))` when both source and destination are known in a single rename event. This event carries two paths `[from, to]`. `map_notify_event` splits it into two events: `Delete` for the source path and `Create` for the destination path. This preserves both signals — the delete ensures stale cache entries are invalidated, and the create triggers missing-dir rebuilds. `RenameMode::To` and `RenameMode::From` are the single-path equivalents.

**Metadata filtering:** `touch` is a metadata change on every native backend (FSEvents reports only `Metadata(Any)` for it), and polling reports a write as `Metadata(WriteTime)`, so those are `Update`. Kinds that cannot be a write are dropped; FSEvents reports `Extended` next to every write. `chmod` is `Metadata(Any)` on inotify and kqueue too, which costs a harmless extra rebuild.

**Access filtering:** The build process reads watched source files, which on Linux triggers `IN_OPEN`/`IN_CLOSE_NOWRITE` events. Without filtering, these cause infinite rebuild loops.

### Path Identity

Watch files are absolute and normalized before they reach the watcher: module ids come from the resolver, and a path passed to `this.addWatchFile` is resolved against `cwd` and normalized (`WatchPath`) when it is added. `FsWatcher` keeps them as `PathBuf`, the form notify reports events in, and `Path` compares by components, so `\` vs `/` on Windows is not a mismatch. A changed path is looked up together with its ancestors, which is how a change below a watched directory is found; the transform dependencies HMR records are `WatchPath`s and are matched the same way.

Symbolic links are not resolved, while FSEvents reports canonical paths.

See [module-id.md](../module-id/implementation.md) for the full analysis of path identity across the bundler, `PathBuf` comparison behavior, and Rollup's approach.

## WatcherEventHandler Trait

The single extension point for consumers. NAPI implements it to bridge to JS; Rust consumers implement directly.

```rust
pub trait WatcherEventHandler: Send + Sync {
    fn on_event(&self, event: WatchEvent) -> impl Future<Output = ()> + Send;
    fn on_change(&self, path: &str, kind: WatcherChangeKind) -> impl Future<Output = ()> + Send;
    fn on_restart(&self) -> impl Future<Output = ()> + Send;
    fn on_close(&self) -> impl Future<Output = ()> + Send;
}
```

All methods are awaited during normal operation, ensuring Rollup-compatible sequential semantics.
The `on_event`, `on_change`, and `on_restart` waits are close-aware so an awaited listener can close
its own watcher without deadlocking. `on_close` remains fully awaited as part of the close sequence.

## NAPI Bridge

### Event Handler

`NapiWatcherEventHandler` implements `WatcherEventHandler`, bridging all 4 trait methods to a single JS callback via `ThreadsafeFunction`. Each method wraps its data in a `BindingWatcherEvent` variant and calls `listener.await_call()`, which awaits the JS Promise. During normal dispatch the coordinator therefore blocks until the JS handlers finish; if the close signal wins, the close-aware dispatch wrapper drops only this Rust-side wait as described above.

```rust
struct NapiWatcherEventHandler {
    listener: Arc<MaybeAsyncJsCallback<FnArgs<(BindingWatcherEvent,)>>>,
}

impl WatcherEventHandler for NapiWatcherEventHandler {
    async fn on_event(&self, event: WatchEvent) {
        let binding_event = BindingWatcherEvent::from_watch_event(event);
        self.listener.await_call(FnArgs { data: (binding_event,) }).await;
    }
    // same pattern for on_change (from_change), on_restart, on_close
}
```

`BindingWatcherEvent` wraps an internal enum (`BundleEvent | Change | Restart | Close`) with NAPI-exposed accessor methods (`eventKind()`, `bundleEventKind()`, `bundleEndData()`, etc.) for JS consumption.

### Event Loop Keepalive

`ThreadsafeFunction` uses `Weak = true` (unref'd), so it doesn't prevent Node.js from exiting. `Watcher::wait_for_close()` returns a `Shared<Future>` that resolves when the coordinator finishes — idempotent, so multiple callers (or late callers after completion) all resolve immediately. The NAPI binding exposes this as `waitForClose()` — the pending JS Promise keeps the event loop alive. This replaces the old `setInterval(() => {}, 1e9)` hack.

```
constructor(options, listener)  // creates Watcher with handler, ready to run
run()   → inner.run()           // spawns coordinator (non-blocking)
        → inner.waitForClose()  // pending Promise keeps Node alive
close() → inner.close()         // sends Close msg, awaits shared future
                                // waitForClose() resolves, event loop free to exit
```

### Binding as Thin Wrapper

`BindingWatcher` is intentionally a thin wrapper — it holds a `rolldown_watcher::Watcher` and delegates directly. No state machine, no locking. All lifecycle management lives in the Rust core. The constructor takes both `options` and `listener`, creates the `NapiWatcherEventHandler`, and passes it to `Watcher::new()`. Each NAPI method (`run`, `waitForClose`, `close`) is a direct delegation to the inner watcher. Its only logic beyond type conversion is the `buildDelay` fold below.

### Multi-Config Watcher Options

Each output of each config becomes its own `WatchTask` with its own `FsWatcher`, so each task uses its own `watch.watcher` options, like Rollup's per-task chokidar options. Only the coordinator's debounce window is shared. `BindingWatcher::new()` (`crates/rolldown_binding/src/watcher.rs`) sets it to the largest `buildDelay` across configs, like Rollup.

### Event Emitter

`WatcherEmitter` uses a simple `Map<string, Function[]>` for listener storage (on/off). Async `emit()` dispatches handlers sequentially (`for...of` + `await`) so side effects from earlier handlers (e.g. `result.close()` triggering `closeBundle`) are visible to later handlers. No external dependency needed.

### Event Mapping

Lives in `watcher.ts` (`createEventCallback()` — a standalone function), not in the emitter. The callback is created before the `BindingWatcher` constructor and passed to it alongside options. Maps `BindingWatcherEvent` → Rollup-compatible event objects. Error events carry structured `Vec<BuildDiagnostic>` data from Rust; the binding preserves these diagnostics, and the JS layer converts them via `aggregateBindingErrorsIntoJsError()` before exposing them on Rollup-style event objects.

### End-to-End Flow

```
WatchCoordinator.run_build_sequence()
  → dispatch_event(WatchEvent::BundleEnd(data))
    → await_handler_or_close(handler.on_event(...))
      ├── callback branch:
      │     → NapiWatcherEventHandler.on_event()
      │       → BindingWatcherEvent::from_watch_event(event)
      │       → listener.await_call(binding_event).await → ThreadsafeFunction calls JS
      │     → JS: createEventCallback() receives BindingWatcherEvent
      │       → Maps to RolldownWatcherEvent { code: 'BUNDLE_END', ... }
      │       → emitter.emit('event', mapped_event) → sequential for...of await
      │     → await_call resolves → coordinator continues
      └── close branch:
            → close_notify resolves → dispatch returns close requested
            → coordinator runs handle_close() and completes the close sequence
```

## Configuration

```typescript
interface WatcherOptions {
  skipWrite?: boolean; // Skip bundle.write(). Default: false
  buildDelay?: number; // Coordinator debounce ms. Default: 0
  watcher?: {
    usePolling?: boolean; // Use polling backend. Default: false
    pollInterval?: number; // Polling interval ms. Default: 100
    compareContentsForPolling?: boolean; // Default: false
    useDebounce?: boolean; // FS-level debounce. Default: false
    debounceDelay?: number; // FS-level debounce delay ms. Default: 10
    debounceTickRate?: number; // Debouncer tick rate ms. Default: auto
  };
  include?: StringOrRegExp | StringOrRegExp[];
  exclude?: StringOrRegExp | StringOrRegExp[];
  onInvalidate?: (id: string) => void;
  clearScreen?: boolean; // Clear screen on rebuild. Default: true
}
```

Environment variables set during watch mode:

```
ROLLUP_WATCH=true    // Rollup compatibility
ROLLDOWN_WATCH=true  // Rolldown-specific
```

## Migration Status

Tracks progress from old watcher → new `rolldown_watcher`. Items link to [#6482](https://github.com/rolldown/rolldown/issues/6482) and related issues.

### NAPI + TypeScript Bridge

- [x] Surface setup errors (e.g. `options` hook) as `ERROR` events, not unhandled rejections ([#6482](https://github.com/rolldown/rolldown/issues/6482)) — `createWatcher` isolates per-task setup failures via `Promise.allSettled` and interleaves their `ERROR` events into the initial `START` → … → `END` cycle so valid siblings still build

### Cleanup

- [ ] Remove `reset_closed_for_watch_mode()` hack — see [rust-bundler.md](../rust-bundler/implementation.md) for the `Bundle.close()` design that replaces it
- [ ] Rename `WatcherChangeKind` → `FileChangeEventKind` (type stays in `rolldown_common`)
- [ ] CLI `--watch` mode working with new watcher ([#7759](https://github.com/rolldown/rolldown/issues/7759))

### Missing Features

- [x] Resolver cache invalidation between rebuilds ([#6482](https://github.com/rolldown/rolldown/issues/6482)) — `clear_resolver_cache()` called at start of each rebuild
- [ ] File unwatching — `update_watch_files()` only adds, never removes. Watch set grows monotonically

### Future

- [ ] Non-blocking builds — spawn builds instead of inline `await` (see Unresolved Questions)
- [ ] Incremental builds — `WatchTask::build()` currently does full rebuild via `bundler.write()`
- [ ] Parallel task builds within a single coordinator
- [ ] Bulk-change threshold optimization — For bulk changes (e.g. `git checkout` producing 1000+ file events), we could skip per-file `on_change`/`watchChange` hooks and just do a full rebuild. Rollup doesn't do this — it always calls per-file hooks regardless of volume. This is a potential future optimization if per-file hook overhead becomes a performance issue.

## Related

- [design.md](./design.md) — watch-mode design principles and open questions
- [rust-bundler](../rust-bundler/implementation.md) — Core Bundler struct and `Bundle.close()` design
- [rust-classic-bundler](../rust-classic-bundler/implementation.md) — Rollup API compatibility wrapper
- [module-id](../module-id/implementation.md) — Module ID, path identity, and normalization
- [#6482](https://github.com/rolldown/rolldown/issues/6482) — Watch mode issue collection (tracks all known bugs)
- `crates/rolldown_watcher/` — Implementation
- `crates/rolldown_fs_watcher/` — One public `FsWatcher`; notify backends stay private
- `crates/rolldown_dev/` — Dev mode, uses same actor pattern for reference
- `packages/rolldown/src/api/watch/` — TypeScript API layer
