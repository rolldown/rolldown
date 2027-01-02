# The Dev Engine — Implementation (`rolldown_dev`, Full Bundle Mode)

> **The "why" — the rebuild contract, error-flow, and the four design
> principles** that govern when the engine rebuilds live in
> [design.md](./design.md). This file is the implementation map. Below,
> "Design principle N" refers to design.md; "§N" refers to a section here.

## Summary

The dev engine (`rolldown_dev` crate) is rolldown's dev-mode build
orchestration layer in Full Bundle Mode. It sits between the file watcher
/ dev server and the core `Bundler`, deciding _what_ build to run — an HMR
update, an incremental rebuild, or a full build — and _when_. It also
answers the patch and lazy requests that clients make. It is
structured as a `DevEngine` (the public async API surface) driving a
single message-loop `BundleCoordinator` (a state machine plus a work
queue) that spawns one `BundlingTask` at a time. This document is a map of
that machinery: the component layering, the `CoordinatorMsg` protocol, the
`CoordinatorState` machine, the `TaskInput` work types, and the data-flow
pipelines for file edits, HMR generation, and lazy full-bundle refresh on
browser page loads. It describes **facts** about the current
implementation, not the narrative of any particular change.

---

## 1. Components and layering

The dev engine is built from four cooperating pieces, all in
`crates/rolldown_dev/src/`:

```
                    ┌─────────────────────────────────────────┐
                    │              DevEngine                   │
                    │  (dev_engine.rs)                         │
                    │  - public async API surface              │
                    │  - owns Arc<Mutex<Bundler>>              │
                    │  - owns the coordinator mpsc Sender      │
                    │  - spawns the coordinator task           │
                    └───────────────┬─────────────────────────┘
                                    │  CoordinatorMsg (mpsc)
                                    ▼
                    ┌─────────────────────────────────────────┐
                    │           BundleCoordinator              │
                    │  (bundle_coordinator.rs)                 │
                    │  - single-threaded message loop          │
                    │  - owns CoordinatorState                 │
                    │  - owns queued_tasks: VecDeque<TaskInput>│
                    │  - owns the fs watcher                   │
                    │  - decides WHAT build to run and WHEN    │
                    └───────────────┬─────────────────────────┘
                                    │  spawns
                                    ▼
                    ┌─────────────────────────────────────────┐
                    │             BundlingTask                 │
                    │  (bundling_task.rs)                      │
                    │  - one unit of build work                │
                    │  - locks the Bundler, runs HMR/rebuild   │
                    │  - reports back via CoordinatorMsg       │
                    └───────────────┬─────────────────────────┘
                                    │  calls into
                                    ▼
                    ┌─────────────────────────────────────────┐
                    │               Bundler                    │
                    │  (crates/rolldown/src/bundler/)          │
                    │  - compute_hmr_update_for_file_changes   │
                    │  - incremental_generate / incremental_   │
                    │    write                                 │
                    └─────────────────────────────────────────┘
```

`DevContext` (`dev_context.rs`) is the shared, immutable-ish glue passed
around as `SharedDevContext = Arc<DevContext>`:

```rust
pub struct DevContext {
  pub options: NormalizedDevOptions,
  pub coordinator_tx: CoordinatorSender,   // clone to send messages in
  pub last_task_errored: AtomicBool,
  output_generation: AtomicU64,            // read through `output_generation()`
  pub pull_requests: AtomicU64,
  is_closed: AtomicBool,                   // with `close_event`, read through
  close_event: event_listener::Event,      // `is_closed()` and `closed()`
}
```

- `last_task_errored` — written at the end of every task
  (`BundlingTask::run`); the next HMR compute reads it as
  `last_build_errored` to turn off unchanged-output suppression, and the
  next task reads it to clear the resolver cache (§9c).
- `output_generation` — the HMR generation of the last successful
  build's output (`BundleOutput::hmr_generation`). `BundlingTask::rebuild`
  writes it after the warnings are emitted and before `on_output`, also
  when there is no `on_output`. A pull with no `g` is read as of it
  (see "Inside `render_patch`").
- `pull_requests` — counts the patch and lazy requests (§10, "Pulls
  before the rebuild").
- The closed state — `DevEngine::close` sets it (`mark_closed`), and
  `DevEngine::is_closed` reads it. A running task reads it too, so its
  wait for pulls ends and its rebuild skips on close (§10, "Pulls before
  the rebuild").

The engine keeps **no state per client**. The HMR state that all clients
share is the **HMR session** (`HmrSession`,
`crates/rolldown_common/src/hmr/hmr_session.rs`):

- `epoch` — a random nonzero `u32` that `DevEngine::new` sets
  (`random_epoch` in `dev_engine.rs`, through `Bundler::set_hmr_epoch`).
  A plain `Bundler` without a dev engine has epoch 0.
- `generation` — goes up by 1 for each `Changed` update
  (`begin_rebuild`) and for each engine full reload (`begin_full_reload`).
- `latest` — module stable id → the generation of the last `Changed`
  update that stamped it. A module that never changed has stamp 0.
- `num_by_id` / `id_by_num` — the module numbers. Append-only for the
  whole engine life.
- the catch-up ring — the last 64 `Changed` updates, ids only.
- `min_client_gen` — the oldest client generation the session can still
  bring up to date. A `g` below it gets a reload.

It lives in `SharedHmrSession` (an `Arc<Mutex<_>>` that recovers from a
poisoned lock) on `BundleFactory::hmr_session`, and every `Bundle` gets a
clone. So it survives full builds, failed builds, and cancelled builds.
Every lock is short and taken in sync code only. A client describes
itself in each request instead; see [hmr/design.md](../hmr/design.md)
for why.

### Browser runtime ownership

The HMR plugin appends `experimental.devMode.implement`. The Rust layer
deliberately has no default implementation. The JavaScript API keeps its default
client in `crates/rolldown_plugin_hmr/src/runtime/runtime-extra-dev-default.js`.
`packages/rolldown/build.ts` inlines the common runtime and the default client
into the JS glue as the `__RUNTIME_STRING__` constant, as their exact source text.
`getDefaultDevRuntime` (`packages/rolldown/src/utils/default-dev-runtime.ts`)
substitutes the server address into it. "Exact source" means the text that the
HMR plugin's `transform` hook appends to the runtime module, before oxc parses and
prints it again. Only `build.ts` fills the constant, so running
`getDefaultDevRuntime` from the TypeScript source throws. The package source does
not read files from `crates/`. Rust consumers and the integration test harness
provide the complete implementation explicitly.

The reusable runtime classes are also built as the ESM entry
`rolldown/experimental/runtime`; its package export points at the matching
generated declaration file so custom runtime implementations can import both
the values and their types from one specifier. Vite serves this entry to the
browser as is, so it must be one file with no imports. `buildRuntimeEntry` in
`build.ts` bundles the common runtime with Rolldown. The `inject` option binds
the helper names that the common runtime reads as free variables to
`crates/rolldown/src/runtime/runtime-base.js`, the same helper source the Rust
core includes in generated bundles. Tree shaking drops the helpers the runtime
does not use, and the entry exports only the runtime classes.

The package holds the common runtime twice: bundled in the entry, and as source
text in `__RUNTIME_STRING__`. This is on purpose. The injected copy must be the
exact source, and must not declare the helpers again, because the runtime
module it is appended to already has them. The bundled entry is neither. Both
copies are built from the same file in the same build, so they cannot drift
apart.

### Watch options

The TypeScript `DevWatchOptions` type selects `skipWrite`, `watcher`, `include`,
and `exclude` from `WatcherOptions` and adds the dev-only `enabled` flag. Polling
and debounce settings are nested under `watcher`, including `debounceDelay`. The
dev engine defaults `watcher.useDebounce` to `true` and runs trailing debounce
inside `BundleCoordinator`, keeping `rolldown_fs_watcher`'s per-path
`notify-debouncer-full` off.
Setting `watch.enabled` to `false` disables filesystem watching while allowing
initial and explicit builds. `skipWrite` independently controls disk output.
Rust `DevWatchOptions` and `WatchOption` share the nested
`WatcherFileWatcherOptions` type; only `DevWatchOptions` has an `enabled` flag,
which also defaults to `true`.

### Output format: ESM only

Dev mode only supports `output.format: "esm"`. Only the ESM renderer
(`render_chunk_content` in `crates/rolldown/src/ecmascript/format/esm.rs`)
writes the `registerGraph` prelude (§10). The CJS, IIFE, and UMD renderers
do not, so their output would build with no error, but the browser runtime
would have no module graph and HMR would break.

`verify_raw_options` in `crates/rolldown/src/utils/prepare_build_context.rs`
rejects `cjs`, `iife`, and `umd` when `experimental.devMode` is set, with an
`INVALID_OPTION` error (`InvalidOptionType::UnsupportedDevModeFormat`). The
check runs when the bundler is built, so it covers the `dev()` API, Vite
bundled dev, and Rust callers. Support for other formats is not planned
(rolldown#10902).

### Threading model

- The `BundleCoordinator` runs in **one** dedicated tokio task
  (`DevEngine::run` does `tokio::spawn(coordinator.run())`,
  `dev_engine.rs:115`). Its `run()` is a single `while let Some(msg) =
  self.rx.recv().await` loop, so all coordinator state mutation is
  serialized — there is no lock on `CoordinatorState`, the message loop
  _is_ the lock.
- Each `BundlingTask` runs in its **own** spawned task. The coordinator
  keeps a `Shared` future handle to the currently running one
  (`current_bundling_future`).
- The `Bundler` is shared as `Arc<Mutex<Bundler>>`. A `BundlingTask`
  locks it for the duration of its HMR/rebuild work.
- Communication is via an **unbounded** mpsc channel
  (`unbounded_channel::<CoordinatorMsg>()`, `dev_engine.rs:62`).
  Request/response messages carry a `tokio::sync::oneshot` reply
  channel.

---

## 2. The message protocol — `CoordinatorMsg`

Defined in `types/coordinator_msg.rs`. Every interaction with the
coordinator is one of these messages:

```rust
pub enum CoordinatorMsg {
  WatchEvent(Vec<FsEvent>),                  // fs-watcher event batch (path + kind)
  BundleCompleted {                          // a BundlingTask finished
    error_stage: Option<ErrorStage>,         // None on success; see §10
    has_generated_bundle_output: bool,
    hmr_stage_watch_files: Option<Arc<WatchFiles>>, // see §10 `rebuild`
  },
  ScheduleBuildIfStale { reply: … },         // ask coordinator to drain its queue
  GetState { reply: … },                     // snapshot of coordinator state
  EnsureLatestBundleOutput { reply: … },     // "I need a fresh full bundle"
  TriggerFullBuild,                           // unconditional full build (fire-and-forget)
  GetWatchedFiles { reply: … },              // list of watched paths
  LazyCompiled {                             // a lazy pull merged a scan, or saw a lost update
    watch_files: Arc<WatchFiles>,            // the lazy scan's watch list; see §15
    recover_lost_update: bool,               // a lost HMR update is pending, so queue a build
    reply: …,                                // answered once the files are watched; see §15
  },
  RecoverLostHmrUpdate,                      // a pull with no lazy routes found a lost HMR update; see §9b
  Close,                                     // shut the coordinator down
}
```

Routing happens in `BundleCoordinator::run` (`bundle_coordinator.rs:98-150`):

| Message                    | Handler                                                                                           |
| -------------------------- | ------------------------------------------------------------------------------------------------- |
| `WatchEvent`               | `handle_watch_event` → trailing debounce (or immediate `handle_file_changes`)                     |
| `BundleCompleted`          | `handle_bundle_completed`                                                                         |
| `ScheduleBuildIfStale`     | flush pending debounced watch events, `schedule_build_if_stale`, reply with result                |
| `GetState`                 | `create_state_snapshot`, reply                                                                    |
| `EnsureLatestBundleOutput` | flush pending debounced watch events, `ensure_latest_bundle_output`, reply                        |
| `TriggerFullBuild`         | clear pending debounced watch events, `trigger_full_build` (no reply)                             |
| `GetWatchedFiles`          | reply with the watched paths of the watcher                                                       |
| `LazyCompiled`             | watch its files, reply; if `recover_lost_update`, recover; handle edits made after the read       |
| `RecoverLostHmrUpdate`     | `queue_lost_update_recovery`: queue an empty `Rebuild` (unless the queue has a task) and schedule |
| `Close`                    | clear pending debounced watch events, await running task, then `break` the loop                   |

The producers:

- The **fs watcher** sends `WatchEvent`. The watcher event handler is
  created by `BundleCoordinator::create_watcher_event_handler` and wired
  to the same `coordinator_tx`.
- A finishing **`BundlingTask`** sends `BundleCompleted` from its
  `run()` (`bundling_task.rs:73-78`).
- The **`DevEngine`** sends `ScheduleBuildIfStale`, `GetState`,
  `EnsureLatestBundleOutput`, `GetWatchedFiles`, `LazyCompiled`,
  `Close` on behalf of its public API callers (the dev server, HTTP
  middleware, the pull route, etc.).

---

## 3. `CoordinatorState` — the scheduler state machine

Defined in `types/coordinator_state.rs`:

```rust
pub enum CoordinatorState {
  Initialized,
  Idle,
  FullBuildInProgress,
  FullBuildFailed,
  InProgress,
  Failed { last_error_stage: ErrorStage },
}
```

It is a single `Copy` enum field on `BundleCoordinator`, mutated only via
`set_initial_build_state` (`bundle_coordinator.rs:445`). It splits into
two halves joined by `Idle`:

- **Initial-full-build half** — `Initialized`, `FullBuildInProgress`,
  `FullBuildFailed`. Concerns the very first build.
- **Steady-state half** — `Idle`, `InProgress`, `Failed`. Concerns every
  build after the initial one succeeded.

### State meanings

| State                         | Meaning                                                                                     |
| ----------------------------- | ------------------------------------------------------------------------------------------- |
| `Initialized`                 | Constructed but `run()` not yet entered. Transient.                                         |
| `FullBuildInProgress`         | The initial `TaskInput::FullBuild` is running.                                              |
| `FullBuildFailed`             | The initial full build errored. No usable output exists at all.                             |
| `Idle`                        | No build running; last build (if any) succeeded.                                            |
| `InProgress`                  | An incremental task (`Hmr` / `HmrRebuild` / `Rebuild`) is running.                          |
| `Failed { last_error_stage }` | The last incremental task errored; `last_error_stage` records which stage produced it (§7). |

### Transition map

Edges are grouped by what drives them: **scheduling** (a queued task
starts), **completion** (`BundleCompleted`), **file-change recovery**, and
the **rebuild triggers** that enqueue work without a file change
(access-driven `EnsureLatestBundleOutput`, a lazy pull's `LazyCompiled`,
manual `TriggerFullBuild`). Every rebuild trigger enqueues a task and then
calls `schedule_build_if_stale`, which is the actual state-mutation site
(§8) — so while a build is already running, a trigger only appends to the
queue and the transition happens when the current task completes and the
queue drains.

```mermaid
stateDiagram-v2
    state "Failed { stage }" as Failed

    [*] --> Initialized : new()
    Initialized --> Idle : run() startup<br/>queue FullBuild + schedule

    %% scheduling: schedule_build_if_stale pops a queued task and starts it
    Idle --> FullBuildInProgress : schedule pops FullBuild
    Idle --> InProgress : schedule pops Rebuild / Hmr / HmrRebuild

    %% completion: BundleCompleted
    FullBuildInProgress --> Idle : completed ok → schedule if queued
    FullBuildInProgress --> FullBuildFailed : completed err → schedule if queued
    InProgress --> Idle : completed ok → schedule
    InProgress --> Failed : completed err<br/>(records stage)

    %% file-change recovery from a failed build
    FullBuildFailed --> FullBuildInProgress : file change<br/>queue FullBuild
    Failed --> InProgress : file change<br/>queue Hmr / HmrRebuild

    %% rebuild triggers (no file change)
    Idle --> InProgress : EnsureLatestBundleOutput when stale<br/>queue empty Rebuild
    Idle --> InProgress : RecoverLostHmrUpdate, or LazyCompiled with recover_lost_update<br/>queue empty Rebuild
    Failed --> InProgress : RecoverLostHmrUpdate, or LazyCompiled with recover_lost_update<br/>queue empty Rebuild
    Idle --> FullBuildInProgress : TriggerFullBuild<br/>clear queue + FullBuild
    Failed --> FullBuildInProgress : TriggerFullBuild
    FullBuildFailed --> FullBuildInProgress : TriggerFullBuild
```

### Where each transition lives

These are the `set_initial_build_state` call sites — the single mutation
point, a convenient place to observe every transition.

| Transition                                                         | Site                                           |
| ------------------------------------------------------------------ | ---------------------------------------------- |
| `Initialized → Idle`                                               | `run()` startup, `bundle_coordinator.rs:84-87` |
| `Idle/Failed/FullBuildFailed → FullBuildInProgress` / `InProgress` | `schedule_build_if_stale`, `:378-380`          |
| `FullBuildInProgress → FullBuildFailed`                            | `handle_bundle_completed`, `:286`              |
| `FullBuildInProgress → Idle`                                       | `handle_bundle_completed`, `:291`              |
| `InProgress → Failed { last_error_stage }`                         | `handle_bundle_completed`, `:311`              |
| `InProgress → Idle`                                                | `handle_bundle_completed`, `:316`              |

### What enqueues a rebuild

Each of these enqueues a `TaskInput` and calls `schedule_build_if_stale`;
the state mutation itself is the `schedule_build_if_stale` row above. They
are the distinct ways a build gets initiated — a file change is only one
of them.

| Trigger                                                                              | Enqueues                                           | Resulting state       | Site                                                |
| ------------------------------------------------------------------------------------ | -------------------------------------------------- | --------------------- | --------------------------------------------------- |
| File change, steady state (`Idle` / `InProgress` / `Failed`)                         | `Hmr` or `HmrRebuild`                              | `InProgress`          | `handle_file_changes`, `:202`                       |
| File change, `FullBuildFailed`                                                       | `FullBuild` (clears the stash)                     | `FullBuildInProgress` | `handle_file_changes`, `:248`                       |
| Browser access while stale (`EnsureLatestBundleOutput`)                              | empty-files `Rebuild`                              | `InProgress`          | `ensure_latest_bundle_output`, `:401` (push `:419`) |
| Lazy pull while an HMR update is lost (`LazyCompiled { recover_lost_update: true }`) | empty-files `Rebuild`, only when nothing is queued | `InProgress`          | `queue_lost_update_recovery`, `:182`                |
| Pull with no lazy routes while an HMR update is lost (`RecoverLostHmrUpdate`)        | empty-files `Rebuild`, only when nothing is queued | `InProgress`          | `queue_lost_update_recovery`, `:182`                |
| Manual full build (`TriggerFullBuild`)                                               | clears queue, `FullBuild`                          | `FullBuildInProgress` | `trigger_full_build`, `:457`                        |

Any other lazy pull enqueues nothing (`LazyCompiled { recover_lost_update: false }`
only registers watch files, unless a file changed after the scan read it):
no page loads a lazy route from the build output, and the graph already holds the route for the next build (see
[Repeat Visits](../lazy-compilation/design.md#6-repeat-visits)).

---

## 4. The coordinator run loop and startup

`BundleCoordinator::run` (`bundle_coordinator.rs:80-151`):

1. Asserts it starts in `Initialized`; otherwise logs an error and
   returns.
2. Pushes a `TaskInput::FullBuild` into `queued_tasks`, sets state to
   `Idle`, calls `schedule_build_if_stale()` — this kicks off the
   initial build (`Idle → FullBuildInProgress`).
3. Enters the `while let Some(msg) = self.rx.recv().await` loop,
   dispatching each `CoordinatorMsg` as in §2.
4. On `Close`, awaits any running `BundlingTask` (so it doesn't panic
   trying to send `BundleCompleted` into a dropped channel) and breaks.

`BundleCoordinator::new` initializes: `state = Initialized`,
`queued_tasks = []`, `has_stale_bundle_output = true`,
`current_bundling_future = None`.

---

## 5. `TaskInput` — the unit of queued work

Defined in `types/task_input.rs`. The coordinator's work queue is
`queued_tasks: VecDeque<TaskInput>`.

```rust
pub enum TaskInput {
  FullBuild,                              // full build (initial or recovery)
  Rebuild     { changed_files: … },       // incremental rebuild, no HMR patch
  Hmr         { changed_files: … },       // HMR patch only, no rebuild
  HmrRebuild  { changed_files: … },       // HMR patch AND incremental rebuild
}
```

### Predicates

```rust
requires_full_rebuild()      // true only for FullBuild
requires_rebuild()           // true for FullBuild | Rebuild | HmrRebuild
require_generate_hmr_update()// true for Hmr | HmrRebuild
```

These predicates drive the bundling task's behavior (see §8) and the
coordinator's state choice (see §7).

### Mergeability — `is_mergeable_with` / `merge_with`

When the coordinator pops a task it greedily merges adjacent compatible
tasks from the front of the queue. The rules:

| First task   | Merges with           | Result                                         |
| ------------ | --------------------- | ---------------------------------------------- |
| `FullBuild`  | anything              | stays `FullBuild` (absorbs everything)         |
| `Rebuild`    | only `Rebuild`        | `Rebuild` with unioned `changed_files`         |
| `Hmr`        | `Hmr` or `HmrRebuild` | unioned files; `Hmr+HmrRebuild` → `HmrRebuild` |
| `HmrRebuild` | `Hmr` or `HmrRebuild` | `HmrRebuild` with unioned files                |

`Rebuild` and `Hmr`/`HmrRebuild` are **not** mergeable with each other —
an incremental rebuild task pulls in files not intended for HMR
generation, so they must stay separate. `FullBuild` absorbing everything
means a burst of any task types collapses into a single `FullBuild` if
one is present.

---

## 6. From fs event to queued task — `handle_watch_event`

`handle_watch_event` (`bundle_coordinator.rs`) receives an `FsEvent` batch
from `rolldown_fs_watcher`. The events already carry the `WatcherChangeKind`:
`rolldown_fs_watcher` maps notify events the same way for build watch and
bundled dev, reports files only (directory events are expanded or dropped),
reports a missing path as `Delete`, drops metadata changes that cannot be a
write, and splits a `Name(Both)` rename into `Delete`+`Create`. See "Notify
Event Mapping" in `internal-docs/watch-mode/implementation.md` for the table.

`DevEngine::new` leaves `rolldown_fs_watcher`'s `notify-debouncer-full` off
(`use_debounce: false`) because `notify-debouncer-full` expires events per path
independently (splitting multi-file edits across batches when a poll or OS tick
lands between writes) and polls on a fixed tick while idle. Instead, when
`use_debounce && debounce_delay > 0`, `BundleCoordinator` accumulates events in
`pending_watch_events` using the same `merge_change_kind` consolidation table
as `rolldown_watcher` (`Create`+`Update`→`Create`, `Create`+`Delete`→removed,
`Delete`+`Create`→`Update`) behind a single shared trailing `debounce_deadline`.
Each incoming `WatchEvent` extends the deadline; the `select_biased!` loop
flushes the coalesced batch into `handle_file_changes` on timeout (or
immediately on `ScheduleBuildIfStale` / `EnsureLatestBundleOutput`), and clears
it on `TriggerFullBuild` or `Close`. When `use_debounce` is `false` or
`debounce_delay == 0`, `handle_watch_event` dispatches straight through to
`handle_file_changes`.

---

## 7. `handle_file_changes` — per-state queueing

`handle_file_changes` (`bundle_coordinator.rs:197-237`) decides what
`TaskInput` a file change becomes, keyed on the current state:

```
state                                 → action
─────────────────────────────────────────────────────────────────
FullBuildInProgress                   → stash files into
                                        queued_file_changes_waited_
                                        for_full_build (no task queued)
Idle | InProgress                     → queue Hmr (or HmrRebuild if
                                        rebuild_strategy == Always),
                                        then schedule_build_if_stale()
Failed { last_error_stage: Hmr }      → queue Hmr (or HmrRebuild if
                                        rebuild_strategy == Always),
                                        then schedule_build_if_stale()
Failed { last_error_stage: Rebuild }  → queue HmrRebuild
                                        (unconditional — Rebuild-stage
                                        failure must rebuild),
                                        then schedule_build_if_stale()
FullBuildFailed                       → clear queued_file_changes,
                                        queue TaskInput::FullBuild,
                                        then schedule_build_if_stale()
Initialized                           → error log, ignored
```

Notes:

- During `FullBuildInProgress`, file changes are not turned into tasks;
  they are stashed and replayed when the full build succeeds
  (`handle_bundle_completed` `:269-273` calls `handle_file_changes` with
  the drained set). Their task queues behind any task queued during the
  full build (§11).
- `Idle` and `InProgress` behave identically — both queue `Hmr`
  (or `HmrRebuild` under `Always`).
- `Failed` discriminates on `last_error_stage`. An `Hmr`-stage failure
  recovers by re-running the same Hmr task (the `watch_change` hook and
  HMR computation get a second chance). If the failed update had already
  merged its edit into the graph, the task becomes a full build with a
  full reload instead (§9b). A `Rebuild`-stage failure left
  the bundle output stale w.r.t. source, so the recovery task must
  include a rebuild — `HmrRebuild` regardless of `rebuild_strategy`.
  This realizes [design.md](./design.md) principle 3's corollary.
- The `Always` vs non-`Always` choice for `Hmr` vs `HmrRebuild` is the
  `rebuild_strategy` option (see §9). Only the `Idle`, `InProgress`, and
  `Failed { Hmr }` arms honor it; `Failed { Rebuild }` overrides it.
- `FullBuildFailed` is the one state whose file-change handling queues a
  `FullBuild`. Stage tracking is unnecessary because a full rebuild
  covers every stage by construction.

---

## 8. `schedule_build_if_stale` — popping, merging, spawning

`schedule_build_if_stale` (`bundle_coordinator.rs:303-372`) is the bridge
from `queued_tasks` to a running `BundlingTask`. Behavior by state:

| State                                 | Behavior                                                                                       |
| ------------------------------------- | ---------------------------------------------------------------------------------------------- |
| `Initialized`                         | error log, returns `None`                                                                      |
| `FullBuildInProgress` / `InProgress`  | a build is already running — returns the existing `current_bundling_future`, schedules nothing |
| `Idle` / `FullBuildFailed` / `Failed` | pops the front task, greedily merges adjacent mergeable tasks, spawns a `BundlingTask`         |

When it spawns a task:

1. Pop the front `TaskInput`.
2. While the next queued task `is_mergeable_with` it, `merge_with` it.
3. Construct a `BundlingTask`.
4. If `task_input.requires_full_rebuild()` → state `FullBuildInProgress`;
   else → state `InProgress`.
5. `tokio::spawn` the task's `run()` as a `Shared` future; store it in
   `current_bundling_future`.

The key invariant: at most one `BundlingTask` runs at a time. While one
runs, the coordinator is in `*InProgress` and new file changes only
append to `queued_tasks`; they are drained when the current task
finishes (see §11).

---

## 9. `RebuildStrategy` and the tsconfig upgrade to `FullBuild`

`RebuildStrategy` (`crates/rolldown_dev_common/src/types/rebuild_strategy.rs`):

```rust
pub enum RebuildStrategy {
  Always,   // incremental rebuild ALWAYS issued after HMR
  Never,    // (default) never rebuild after HMR
}
```

### 9a. At queue time (`handle_file_changes`)

```rust
let task_input = if rebuild_strategy.is_always() {
  TaskInput::HmrRebuild { changed_files }   // Always
} else {
  TaskInput::Hmr { changed_files }          // Never
};
```

`Always` commits to a rebuild up front. `Never` queues an HMR-only task.
This is the only place the strategy is read (`bundle_coordinator.rs:212`
and `:231`).

The engine never decides from the HMR result that an update needs a full
page reload: the HMR boundary decision lives in the browser (see
[hmr/design.md](../hmr/design.md)), so HMR generation never changes the
task kind (`bundling_task.rs:204-224`). Only the §9b upgrade, which runs
before HMR generation, turns an `Hmr` task into a `FullBuild`. A patch-only
task leaves `has_stale_bundle_output` set (§12); a client that reloads
itself lands on the stale-access regeneration path (§13).

### 9b. At run time (`bundling_task.rs:136-202`) — the full-reload upgrade

Before HMR generation, the bundling task upgrades itself to a full build
in three cases, which no patch or partial scan can express:

- **A changed file is a known tsconfig**, or a file that one extends. Such
  an edit changes how every module the tsconfig governs is transformed. The
  task first clears the resolver cache and the transform tsconfig cache.
- **An earlier HMR update was lost** (`Bundler::has_lost_hmr_update`, any
  task kind). The update merged its edit into the graph and then failed,
  for example in `apply_module_side_effects_overrides`, so no client
  heard of it. The
  next update would not list that edit: the graph already has it, so it
  no longer counts as changed. A `FullBuild` task needs the reload too: the
  full build that recovers from a failed full build gets no reload from
  Vite unless one is pending. Sending the lost update again would also
  have to carry the modules it added and the imports it added, so the
  engine reloads instead. Such failures are
  rare (a throwing plugin callback), so one reload is cheap. A failure
  before the merge (a syntax error) is not lost: nothing merged, and
  `pending_rescans` retries the file. A lazy compile and a partial
  rebuild mark a loss too, when they fetch a module of
  `ScanStageCache::fetch_when_reached` again and the module's code
  changed (see
  [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md),
  "Files that no entry reaches"). For the reasons behind this
  design, see [design.md](./design.md#lost-hmr-updates).
- **An HMR task finds no snapshot** (`Hmr` or `HmrRebuild`,
  `!Bundler::has_snapshot`). Some failed full builds empty the cache (see
  [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md),
  "Cache integrity on a failed build"), so there is no graph to patch. A
  `Failed{Rebuild}` state queues `HmrRebuild`, but a change that arrives
  while the failing build runs is queued as `Hmr` (state `InProgress`,
  `RebuildStrategy::Never`).
  Without the upgrade, that `Hmr` task would send a `FullReload` and run
  no build. Vite holds a `FullReload` until a successful `onOutput`, so
  the clients would stay on the error until a later build succeeds.

In all three cases the task then:

1. calls `Bundler::begin_hmr_full_reload` before anyone is told.
   Modules can change on this path with no stamp, so the session
   advances the generation, clears the catch-up ring, and sets
   `min_client_gen` to the new generation. A tab that still runs the
   older output gets `Reload` from its next request. A push does not
   check this floor, so Vite keeps the reload pending until a build
   succeeds (see [hmr/design.md](../hmr/design.md#failure-policy));
2. sends `HmrUpdate::FullReload` with the reason (`"tsconfig change"`,
   `"an earlier hot update failed"` or `"the last full build failed"`) to
   every connected client through
   `on_hmr_updates` — the only full reloads the engine itself
   originates. A `FullBuild` task has no changed files, so its
   `changedFiles` is `["*"]`: Vite ignores an update with an empty
   `changedFiles`. This is a workaround until Vite delivers a
   `FullReload` with no changed files;
3. **rewrites its own input** to `TaskInput::FullBuild`
   (`bundling_task.rs:200`), so the rebuild runs with `ScanMode::Full`
   (§10) and HMR generation is skipped. A successful full build clears
   the lost-update flag (see
   [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md)).

Pinned by `a_lost_update_reloads_the_clients_onto_a_full_build` in
`dev_engine.rs`: a lost update (`Bundler::lose_hmr_update_for_testing`
stands for a step that fails after the merge), then the `FullReload`, a
`Reload` for a request from before it, and two hot updates after the full
build. `a_pull_while_an_update_is_lost_reloads_every_client` and
`a_pull_after_a_failed_recovery_queues_no_build` pin the pull in
the window (see "The lost-update window" below). The `tsconfig_change`,
`tsconfig_extends_change` and `reload_after_lost_full_reload` HMR fixtures cover
the tsconfig case.

Consequence: the `TaskInput` variant the coordinator queued is not
necessarily the variant that runs. A coordinator-queued `Hmr` can become
a `FullBuild` mid-task; the coordinator still sees it as an `InProgress`
task and closes it out through the `InProgress` arm of §11.

#### The lost-update window

A lost update stays pending from the failure until the first successful
full build. Every task that starts in that window is upgraded, whatever
started it:

| Trigger                                                                    | Task                                    |
| -------------------------------------------------------------------------- | --------------------------------------- |
| A file change                                                              | `Hmr` / `HmrRebuild`                    |
| A pull with no lazy routes (`RecoverLostHmrUpdate`)                        | empty `Rebuild`, only if no task queued |
| A lazy pull, scanned or not (`LazyCompiled { recover_lost_update: true }`) | empty `Rebuild`, only if no task queued |
| Vite page access while `Failed{Hmr}` (`triggerBundleRegenerationIfStale`)  | `FullBuild`                             |
| Manual retry (`trigger_full_build`, `bundle_coordinator.rs:452`)           | `FullBuild`                             |

So a lazy route opened in one tab reloads every tab. This is intended.
The tabs reload only after the full build succeeds, and that output has
the lost edit, so every tab lands on correct code.

A pull with no lazy routes in the window gets `Reload` and no payload
(`DevEngine::render_patch`). The graph holds the lost edit with no stamp,
so a payload could mix it with modules that the client already ran.
Example: the update of generation 1 changed `a.js`. A later edit changed
`a.js` and `b.js`, and it was lost. A client pulls generation 1 late, so
the payload carries `a.js`, rendered from the graph with the lost edit.
`b.js` still has its old stamp, so the payload leaves it out, and the
client runs the new `a.js` next to the old `b.js`.

```mermaid
flowchart TD
  R[pull] --> C{pull_have: reload reason?}
  C -->|Some| A[Reload, queue nothing]
  C -->|None| L{lost update pending?}
  L -->|no| P[payload]
  L -->|yes| Z{lazy routes?}
  Z -->|no| B[Reload + RecoverLostHmrUpdate]
  Z -->|yes| S[payload + LazyCompiled with recover_lost_update]
```

Before it answers, the pull sends `RecoverLostHmrUpdate`, and the
coordinator queues the recovery (`queue_lost_update_recovery`). A queued
task of any kind already recovers, so the coordinator adds the empty
`Rebuild` only to an empty queue. If a task is running, also a full
build, the queued task starts when that task completes (§11). The task decides at run time: if an
earlier task recovered first, the `Rebuild` is a partial rebuild with
no changes, not a second full build.

A pull with lazy routes in the window is still served, and its
`LazyCompiled` message starts the same recovery
(`queue_lost_update_recovery`). A page can run a lazy `import()` while it
boots, so a `Reload` answer there could reload that page again and again
while the full build keeps failing.

The upgrade never repeats by itself. Each full build needs one of the
triggers above:

- A failed upgraded build ends the task as `Failed{Rebuild}` (queued as
  `Hmr`, `HmrRebuild` or `Rebuild`) or `FullBuildFailed` (queued as
  `FullBuild`). The flag stays set.
- `handle_bundle_completed` (`bundle_coordinator.rs:259`) schedules only
  tasks that are already queued. It queues nothing new.
- `ensure_latest_bundle_output` (`bundle_coordinator.rs:396`) schedules
  nothing in a failed state.
- Only the first pull of each lost update queues a task, lazy or not. The
  recovery task calls `begin_hmr_full_reload` before it builds, so every
  client from before it is too old. `DevEngine::render_patch` checks
  the reload reason (`DevEngine::pull_have`) before the lost-update
  flag, so such a pull gets `Reload` and queues nothing, also after
  the full build failed.
- A `Reload` answer to a pull does not reload the tab at once.
  Vite's runtime sends `vite:bundled-dev:reload-needed`, and Vite sends
  the reload only after a successful build. So the reloaded page cannot
  send a new request while the full build keeps failing.
- Vite's page-access trigger fires only when `lastErrorStage` is `Hmr`,
  so a failed upgraded build does not start it again.
- Vite keeps the pending reload when the build fails (`onOutput` error)
  and sends it after the first successful `onOutput`, so no tab reloads
  onto failed output. A reload could start a new lazy pull, and no
  reload goes out after a failed build, so the lazy-route trigger does
  not repeat either.

Triggers that arrive while a full build runs are queued, and the next
`FullBuild` absorbs them (`TaskInput::merge_with`). So there is at most
one full build per trigger, often fewer.

`queue_lost_update_recovery` queues an empty `Rebuild`, not a
`FullBuild`, also for a lazy pull. A pull reads the flag under the
bundler lock, and a task that waits for the lock behind
it can recover the update and clear the flag before the coordinator
runs the queued task. A queued `FullBuild` would then absorb the next
`Hmr` task and drop its changed files: no update and no reload would go
out for that edit. A `Rebuild` does not merge with `Hmr`, and when the
flag is clear by the time it runs, it only builds the output again. The test is
`a_late_lazy_recovery_does_not_absorb_the_next_edit` (`dev_engine.rs`).

### 9c. Resolver cache invalidation at run time (`bundling_task.rs:80-89`, `:157-162`)

oxc_resolver caches every filesystem lookup, misses as well as hits, and
its only invalidation is the whole-cache `clear_cache()`
(`Bundler::clear_resolver_cache`, which also clears rolldown's
`package_json_cache`). A task that does not clear it resolves every
import against what earlier tasks saw on disk. So a deleted file that is
still imported keeps resolving and the round ends in a silent `Noop`, and
a created file keeps failing to resolve
([#10487](https://github.com/rolldown/rolldown/issues/10487)).

The same block as the §9b tsconfig check clears the resolver cache when:

1. the task is a `FullBuild` or a tsconfig changed (§9b, together with
   the transform tsconfig cache);
2. otherwise, `should_clear_resolver_cache()` holds:
   - a changed file is a `Create` or a `Delete`;
   - a watched changed file is named `package.json` (its `exports`,
     `main` and similar fields steer resolution). Core watches only
     module files and tsconfigs, so this covers JSON imports and files a
     plugin adds with `addWatchFile`;
   - `last_task_errored` is set. The failed task may have cached the miss
     that made it fail, and the file can come back without a `Create`.
     Only loaded files are watched, so creating a file that was never
     imported sends no event, and recovery comes from an edit to its
     importer, the same flow build watch mode documents
     ([watch-mode/implementation.md](../watch-mode/implementation.md),
     "Missing File Recovery"). Without this rule that edit resolves from
     the cached miss and fails again. A recreate reported as an `Update`
     recovers the same way.

Plain `Update` batches keep the cache, so the common edit loop pays no
extra resolution cost. Editors that save by renaming a temp file over
the target report a `Create` for it (§6), so each such save clears the
cache. Build watch mode clears before every rebuild instead
(`crates/rolldown_watcher/src/watch_task.rs`). Per-path invalidation
would need a new oxc_resolver API.

`viteTransformPlugin` has its own resolver, which caches tsconfig files.
`Bundler::clear_resolver_cache` does not clear it, so the plugin clears it
itself (`crates/rolldown_plugin_vite_transform/src/lib.rs`):

- in `build_start`, before every full or partial scan;
- in `watch_change`, when the path is a tsconfig, or a file it extends,
  that the plugin passed to `addWatchFile`. HMR and lazy compiles run no
  `build_start`.

With Rolldown's own `tsconfig` option off, such a tsconfig is not a known
tsconfig (§9b), so its edit takes the normal HMR path: the HMR stage
fetches the modules that depend on it again. The two tests "an edit of …
gives an HMR patch and a rebuild with viteTransformPlugin" in
`packages/rolldown/tests/dev/dev-watch.test.ts` cover an edit of the
tsconfig and an edit of a file it extends.

Known gap: an HMR scan or a lazy compile can start after a tsconfig edit
but before the task for its event runs. It then reads the old tsconfig, and
the persistent cache can save that output under the key of the new
tsconfig. Rolldown's own transform tsconfig cache has the same gap.

---

## 10. `BundlingTask` — executing one unit of work

`BundlingTask::run` (`bundling_task.rs:103-124`) calls `run_inner`,
stores `DevContext::last_task_errored`, then sends `BundleCompleted` back
to the coordinator with three fields:

- `error_stage: Option<ErrorStage>` — `None` on success; on error,
  identifies which stage produced it.
- `has_generated_bundle_output: bool` — equals `has_rebuild_happen`,
  i.e. whether the task actually performed a rebuild.
- `hmr_stage_watch_files` — the watch list the HMR stage wrote to, when
  the rebuild that followed replaced it; `None` otherwise. See `rebuild`
  below.

### Stage classification

`BundlingTask` tracks two independent flags during `run_inner`
(`hmr_errored`, `rebuild_errored`) and derives the reported
`Option<ErrorStage>` via the precedence **`Rebuild > Hmr`**:

| `rebuild_errored` | `hmr_errored` | reported `error_stage` |
| ----------------- | ------------- | ---------------------- |
| `true`            | any           | `Some(Rebuild)`        |
| `false`           | `true`        | `Some(Hmr)`            |
| `false`           | `false`       | `None`                 |

`Rebuild` wins because one task can fail in both stages: an `HmrRebuild`
task whose HMR generation errors still continues to the rebuild when a
callback received the error (§16c), and the rebuild can then fail too.
In that case both flags are set; reporting `Rebuild` is conservative —
the next file change forces a rebuild, which is what's needed to confirm
the fix.

Set sites:

| `run_inner` site                          | flag set          |
| ----------------------------------------- | ----------------- |
| `plugin_driver.watch_change` hook failure | `hmr_errored`     |
| `generate_hmr_updates` failure            | `hmr_errored`     |
| `rebuild()` (`incremental_*`) failure     | `rebuild_errored` |

`watch_change` failures classify as `Hmr` because the next `Hmr` task
re-runs the hook against the new changed files — sufficient retry
without forcing a rebuild.

`run_inner` (`bundling_task.rs:126-230`) does, in order:

1. **`watchChange` plugin hook** — for each changed file, calls
   `plugin_driver.watch_change` on the last bundle handle.
2. **Full-reload check** — the §9b upgrade: a changed tsconfig, a lost
   HMR update, or an HMR task with no snapshot sends a `FullReload` to
   every client and rewrites the input to `FullBuild`. The same block
   clears the resolver cache per §9c.
3. **HMR generation** — if `require_generate_hmr_update()`, calls
   `generate_hmr_updates`.
4. **Rebuild** — if `requires_rebuild()`: when step 3 pushed a
   `Changed` update, first waits for the consumer and for the pulls
   ("Pulls before the rebuild" below). Then calls `rebuild()`, which
   takes the bundler lock, skips the build when the engine is closed,
   and otherwise sets `has_rebuild_happen = true` and builds.

### `generate_hmr_updates` (`bundling_task.rs`)

- Locks the `Bundler`.
- Calls `bundler.compute_hmr_update_for_file_changes(...)` with the
  changed files, `last_build_errored`, and `hot_update`.
  `last_build_errored` is `DevContext::last_task_errored`;
  `hot_update` is the dev option. The HMR stage also turns the hook on
  when `experimental.devMode.hotUpdate` is set (`hmr_stage.rs`, step 1).
- The result is one `HmrUpdate` for every client: `Changed`, `Noop`, or
  an error. There is no per-client work. Vite adds its own per-connection
  `seq` when it broadcasts the update.
- On error, sets `self.hmr_errored = true`.
- Drains emitted assets through `on_additional_assets` (§17), then
  invokes the `on_hmr_updates` callback if configured, with
  `(update, changedFiles)`. The callback returns `HmrUpdatesHandled`, a
  future that ends when the consumer handled the update. For a
  `Changed` update the task keeps it for the wait before the rebuild.

### Inside `compute_hmr_update_for_file_changes` (`hmr_stage.rs`)

When the cache has no snapshot, the stage returns a `FullReload` for every
client and stops. The dev engine does not reach this: `run_inner` upgrades
such a task to a full build first (§9b). The check is for direct callers of
`Bundler::compute_hmr_update_for_file_changes`. See
[bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md)
("Cache integrity on a failed build").

Per changed file:

1. **Default affected set** — the file's own module, plus every module
   that registered the file with `addWatchFile` (transform
   dependencies), in a stable order: own module first, then
   registrants sorted by stable id.
2. **`hotUpdate` plugin chain** (dev-only, off by default) — runs only
   when `experimental.devMode.hotUpdate` or the `hotUpdate` dev option
   is `true`. It stays off until
   file-to-module invalidation is complete (rolldown/rolldown#10714),
   because the set the hook receives is not yet correct for query-variant
   modules. When enabled, plugins run in hook order and each may replace
   the set. Module ids cross the hook
   slash-normalized, in the same convention as `file`; returned ids
   with native separators still round-trip. An empty return suppresses
   this file's update. Ids the graph does not know are dropped. Lazy-compilation
   proxies and runtime modules are hidden from the hook in both
   directions. A hook error fails the whole batch: the update errors
   and none of the batch's edits reach the graph. Unlike a failed
   scan, nothing is queued in `pending_rescans`, so the lost edits
   reach the graph only when a later change touches those files
   again — the same contract as `watchChange`.
   The builtin `import.meta.glob` plugin uses this chain. See
   [import-meta-glob](../import-meta-glob/implementation.md).
3. **Delete handling** — `ScanStageCache::deleted_paths` holds the
   files that a delete removed, until a create or update event brings
   them back. The stage updates it from the whole batch before it
   handles any file, so a folder delete is handled as one. A delete of
   an earlier batch still counts. A watcher can report a folder delete
   in several batches. The deleted modules stay in the graph with their
   last code, so a later batch can reach them from a file they import.
   A module counts as deleted (`ScanStageCache::is_deleted_module`)
   when its id is such a path, or such a path plus a query or fragment:
   the file's own module, its `?query` variants (`dep.js?split`,
   rolldown#11970) and the lazy proxies of both. A configured entry
   never counts: the config still needs it, so the update fetches it and
   reports the missing file until the file is back. An entry that a
   plugin emitted counts like any other module, because the cache keeps
   it after the plugin stops emitting it.
   - A deleted module is not fetched again. The update starts from its
     importers instead, and an importer that counts as deleted too
     passes this on to its own importers.
   - A missing file still reports its error when an importer still
     imports it, because the importer's resolution fails.
   - A deleted module leaves `pending_rescans`, and
     `ScanStageCache::still_needed` keeps none, so a failed scan never
     queues one. A partial scan that retries `pending_rescans` drops a
     deleted module too: a rebuild can queue one from
     `pending_build_rescans`.
   - A failed scan queues only the files that an entry still reaches
     (`ScanStageCache::still_needed`). It marks the other files, and the
     modules above them, to be fetched again when an import reaches them
     (`ScanStageCache::fetch_when_reached`, see
     [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md),
     "Cache integrity on a failed build"). The walk passes through a
     deleted module, because an importer that fails to resolve it keeps its
     old edges. So a broken file that only a deleted module imports stays
     queued while an entry still imports the deleted file. Otherwise the
     broken file is marked, and its error comes back when the deleted file
     comes back and an entry imports it.
   - The update fetches the live importers of a deleted file also when no
     entry reaches them. An importer that still imports the file then
     fails the update once. The failed scan does not queue it, so the next
     update works. Example: `main.js` lazily imports `x.js`, `x.js` lazily
     imports `y.js`, `y.js` lazily imports `dep.js?split`, and all routes
     were visited. A batch deletes `dep.js`, and the same batch or an
     earlier one removes the import from `main.js`. The update fetches
     `y.js` and fails once.
   - A partial rebuild does not fetch a deleted file either. It fetches
     the file's live importers in its place, as the HMR stage does
     (`changed_resolved_ids` in `crates/rolldown/src/stages/scan_stage.rs`,
     `ScanStageCache::add_live_importers_of_deleted`). So an importer
     that still imports the file reports it, also when a `hotUpdate` hook
     kept the HMR stage from fetching it.
   - The next compile of a deleted lazy route scans and reports the
     missing file (see
     [lazy-compilation/design.md](../lazy-compilation/design.md#6-repeat-visits)).
   - A watcher can report a file's delete in a later batch than the
     delete of a file it imports. The first batch then fetches the
     importer from a missing file and fails once. The next batch
     handles the delete.
   - Tests: the `delete_query_variant_*` fixtures in
     `crates/rolldown/tests/rolldown/topics/hmr/`,
     `lazy_deleted_variant_behind_two_routes`,
     `lazy_deleted_variant_behind_three_routes` and
     `deleted_variant_behind_two_unused_modules` in
     `crates/rolldown_dev/src/dev_engine.rs`, and
     `packages/rolldown/tests/dev/dev-delete-query-variant.test.ts`.

Then, across all files of the batch:

4. **Failed-scan retry fold** — files queued by an earlier failed scan
   are added before the empty early-return, so a suppressing hook
   cannot block error recovery.
5. **Unchanged-output suppression** — modules whose re-rendered output
   is byte-identical to the pre-rebuild render are dropped from the
   update. Three exemptions ship anyway: everything after an errored
   build (recovery must reach clients stuck on the overlay), modules a
   `hotUpdate` hook explicitly returned (the change may live outside
   the module's own code, so identical output proves nothing), and the
   modules in `Bundler::hmr_resend_modules` (a rebuild read other
   content for them after an HMR update, see §10).
   The compare needs the code only: the factory text does not depend on
   the stamp or on the payload. The pre-rebuild render skips the
   sourcemap. With 32 checked modules or fewer
   (`MAX_CACHED_RECHECK_RENDERS`), the post-merge render makes the
   sourcemap too, and step 7 keeps those factories in the render cache
   under the new stamp.
6. **Refetch** — one partial scan and cache merge. Before the scan, the
   render cache drops the factories of the modules it reads again
   (`HmrRenderCache::forget` on `changed_modules`, which include the
   queued rescans). After the scan, it also drops those of the modules of
   `ScanStageCache::fetch_when_reached` that the scan fetched again. The
   merge sets
   `Bundler::lost_hmr_update`. The update sets it back to its earlier
   value after the last step that can fail, right before it stamps
   (§9b). A module of `ScanStageCache::fetch_when_reached` that the scan
   reached comes back with the code of its file, so it counts as changed
   from here on. Its graph copy is captured before the merge, so step 5
   still leaves it out when its output is the same.
7. **Stamp and record** — when an edit changes a module's
   `exports_kind` or lazy export, every importer of that module joins
   the stale set (`rerendered_importers`), because its factory renders
   different interop code (see [hmr/design.md](../hmr/design.md),
   "Registration keeps the newest copy"). When the stale set (changed
   modules, newly added modules, re-rendered importers) is empty, the
   result is `HmrUpdate::Noop` and the generation does not move.
   Otherwise, under one session lock, the session starts a new
   generation (`begin_rebuild`), stamps every stale module with it, and
   records `{ generation, changed_ids, stale_ids }` in the catch-up
   ring. Lazy proxies are
   left out of both lists: they never run in the client.
8. **Result** — `HmrUpdate::Changed { changed_ids, stale_ids, generation }`,
   one update for every client. The server renders no code here and
   does not walk importers: each client walks its own graph and pulls
   the code it needs (`render_patch`, below).

The browser makes the boundary decision on its own copy of the graph.
Each `registerGraph` prelude (in initial chunks, patches and lazy
chunks) carries the rows that the request and the walk need:

- `nums` — the session number of each id, dense, in the order of `ids`:
  local rows and foreign edge targets (a lazy proxy target under the id
  of the module it stands for). `loadDynamic` names an `import()` target
  by it before any row of the target arrives. Then `epoch`. A full build
  gives numbers to new modules in stable-id order before chunks render
  in parallel (`DevRowsView::new` in `module_graph_delta.rs`), so the
  same build gives the same numbers.
- No generation and no stamps. Full-build rows (`RowsSession::Build`)
  call `__rolldown_runtime__.registerGraph` and carry the epoch. Payload
  rows (`RowsSession::Payload`) call `__rolldown_payload__.registerGraph`,
  which gives them the payload's generation (`beginPayload(G)`), and
  carry no epoch. Full-build rows carry no generation, so an edit and
  its undo give the same output bytes. The generation of a
  full-build output is `BundleOutput::hmr_generation` (set in
  `Bundle::bundle_up` from `DevRowsView::generation`). The binding passes
  it as the second argument of `onOutput`, and the page that loads the
  output gets it through `runtime.setOutputGeneration` (see
  [hmr/design.md](../hmr/design.md), principle 3).
- per static edge, the export names
  the importer reads (`bindings[i][j]`): `"*"` for a whole-namespace read
  (`import * as ns`, `export * from`, `require()`, non-JS records; the same
  sentinel Vite's `importAnalysis` uses), an empty list for a side-effect-only
  import. The field is filled only for edges into a module that calls
  `acceptExports`; a `null` or missing entry means `"*"`. `bindings` is an
  object keyed by row (`bindings:{1:[["a"]]}`), because a chunk's prelude
  lists every module of the chunk and most rows have no such edge. The key is
  left out when no row qualifies. The runtime keeps the names in
  `staticImports` and exposes them through `getImportedBindings`.
  `dynamicEdges` has the same shape (`dynamicEdges:{0:[2]}`) for the same
  reason: few modules call `import()`. A missing row means no dynamic edges.
  `edges` stays a dense array, because most modules import something and an
  empty row (`[]`) is shorter than a row key.
  `entries` lists the rows whose module is a user-defined entry
  (`user_defined_entry_modules`: configured entries and `emitFile` chunks;
  not dynamic-import or lazy entries), for example `entries:[3]`. It is left
  out when no row is an entry, and a row that is sent but not listed is not
  an entry. The runtime exposes it through `isEntry`.

Known gap, kept on purpose for now:

- **`"*"` is a plain string.** A module may export a name literally spelled
  `"*"` (`export { x as "*" }`). If such a module also calls
  `acceptExports(["*"])`, a namespace importer is read as covered and is
  not re-run. Vite's unbundled server has the same collision
  (`importAnalysis.ts` writes `'*'` into `importedBindings`, and
  `areAllImportsAccepted` in `server/hmr.ts` compares it as a name). The
  payload keeps the string so the Vite bundled-dev client can share one
  rule. A tagged marker is possible later, but it must change on both
  sides in the same release.

### Inside `render_patch` (`hmr_stage.rs`)

`DevEngine::render_patch(query)` serves every pull: an update, a lazy
`import()` and a `loadDynamic`. It takes the bundler lock and parses the
query with the session's number count (`ClientHave::parse_query`,
`crates/rolldown_common/src/hmr/client_have.rs`, called from
`DevEngine::pull_have`). A query that does not parse gets
`HmrPullResponse::Reload`: a set that is neither a `b…` bitset nor a
`d…` gap list, or a number at or above the count. A query with no `g`
gets the generation of the last output (`DevContext::output_generation`);
before the first successful build it gets `Reload`, after the epoch
check. See [hmr/design.md](../hmr/design.md) ("No generation") for the
limit of that value. While a lost HMR update is pending, a pull with no
lazy routes gets `Reload` here too (§9b, "The lost-update window"). A
pull that arrives during a rebuild waits for it. It counts each request
(`DevContext::pull_requests`) before it takes the lock, so the rebuild
of a task that pushed an update can first give the pulls of that push
some time (see "Pulls before the rebuild" under `rebuild`).

`HmrStage::render_patch(&have, lazy_ctx, &mut merged)`:

1. **No module graph** (the last full build failed) → `Reload`.
2. **Catch-up** — `HmrSession::catch_up`: another epoch, a `g` newer
   than the session, or a `g` below `min_client_gen` → `Reload`. A `g`
   behind the session gets a `catchUp` statement (`render_catch_up`):
   the ring entries with a generation in `(g, gen]`, oldest first, each
   id only under the newest entry that names it, an entry with no ids
   left out, and an empty `changedIds` left out.
3. **Lazy routes** — only when the query has `l`. `lazy_routes` maps
   each number to its target and its proxy in the module table; neither
   in the graph is an error. `scan_lazy_routes` scans a proxy in these
   cases: its target is not in the graph, or is in the graph only as a
   marked module (`ScanStageCache::fetch_when_reached`); its own entry
   waits in `pending_rescans`; or a delete removed its file
   (`ScanStageCache::is_deleted_module`). It marks the proxy as fetched, scans with
   `retry_pending_rescans: false`, undoes the mark when the scan fails,
   drops the render cache factories of the marked modules that the scan
   fetched again, and sets `merged` just before `merge`. See
   [lazy-compilation/design.md](../lazy-compilation/design.md) ("Repeat
   Visits").
4. **Carried set** — every root the client does not hold current
   (`holds_current(m) = f.has(num(m)) && latest[m] <= g`), plus
   `collect_unheld_sync_deps` walking static deps from every root on the
   current graph: a dep in `e` and not in `u` stops the walk; a dep held
   current is walked through but not carried; any other dep is carried
   and walked through. The roots are the modules of `u` and the lazy
   targets the client did not run. Ids that left the graph are skipped.
5. **Render** (`render_payload`) — external modules are dropped, the rest
   sorted by id and given numbers. Under one session lock it reads the
   generation `G`, renders the rows, and reads each module's stamp and
   `render_inputs` hash. A payload with the same `PayloadKey` comes from
   the render cache, and so does each factory with the same key. The
   misses render in parallel and go into the cache (see
   [hmr/design.md](../hmr/design.md), "Render cache"). The payload is the prelude
   `const __rolldown_payload__ = __rolldown_runtime__.beginPayload(G, N)`
   (`N` is the request's nonce, added after the cache lookup), the catch-up statement (when needed), the rows, then one `//#region`
   factory per module (`__rolldown_payload__.registerFactory(id, fn)`).
   No tail statement. The sourcemaps of the factories are joined per
   response. The caller holds the bundler, so
   no stamp or merge runs while the payload renders, and `G` names the
   state of every factory in it (see [hmr/design.md](../hmr/design.md),
   principle 7).
6. **Sourcemap** (`finish_payload_sourcemap`) — no file is kept for a
   pulled payload. With `sourcemap` `Inline`, the code ends with an
   inline `//# sourceMappingURL=data:...`. With `File` or `Hidden`, the
   map comes back as JSON and the code has no comment: the consumer
   serves the map and adds the comment that points to it. The map is
   prepared for the fixed name `__rolldown_hmr_patch.js` in the out dir.

After a pull with `l` that got no Reload, `DevEngine::render_patch`
delivers the assets of a scan that merged (§17), and sends
`LazyCompiled` when the scan merged or a lost HMR update waits (§15).

The binding returns `{ type: 'Patch', code, sourcemap? }` or
`{ type: 'Reload', reason }` (`BindingPatchResponse`). Plugin errors are
still thrown. Vite serves the payload at `__rolldown_hmr_patch.js` next
to the output files, and answers an error with HTTP 500 and no error
overlay. It serves a `Reload` with status 200 and a body that
calls `__rolldown_runtime__.reloadNeeded(reason)`, so the page always
reloads (see [hmr/design.md](../hmr/design.md), principle 6).

### `BundlingTask::rebuild` (`bundling_task.rs`)

- Locks the `Bundler`.
- If the task ran the HMR stage (`HmrRebuild`: `RebuildStrategy::Always`,
  or the recovery from a `Rebuild`-stage failure, §7), keeps an `Arc` of
  the latest build's watch list. If the build below replaces that list,
  the task sends it as `hmr_stage_watch_files`. Before the build it
  calls `Bundler::record_pending_build_rescans`, and after the build
  `Bundler::mark_hmr_merged_modules_read_again` (see "Why the next HMR
  update ships the modules this rebuild read again" below).
- Picks the scan mode:
  ```rust
  let scan_mode = if self.input.requires_full_rebuild() {
    ScanMode::Full
  } else {
    ScanMode::Partial(<changed file paths>)
  };
  ```
- Calls `bundler.incremental_write(scan_mode)` if `skip_write` is
  false, else `bundler.incremental_generate(scan_mode)`.
- On error, sets `self.rebuild_errored = true`.
- Invokes the `on_output` callback if configured.

Only `TaskInput::FullBuild` produces `ScanMode::Full`. Every other
rebuilding task (`Rebuild`, `HmrRebuild`) produces `ScanMode::Partial`.

Why the task keeps the HMR stage's watch list: the HMR stage loads a
new import (an edit that adds `import './dep.js'`) through the latest
build's plugin driver, so `dep.js` goes into that build's list. Each
build starts with a new, empty list
(`PluginDriverFactory::create_plugin_driver`), and the partial scan
does not load `dep.js` again, because the HMR stage already merged it
into the cache:

```
HmrRebuild task                                  coordinator
HMR stage: loads dep.js into list A
rebuild:   new build, list B (main.js only)
sends BundleCompleted { hmr_stage_watch_files: A }
                                                 registers A and B
```

`update_watch_paths` (§11) reads only the latest list (B), so without A
`dep.js` is never watched and later edits to it produce nothing. An
`Hmr`-only task has no such gap: no build replaces its list before the
coordinator registers it (§11).

Why the next HMR update ships the modules this rebuild read again: the
HMR stage reads each changed file and merges its module into the graph.
The rebuild reads the same files again, so its build hooks
(`buildStart`, `transform`, `buildEnd`) see every changed module. A save
can land between the two reads. Then only the rebuild merges it, and no
update makes it stale: a client that pulled before the rebuild keeps the
first content. The save's own task compares the module with the graph,
finds no change, and would send `Noop`:

```
HmrRebuild task                     file main.js     graph main.js
HMR stage: reads, merges, stamps 2  2                2
save                                3
rebuild:   reads main.js again      3                3   <- no update named 3
next Hmr task: 3 vs 3               3                3   -> must still stamp 3
```

A client that pulls the first update after the rebuild already gets 3.
The next update makes the module stale once more, so that client runs
the same code again.

So the HMR stage records each module it merged, with its source and its
interop (`exports_kind` and whether it has a lazy export), in
`HmrStageInput::merged_modules`, right after `cache.merge` in
`hmr_stage.rs`. This includes the modules that its partial scan added to
the graph. Example: one task edits `main.js` to import a new `c.js` and
creates `c.js`. When the task starts, `c.js` is not in the graph, so it
is not a changed module. The HMR stage adds it, so the rebuild finds
`c.js` in the graph and reads it again.
`Bundler::compute_hmr_update_for_file_changes` (`impl_bundler_hmr.rs`)
clears that record when it starts and when it fails.

The rebuild also reads again the files that a failed build queued
(`pending_build_rescans`, see
[bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md),
"Cache integrity on a failed build"). The HMR stage does not merge them,
so a save to one of them has the same problem:

```
                                         file a.js   graph a.js
task 1: HMR stage merges a.js, stamps 1  1           1
task 1: rebuild fails in buildEnd        1           1   -> queues a.js
task 2: HMR stage merges b.js only       1           1
save                                     3
task 2: records a.js = 1, rebuild reads  3           3   <- no update named 3
task 3: 3 vs 3                           3           3   -> must still stamp 3
```

So `rebuild` first calls `Bundler::record_pending_build_rescans`, under
the same lock as the build. It records the graph's source and interop of
each queued module. It must run before the scan, because the scan
replaces the graph's content with what it reads. It skips:

- a module that left the graph
- a module that the HMR stage recorded: that record is what the push named
- a module that is already in `hmr_resend_modules`. The next update
  stamps it anyway. Its stored interop is the one that the clients'
  importers were rendered against. A new record would hold the graph's
  interop, and the step below would replace the stored one with it.

After the build, `rebuild` calls
`Bundler::mark_hmr_merged_modules_read_again`. It compares each recorded
source with the source in the graph. Only a module whose source differs
goes into `Bundler::hmr_resend_modules`, with its recorded interop: the
rebuild read a save that no update named. A rebuild that read the same
content adds nothing, so under `rebuildStrategy: 'always'` a save with no
effective change still sends `Noop`.

The next HMR stage that changes a module in `hmr_resend_modules`:

- skips its unchanged-output check, the same way as for a module that a
  `hotUpdate` hook selected
- treats its interop as changed when the new interop differs from the
  recorded one or from the graph's one. Then its importers become stale
  too (`interop_changed`, `rerendered_importers`).
- removes it from the set after the merge

The interop needs both values because after the rebuild, two groups of
clients can run different importers of the module:

- The clients that ran the HMR stage's update hold importers rendered
  against the recorded interop.
- A client that loads the page after the rebuild runs the rebuild's
  output. Its importers were rendered against the graph's interop.

Example: `main.js` accepts `./dep.js`, so only the interop check can make
`main.js` stale.

```
                               dep.js interop   group 1 main.js   group 2 main.js
HMR stage: merges, stamps 2    ESM (recorded)   ESM form
save: module.exports = 3
rebuild:   reads dep.js again  CJS (graph)                        CJS form
next edit keeps CommonJS       CJS              must re-render
next edit turns it into ESM    ESM                                must re-render
```

A task that the §9b upgrade turns into a `FullBuild` runs no HMR stage,
so the entry stays in `hmr_resend_modules`. After the reload every client
runs the graph's content, and the comparison with the graph's interop
covers that. The only cost is that the next update of the module skips
its unchanged-output check once.

A third group of modules has the same problem: the marked modules
(`ScanStageCache::fetch_when_reached`, see
[bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md),
"Files that no entry reaches") that only the rebuild reaches. The scan
fetches again each marked module that an import reaches, and the merge
removes it from the set. When a save adds that import, no HMR stage
fetched the module, so no update stamps it:

```
                                      x.js imports a.js   graph b.js
earlier: b.js broken, a.js and b.js   no                  1
         marked; c.js created
HMR stage: merges x.js = 2            no                  1
save: x.js = 3, imports a.js          yes (file only)     1
rebuild: reads x.js, a.js and b.js    yes                 2   <- no update names b.js
task of the save                                              -> lost update, reload
```

The save's task changes only `x.js`, so `hmr_resend_modules` cannot help:
it acts only on a module that the next update changes. So the build that
`rebuild` runs (`Bundler::incremental_bundle`) calls
`record_marked_modules` before a partial scan. It records the graph's
source of each marked module, by index, because a partial scan keeps the
index of every module. A full scan, or an empty set, records nothing.
After the build, `after_marked_modules_refetch` compares each recorded
source with the graph's. When one differs, it sets
`lost_hmr_update`, as a lazy compile does for a marked module it fetches.
The next task then reloads every client through a full build (§9b). Like
`mark_hmr_merged_modules_read_again`, it compares source, not rendered
code. The lazy compile compares rendered code.

The tests are in `dev_engine.rs`:

- `a_save_after_the_hmr_stage_is_the_next_update`, with cases for a
  changed module, a new module, an interop change that the next edit
  keeps and one that the next edit turns back
- `a_rebuild_without_a_save_keeps_the_unchanged_output_check`
- `a_save_to_a_file_that_a_failed_build_queued_is_the_next_update`, with
  a case for a changed module and one for a module that is already in
  `hmr_resend_modules` when the next rebuild reads a save of it
- `a_marked_module_that_only_the_rebuild_fetches_again_reloads_the_clients`

The first three check the stale ids of each update and the code a client
pulls for the last one. The last one checks that the task of the save
sends a `FullReload`.

#### Pulls before the rebuild

In an `HmrRebuild` task (`RebuildStrategy::Always`, or the recovery
from a `Rebuild`-stage failure, §7) the push goes out at the end of the
HMR stage, and the rebuild comes next. Each client answers the push with
a pull, and a pull needs the bundler lock. The rebuild holds that lock
for the whole build. A pull needs a network round trip, so without a
wait the rebuild takes the lock first, and every hot update waits for a
whole build.

So when the task pushed a `Changed` update, `run_inner` waits before
`rebuild`:

1. It waits for the consumer. `on_hmr_updates` returns
   `HmrUpdatesHandled`, and the binding ends it when the JS callback
   returned, or when the promise it returned settled
   (`await_call_eager_on` in `rolldown_binding/src/types/js_callback.rs`).
   Because the binding waits for the promise, a rejection would be
   handled and lost there. So the TS wrapper in
   `packages/rolldown/src/api/dev/dev-engine.ts` catches it and reports
   it again as an unhandled rejection. A throw goes to Node as an
   uncaught exception.
2. `wait_for_pulls` waits until `DevContext::pull_requests` did not
   change for `PULL_QUIET_PERIOD` (50 ms), and at most `PULL_WAIT_LIMIT`
   (500 ms).

```
task:    [lock: HMR stage] [push] [consumer] [wait ......] [lock: rebuild]
client:                      push --> GET --> [lock: render_patch]
```

The push goes out after the lock is released. `generate_hmr_updates`
releases it after the HMR stage, awaits `emit_warnings` for the emitted
assets, and only then calls `on_hmr_updates`. A pull or a lazy compile
can take the lock in between and already get the new update. The client
treats that as a catch-up (see [hmr/design.md](../hmr/design.md),
principle 6). No later output goes out before the push: the task calls
`on_output` only after the wait, and the wait ends only after the
consumer handled the push. The coordinator runs one task at a time, so
the output of a later task also comes after it.

The wait starts only after step 1, so a JS thread that is busy when the
push is queued (a GC, serving a large chunk, or async work of the
consumer) does not use up the quiet period. A pull that arrived during
the wait and still waits for the lock usually runs before the rebuild
too: `async_lock::Mutex` wakes waiters in the order they started to
wait, and the rebuild starts to wait after them. A new caller can still
take the lock in the short time between an unlock and the poll of the
woken waiter.

`DevEngine::close` waits for the running task, so both steps also end
when the engine closes (`DevContext::closed`). `rebuild` checks
`DevContext::is_closed` after it takes the bundler lock and then skips
the build. `close` marks the engine closed before it takes that lock to
close the bundler, so no build runs on a closed bundler.

Costs and gaps:

- An `Always` rebuild after a `Changed` push starts at least 50 ms
  later, also when no client is connected, and the next task waits
  behind it. With `Never` (Vite's normal updates) the task has no
  rebuild and does not wait.
- A consumer whose `HmrUpdatesHandled` never ends stops this task and
  every task after it, until the engine closes.
- The empty `Rebuild` that a pull queues for a lost update sends
  no `Changed` update and does not wait, so a pull during that build
  still waits for it.
- A save during the wait reaches the graph only through the rebuild. The
  rebuild reads the changed files again, and also the files that a
  failed build queued (`pending_build_rescans`). No update makes that
  save stale, and the clients that pulled during the wait hold the
  content that the last update named. The task of the save stamps the
  module anyway (see "Why the next HMR update ships the modules this
  rebuild read again" above). A marked module that the save newly
  reaches is not stamped. It counts as a lost update instead, and the
  task of the save reloads every client through a full build. The wait
  makes this window at least 50 ms long.
- A rebuild can also fetch a changed marked module when no save is in
  the window. Examples: a `hotUpdate` hook kept the edited file out of
  the HMR stage, or the rebuild retries a file of `pending_build_rescans`
  that imports the module. The rebuild sets the lost-update flag, but
  queues no task for it. The clients keep the old copy until the next
  task of any kind reloads them. A pull with no lazy routes in that time
  gets `Reload` and queues that task (§9b, "The lost-update window").

Pinned by these tests:

- In `dev_engine.rs`: `a_pull_after_the_push_runs_before_the_rebuild`,
  `the_pull_wait_starts_when_the_consumer_handled_the_push`,
  `each_patch_request_delays_the_rebuild`,
  `each_lazy_request_delays_the_rebuild`,
  `close_ends_the_wait_for_the_consumer` and
  `close_during_the_pull_wait_skips_the_rebuild`.
- The `wait_until_quiet` tests in `bundling_task.rs`.
- In `packages/rolldown/tests/dev/dev-watch.test.ts`: "with
  rebuildStrategy always, the rebuild waits for the promise of
  onHmrUpdates" and "a rejection of the onHmrUpdates promise is
  reported as an unhandled rejection".

---

## 11. `handle_bundle_completed` — closing out a task

`handle_bundle_completed` (`bundle_coordinator.rs:247-309`) processes the
`BundleCompleted` message. The two relevant arms:

### `FullBuildInProgress`

```rust
current_bundling_future = None;
// even on failure; returns the files edited between their read and now
let changed_since_read = update_watch_paths(hmr_stage_watch_files);
queued_file_changes_waited_for_full_build.extend(changed_since_read);
if error_stage.is_some() {
  // FullBuildFailed always recovers via a full build,
  // so the originating stage is discarded here.
  state = FullBuildFailed;
  has_stale_bundle_output = true;
  // a change during the failed build may be its fix: it queues a FullBuild
  handle_file_changes(drained_changes);
} else {
  // a task queued during the full build has not run yet
  has_stale_bundle_output = !queued_tasks.is_empty();
  state = Idle;
  // replay file changes stashed during the full build, behind the
  // tasks queued during it
  if !queued_file_changes_waited_for_full_build.is_empty() {
    handle_file_changes(drained_changes);
  }
}
if !queued_tasks.is_empty() {
  schedule_build_if_stale();                // on success or failure
}
```

Most triggers do not queue a task during a full build: file changes go
to the stash. Three do: `RecoverLostHmrUpdate`, `ModuleChanged { rebuild:
true }` and `TriggerFullBuild`. Their `schedule_build_if_stale` call does
nothing while the full build runs, so this arm starts their task when
the full build completes. Without that, the task would wait in the queue
until the next unrelated event, for example the next file save.

Changes that the watcher reported during the full build, and changes
that `update_watch_paths` found (see "Edits between the read and the
watch" in `internal-docs/watch-mode/implementation.md`), count as edits
made during the build. After a success they become the next `Hmr` task.
After a failure they start the next full build: one of them can be the
fix. Without them the arm queues nothing, so a failing full build does
not repeat:

- With an empty queue nothing runs. After a failure, the next file
  change starts the full build (§7).
- After a failure, each queued task runs once. A lost-update recovery
  becomes a full build with a full reload (`run_inner`, §9b). If that
  build fails too, the task completes as `Failed { Rebuild }`, and the
  `InProgress` arm finds an empty queue.

Tests: `recovery_queued_during_a_full_build_runs_after_it`,
`recovery_queued_during_a_failing_full_build_runs_once`,
`change_during_a_failing_full_build_starts_the_next_full_build` and
`an_edit_during_the_first_build_after_the_scan_is_seen` in
`dev_engine.rs`.

### `InProgress`

```rust
current_bundling_future = None;
// register newly-pulled-in files; returns the ones edited since their read
let changed_since_read = update_watch_paths(hmr_stage_watch_files);
if let Some(stage) = error_stage {
  state = Failed { last_error_stage: stage };
  has_stale_bundle_output = true;
} else {
  has_stale_bundle_output = !has_generated_bundle_output;
  state = Idle;
}
handle_file_changes(changed_since_read);    // as if the watcher saw them
schedule_build_if_stale();                  // ALWAYS — drain the queue
```

The stage carried into `Failed` is the one reported by `BundleCompleted`
(§10 precedence). It's read on the next file change by §7 to choose
between `Hmr` and `HmrRebuild`.

`update_watch_paths` registers the latest build's watch list and, when
the task sent one, `hmr_stage_watch_files` (§10 `rebuild`), in one
watcher batch. It runs before `schedule_build_if_stale`, and no other
task can start while the state is `InProgress`, so the list a task wrote
to is registered before the next task's build can replace it. A lazy
scan writes to the list outside any task, so it carries its list in
`LazyCompiled` instead (§15). `update_watch_paths` holds the bundler
lock only to take the `Arc` of the list. The registration walks every
watched file, and it runs after the lock is released, so lazy pulls do
not wait for it.

A file that the task read for the first time is watched only now, so the
watcher missed an edit made after the read (for example, to a file that
the edit being pushed just imported). `update_watch_paths` returns those
edits, and the arm handles them like watcher events. Test:
`an_edit_to_a_file_that_an_hmr_task_starts_to_import_is_seen`.

Key facts:

- `has_stale_bundle_output` becomes `true` after any errored build, and
  after a _successful_ build that did **not** rebuild (i.e. an `Hmr`-only
  task: `has_generated_bundle_output == false`).
- `has_stale_bundle_output` becomes `false` after a successful build that
  rebuilt (`Rebuild`, `HmrRebuild`, `FullBuild`).
- The `InProgress` arm always calls `schedule_build_if_stale` afterward,
  on success or failure, so the work queue keeps draining.

---

## 12. `has_stale_bundle_output` — the freshness flag

A single `bool` on `BundleCoordinator`. Semantics: "the full bundle
output on disk / in memory may not reflect the latest source."

| Event                                                 | `has_stale_bundle_output` becomes |
| ----------------------------------------------------- | --------------------------------- |
| Construction                                          | `true`                            |
| Successful `FullBuild`                                | `false`                           |
| Failed `FullBuild`                                    | `true`                            |
| Successful task that rebuilt (`Rebuild`/`HmrRebuild`) | `false`                           |
| Successful `Hmr`-only task (no rebuild)               | `true`                            |
| Failed incremental task                               | `true`                            |
| `LazyCompiled { recover_lost_update: true }` received | `true`                            |

A lazy pull sends `recover_lost_update: true` only while an HMR update is
lost. Any other lazy pull leaves the flag as it was: no page loads a lazy
route from the build output.

It is consumed by `ensure_latest_bundle_output` (§13) to decide whether
a lazy rebuild is needed before serving the full bundle. It is also
surfaced in `CoordinatorStateSnapshot.has_stale_output` and thence
`BundleState.has_stale_output`.

### Companion: `last_build_errored`

The snapshot also exposes `last_build_errored: bool` — `true` when the
coordinator is in any error state (`FullBuildFailed` OR `Failed { .. }`).
This is the predicate the binding consumer should pair with
`has_stale_output` when deciding whether to kick an access-triggered
regen: a stale-and-errored bundle must NOT be regenerated on access
([design.md](./design.md) principle 1), since the engine no-ops the request and the
naive "promise resolved ⇒ build fresh" interpretation in the consumer
leads to a spurious reload loop. It covers both initial-build failure
(`FullBuildFailed`) and incremental failure (`Failed { .. }`) — the
narrower initial-only predicate was removed as redundant.

### Companion: `last_error_stage`

The snapshot also exposes `last_error_stage: Option<ErrorStage>` — `Some`
only in `Failed { last_error_stage }`, carrying the stage of the last
incremental failure (§10). It is `None` on the success path and for
`FullBuildFailed` (a full build covers every stage, so there is no single
originating stage — detect that case with `last_build_errored` instead).
It flows through `BundleState.last_error_stage` and
`BindingBundleState.last_error_stage` (a `'Hmr' | 'Rebuild'` string union
on the JS side).

`Some(Hmr)` enables a deliberate **exception** to [design.md](./design.md) principle 3
("new input is the only recovery trigger"), scoped to the consumer
rather than rolldown_dev: because HMR generation can itself be buggy, a
consumer may, on a page load where `last_build_errored && last_error_stage
== Hmr`, call `trigger_full_build` (§13e) before
`ensure_latest_bundle_output` to force a full rebuild that bypasses the
HMR path. FIFO channel ordering guarantees the `FullBuild` is scheduled
before the ensure message is processed, so the access still waits for the
fresh build. rolldown_dev itself stays conservative —
`ensure_latest_bundle_output` still no-ops in every `Failed` /
`FullBuildFailed` state (§13b). A `Rebuild`-stage or full-build failure is
left alone; only a file change recovers those.

This consumer-side escape hatch is wired up in the in-repo reference
consumer: `FullBundleDevEnvironment.triggerBundleRegenerationIfStale`
(`packages/test-dev-server/src/environments/full-bundle-dev-environment.ts`)
calls `triggerFullBuild` on access when `lastBuildErrored &&
lastErrorStage === 'Hmr'`. Covered end-to-end by the
`hmr-full-bundle-mode` playground's `__tests__/hmr-error.spec.ts`: a
syntax error fails HMR generation, and a reload then triggers a full
build — observable as a new build running on mere access (it fails
again on the still-broken source, landing in `FullBuildFailed`).

---

## 13. `ensure_latest_bundle_output` — the lazy full-bundle pipeline

This is the path that guarantees a browser page load / refresh receives
an up-to-date full bundle. It spans both `DevEngine` and
`BundleCoordinator`.

### 13a. `DevEngine::ensure_latest_bundle_output` (`dev_engine.rs:184-227`)

A bounded retry loop:

```rust
loop {
  loop_count += 1;
  if loop_count > 100 { panic!/warn!; break; }   // safety valve

  // send EnsureLatestBundleOutput with a oneshot reply channel
  let received: Option<EnsureLatestBundleOutputReturn> = …;

  if let Some(ret) = received {
    ret.future.await;                            // wait for that build
    if ret.is_ensure_latest_bundle_output_future {
      break;                                     // definitive build done
    }
    // else loop again, re-ask
  } else {
    break;                                       // None → already fresh
  }
}
```

### 13b. `BundleCoordinator::ensure_latest_bundle_output` (`bundle_coordinator.rs:381-438`)

Returns `Option<EnsureLatestBundleOutputReturn>` per state:

| State                                | Action                                   | `future`      | `is_ensure_latest_bundle_output_future` |
| ------------------------------------ | ---------------------------------------- | ------------- | --------------------------------------- |
| `Initialized`                        | warn, return `None`                      | —             | —                                       |
| `Idle`, queue empty, **stale**       | queue an empty-files `Rebuild`, schedule | the new build | `true`                                  |
| `Idle`, queue empty, **fresh**       | return `None`                            | —             | —                                       |
| `Idle`, queue non-empty              | schedule the queued task                 | that build    | `false`                                 |
| `FullBuildInProgress` / `InProgress` | return the running future                | running build | `false`                                 |
| `Failed` / `FullBuildFailed`         | return `None`                            | —             | —                                       |

### 13c. The `is_ensure_latest_bundle_output_future` flag

The flag tells the `DevEngine` loop whether the awaited future is _the_
build that definitively produces fresh output:

- `true` — a build was scheduled specifically to refresh output (a
  `Rebuild` for stale `Idle`). When it resolves, output is fresh — the
  loop breaks.
- `false` — the awaited future is some other build (a pre-existing
  queued task, or an already-running build). When it resolves the output
  may still be stale, so the loop re-sends `EnsureLatestBundleOutput`
  and re-evaluates.
- `None` reply — output is already fresh; the loop breaks immediately.

The `loop_count > 100` guard is a safety valve against a pathological
never-settling cycle.

### 13d. Full pipeline example — page load after an `Hmr`-only task

1. An `Hmr`-only task completes successfully. `has_rebuild_happen ==
   false` → `has_generated_bundle_output == false` →
   `has_stale_bundle_output == true`, state `Idle`.
2. A browser loads a page. The dev server middleware (JS/binding glue,
   outside these crates) calls `DevEngine::ensure_latest_bundle_output`.
3. `DevEngine` sends `EnsureLatestBundleOutput` to the coordinator.
4. The coordinator is `Idle` with an empty queue and stale output:
   queues `TaskInput::Rebuild { changed_files: {} }`, schedules it
   (`Idle → InProgress`), returns the future with the flag `true`.
5. The `Rebuild` task runs: no HMR generation (`Rebuild` does not
   `require_generate_hmr_update`), `requires_rebuild()` is true →
   `ScanMode::Partial` → `BundleMode::IncrementalBuild`. It regenerates
   the full bundle output.
6. `BundleCompleted { error: false, has_generated_bundle_output: true }`
   → `has_stale_bundle_output = false`, state `Idle`.
7. `DevEngine`'s awaited future resolves; flag was `true` → loop breaks.
   The middleware serves the now-fresh bundle.

### 13e. Scenarios

The semantics of `ensure_latest_bundle_output` is: **make sure the
caller gets the latest output**. If the output is stale, it schedules
a build to produce fresh output. If a build is already running, it
waits. If the build has failed and no files have changed, the failure
is the latest state — there is nothing it can do.

**Browser refresh — output is stale after Hmr-only task.** The most
common case. The coordinator is `Idle`, `has_stale_bundle_output` is
true, no tasks queued. `ensure_latest_bundle_output` schedules a
`Rebuild` and waits — see §13d for the full walkthrough.

**Browser refresh — build is running.** A file change triggered a
rebuild that hasn't finished yet. The coordinator returns the running
future. The loop waits, then re-checks in case more work queued up
during the build.

**Browser refresh — build previously failed.** The coordinator is in
`FullBuildFailed` or `Failed`. The failure _is_ the latest output —
there is nothing fresher to serve without new file changes.
`ensure_latest_bundle_output` returns `None`.

**Recovery from a failed build.** The user fixes their code. The
watcher detects the change and triggers `handle_file_changes` (§7),
which queues a new build. By the time the user refreshes the browser,
the coordinator is either `InProgress` (build still running —
`ensure_latest_bundle_output` waits for it) or `Idle` (build finished —
output is fresh). This works because `update_watch_paths()` runs even
after a failed build (`handle_bundle_completed`, §11), so files that
were already parsed are watched.

**Edge case: recovery from a missing-import failure.** If the initial
build failed because of a missing import, the missing file was never
parsed and is not in `watch_paths`. The watcher cannot detect its
creation, so editing or creating it does not trigger a rebuild. In this
case, `triggerFullBuild` (below) is needed to force a rebuild.

**`DevEngine::run()` — waiting for the initial build.** `run()` calls
`ensure_latest_bundle_output` to wait for the first `FullBuild`. The
coordinator is in `FullBuildInProgress` and returns the running future.
When the build finishes — success or failure — the output is as
current as it can be. The loop breaks, `run()` returns.

**Manual retry via `triggerFullBuild`.** A separate, fire-and-forget
operation for callers that explicitly want to force a new build
regardless of state (e.g., a dev server reload command).
`DevEngine::trigger_full_build` sends `TriggerFullBuild` to the
coordinator, which unconditionally clears `queued_tasks`, pushes a
`FullBuild`, and schedules it. The call returns immediately without
waiting for the build. Callers that need to wait compose it with
`ensure_latest_bundle_output` — FIFO channel ordering guarantees the
`FullBuild` is scheduled before the ensure message is processed.

---

## 14. The bundler-side incremental entry points

The `BundlingTask::rebuild` calls land in
`crates/rolldown/src/bundler/impl_bundler_incremental_build.rs`:

```rust
incremental_write(scan_mode)     // → incremental_bundle(true,  scan_mode)
incremental_generate(scan_mode)  // → incremental_bundle(false, scan_mode)
```

`incremental_bundle` maps `ScanMode` to `BundleMode`:

```rust
let bundle_mode = match scan_mode {
  ScanMode::Full       => BundleMode::IncrementalFullBuild,
  ScanMode::Partial(_) => BundleMode::IncrementalBuild,
};
```

then runs the work inside `with_cached_bundle`.

### `with_cached_bundle` — cache ownership transfer

`with_cached_bundle` moves the long-lived cache into a per-build
`Bundle`, runs the build closure, and moves the cache back:

```rust
async fn with_cached_bundle<T>(
  &mut self,
  bundle_mode: BundleMode,
  with_fn: impl AsyncFnOnce(&mut Bundle) -> BuildResult<T>,
) -> BuildResult<T> {
  let cache = mem::take(&mut self.cache);       // take from Bundler
  let mut bundle =
    self.bundle_factory.create_bundle(bundle_mode, Some(cache))?;
  let ret = with_fn(&mut bundle).await?;
  self.cache = bundle.cache;                    // move back into Bundler
  Ok(ret)
}
```

There are **two** distinct `ScanStageCache` instances at play:

1. `Bundler::cache` — the long-lived cache held across rebuilds
   (`bundler.rs`).
2. `Bundle::cache` — the per-build cache, alive for one bundle
   invocation.

`with_cached_bundle` is the only place that transfers between them.

### `ScanStageCache` and the snapshot

`ScanStageCache` (`crates/rolldown/src/types/scan_stage_cache.rs`) holds
`snapshot: Option<NormalizedScanStageOutput>` plus module index maps and
barrel state. Relevant methods:

- `set_snapshot(output)` — store the snapshot.
- `take_snapshot() -> Option<…>` — remove and return it.
- `get_snapshot() -> &NormalizedScanStageOutput` — borrow it
  (documented to panic if unset).
- `get_snapshot_mut()` — mutable borrow (panics if unset).
- `merge(...)` — fold an incremental scan output into the snapshot;
  first-time populates it.
- `apply_module_side_effects_overrides(...)` — take the snapshot, apply
  the plugin writes to `moduleSideEffects`, set it back.

### HMR reads `Bundler::cache`

`impl_bundler_hmr.rs` builds an `HmrStageInput` from `&mut self.cache`
(`Bundler::cache`), a clone of the HMR session and
`&mut self.hmr_render_cache` (`Bundler::hmr_stage`) at two call sites:

- `compute_hmr_update_for_file_changes` — file-change-driven HMR.
- `render_patch` — a client's pull, which also scans the lazy routes it
  asks for that are not in the graph yet.

`HmrStage` then reads the cache's snapshot (e.g. `module_table()` in
`hmr/hmr_stage.rs` calls `get_snapshot()`).

`import.meta.hot.invalidate()` starts no rebuild: Vite's
`BundledDevHMRClient.applyInvalidate` walks in the browser, and
`ensureRunnable` pulls a patch through `render_patch` only when the
client lacks code (see [hmr/design.md](../hmr/design.md), principle 1).

### `this.load` in a partial scan

`this.load` does not load the module itself. `NativePluginContextImpl::load`
(`crates/rolldown_plugin/src/plugin_context/native_plugin_context.rs`) sends a
`FetchModule` message to the module loader that is fetching now. Then it waits
until that loader parses the module. The plugin driver keeps the sender of that
loader (`PluginDriver::set_context_load_modules_tx`).

`ModuleLoader::fetch_modules` sets the sender when it starts. A drop guard
(`ContextLoadSender`) clears it when the fetch ends, also when it fails, panics
or is cancelled. All three scans go through it:

- the build scan (`ScanStage::scan`)
- the HMR stage (`compute_hmr_update_for_file_changes`)
- a lazy pull that scans a route (`fetch_lazy_routes`, from `render_patch`)

```mermaid
sequenceDiagram
  participant H as transform hook
  participant D as PluginDriver
  participant L as ModuleLoader
  L->>D: fetch_modules starts: set sender
  H->>D: this.load({ id: dep })
  D->>L: FetchModule(dep)
  L-->>H: dep is parsed: the wait ends
  L->>D: fetch_modules ends: clear sender
```

Example: an edit adds `LOAD_DEP` to `mid.js`, and only the HMR stage
transforms it. `dep.js` is not in the graph yet.

```js
async transform(code, id) {
  if (id === mid && code.includes('LOAD_DEP')) {
    const info = await this.load({ id: dep }); // info.code is the code of dep.js
  }
}
```

Rules:

- The sender is not set during `buildStart`. A `this.load` there would wait
  for a loader that has not started, and the build would hang. The call fails
  instead. The JS `this.load` catches the error and gives what `getModuleInfo`
  gives: `null` for a module that is not in the graph.
- One sender at a time is enough. The dev engine runs the HMR stage, a lazy
  compile and a rebuild under the one bundler lock.
- A module that a partial scan reuses from the graph starts no task.
  `ModuleLoader::fetch_module` ends the wait for it at once.
- The JS side keeps one promise per loaded id (`loadModulePromiseMap`, and
  `loadModuleWithDependenciesPromiseMap` for `resolveDependencies: true`, in
  `packages/rolldown/src/plugin/plugin-context-data.ts`), so two hooks that
  load the same module in one scan share one fetch. A promise must not outlive
  its scan. A build clears both maps in `PluginContextData.clear`
  (`invalidate_js_side_cache`), but an HMR update or a lazy compile does not
  call it. So `resetModuleOptions` clears them too: `fetch_modules` calls it at
  the start of every partial scan, before any hook runs.

Example of the last rule: HMR update 1 loads `dep.js`. Update 2 changes
`dep.js` and `mid.js` together. While update 2 fetches `dep.js` again, its
module info has no code. The `transform` hook of `mid.js` must send a new
`FetchModule`, not take the settled promise of update 1, or it gets `null`.

Test: `packages/rolldown/tests/dev/plugin-context-load/dev-watch.test.ts`
(rolldown#11054) loads a module that is not in the graph from a `transform`
hook of the HMR stage and of a lazy compile. It also loads a module again in
a second HMR update that changes it.

---

## 15. Other `DevEngine` API surface

Beyond `ensure_latest_bundle_output`, the public methods on `DevEngine`
(`dev_engine.rs`):

| Method                              | Purpose                                                                                        |
| ----------------------------------- | ---------------------------------------------------------------------------------------------- |
| `new(config, options)`              | builds the `Bundler`, normalizes options, creates the watcher and coordinator                  |
| `run()`                             | spawns the coordinator task, awaits the initial build via `ensure_latest_bundle_output`        |
| `trigger_full_build()`              | sends `TriggerFullBuild` (fire-and-forget, compose with `ensure_latest_bundle_output` to wait) |
| `wait_for_close()`                  | awaits the coordinator's join handle                                                           |
| `wait_for_ongoing_bundle()`         | `GetState`, awaits any running future                                                          |
| `get_bundle_state()`                | `GetState` → `BundleState { last_build_errored, has_stale_output }`                            |
| `render_patch(query)`               | answers every pull (an update, a lazy `import()`, a `loadDynamic`), or `Reload` (§10)          |
| `close()`                           | sends `Close`, runs `closeBundle`, awaits the coordinator, drops caches and plugins            |
| `is_closed()` / `bundler_options()` | accessors                                                                                      |

A lazy load is a pull to `renderPatch` whose query names the target in
`l`. The runtime's `requestLazy` pulls through `pullPatch` and
`importPatch`, so a dev server serves one route for every pull.

After a pull with `l` that got no Reload, `render_patch` sends
`LazyCompiled` and waits for the reply when it answers a payload, when
the lazy scan merged, also when a later step failed (the graph keeps the
route, so its files must be watched), and when a lost HMR update waits.
`recover_lost_update` is `Bundler::has_lost_hmr_update()`. A pull that
fails before any merge and sees no lost update sends nothing.

A repeat visit scans nothing, but it still sends the message and waits.
Another pull may have merged the route just before it, and that pull's
message may still wait in the coordinator's queue:

```
pull A (first visit)        pull B (same route)         coordinator
scan, merge, unlock
sends LazyCompiled, waits   route in the graph, render  busy
                            sends LazyCompiled, waits
                                                        handles A: watches the route
                                                        handles B
```

The coordinator handles messages in order, so B returns only after the
route's files are watched. B's message carries the latest build's list,
which also holds A's files.

`LazyCompiled` handling (`bundle_coordinator.rs:145-160`): registers the
watch files the message carries, then replies. When `recover_lost_update`
is true, it calls `queue_lost_update_recovery`, as `RecoverLostHmrUpdate`
does: it queues a `TaskInput::Rebuild` with no changed files (unless the
queue has a task already), sets `has_stale_bundle_output = true`, and
schedules. Every task kind that runs with a lost update reloads every
client (§9b), so the message carries no changed path. Why a `Rebuild`
and not a `FullBuild` is in §9b ("The lost-update window"). Otherwise only the watch files are registered:
no page loads a lazy route from the build output (see
[Repeat Visits](../lazy-compilation/design.md#6-repeat-visits)).

Why the message carries the watch files: each build starts with a new,
empty watch list (`PluginDriverFactory::create_plugin_driver`), and
`update_watch_paths` (§11) reads only the latest build's list. A lazy
scan adds the files it loads to the list of the build that is latest
while it holds the bundler lock. A new build can start between the
scan and the moment the coordinator handles the message:

```
render_patch (lazy scan)        rebuild task             coordinator
loads lazy.js into list A
sends LazyCompiled
                                new build, list B (empty)
                                                         handles LazyCompiled
```

Reading the latest list there reads list B. Cached modules are not
loaded again, so no later build adds `lazy.js` back, and edits to it go
unseen for the rest of the session. So `render_patch` sends the
`Arc` of list A (`Bundler::watch_files()`, read under the same lock), and
the coordinator registers list A, whichever build is the latest by then.

Why `render_patch` waits for the reply: the page runs the route as soon
as it gets the payload, and the user (or a test) can edit the route
right after that. An edit made before the coordinator watches the file
sends no event, so it is never seen:

```
render_patch (lazy scan)   page                    coordinator
sends LazyCompiled
returns the payload  ───►  runs lazy.js
                           edit of lazy.js (no event: not watched yet)
                                                   handles LazyCompiled, watches lazy.js
```

So a pull that sends `LazyCompiled` returns only after the reply. The
coordinator handles messages one by one, and no handler waits long: only
`update_watch_paths` waits for the bundler lock, after a task has
finished. The pull does not hold the bundler lock while it waits.

The engine has no method for client connect, disconnect, or delivery.
`render_patch` is the engine's whole view of a client, and it reads the
client only from its own query. The
reasoning is in [hmr/design.md](../hmr/design.md), principle 2.

The `#[cfg(feature = "testing")]` methods —
`ensure_task_with_changed_files`, `get_watched_files`, `bundler`,
`set_hmr_epoch_for_testing` — exist for the test harness to drive
synthetic file changes, inspect coordinator state, decode requests
(`bundler.hmr_session()`), and fix the epoch so snapshots stay the same
between runs. `set_hmr_epoch_for_testing` must run before `run`.

---

## 16. Error handling

The dev engine has three error audiences. Naming them is important because
they want different handling and the same `Result` can't be all things to
all of them. The categories of error and the delivery channels then split by
audience.

### 16a. The three audiences

- **End user** — the application developer using a framework built on top
  of `rolldown_dev` (typically Vite). Writes source code and plugins. Sees
  errors that originate from their own work — build errors, plugin
  failures.
- **Binding consumer** — the framework or tool integrating `rolldown_dev`
  (typically Vite). Owns the engine lifecycle: constructs it, calls `run`,
  forwards every pull to `render_patch`, calls `close` on shutdown. Sees errors when it calls the engine at the wrong
  time (`render_patch` after `close`, `ensure_latest_build_output`
  before `run`, etc.). They
  are responsible for sequencing correctly; we surface the misuse so they
  can detect their own bug.
- **Us** — `rolldown_dev` itself. Sees invariant violations as panics
  (§16g). These are bugs we shipped; neither user can recover from them
  and a panic is the right way to make them loud.

Errors split by audience:

- **Build errors** → end user.
- **Lifecycle errors** → binding consumer.
- **Invariant violations** → panic (us).

#### Build errors (end user)

`BuildResult<T>` / `BatchedBuildDiagnostic` produced inside the bundler.
Originate in user code or plugins (resolve, load, transform, plugin
lifecycle hooks).

Examples:

- `Bundler::compute_hmr_update_for_file_changes` — diagnostics from HMR
  computation, surfaced inside `BundlingTask::generate_hmr_updates`.
- `Bundler::render_patch` — diagnostics from the lazy scan of a pull,
  surfaced by `DevEngine::render_patch`.
- `Bundler::incremental_write` / `incremental_generate` — diagnostics from a
  rebuild, surfaced inside `BundlingTask::rebuild`.
- `plugin_driver.watch_change` — an `anyhow::Error` from a plugin's
  `watchChange` hook, lifted into `BatchedBuildDiagnostic` at the
  `BundlingTask::run_inner` call site.

#### Lifecycle errors (binding consumer)

`BuildResult<T>` produced by the `DevEngine` itself, not by the bundler.
Originate from the engine's state machine: a method was called against a
closed engine, the coordinator's mpsc channel was dropped mid-operation, an
internal oneshot reply never arrived because the coordinator went away.

Examples:

- `create_error_if_closed()?` at the top of every `DevEngine` method that
  touches the coordinator (`dev_engine.rs`).
- `coordinator_sender.send(...).map_err_to_unhandleable().context(...)?`
  after the engine has been closed.
- `reply_receiver.await.map_err_to_unhandleable().context(...)?` when the
  coordinator has shut down before responding.

These are the binding consumer's responsibility — Vite must sequence its
calls so they don't race with `close()`. When the race happens anyway we
report rather than swallow (§16d) by default, so the consumer can detect and
fix the ordering bug. The waiting methods listed in §16d are the exception:
they return `Ok` because "what you were waiting for can no longer happen" is
a complete answer.

The two categories share the `BuildResult<T>` type today — there is no
static distinction. Code that needs to react differently must inspect
`DevEngine::is_closed()` first.

### 16b. The two delivery channels

**Throw (synchronous API)** — public napi methods that take a single caller
and return a single result use `BindingResult<T> = Either<BindingErrors, T>`
on the boundary, and the JS wrapper calls `unwrapBindingResult` to either
return the success value or throw a `BundleError`.

Used by: `ensureLatestBuildOutput` and `renderPatch`
(`ensure_latest_build_output` and `render_patch` in
`binding_dev_engine.rs`, unwrapped in
`packages/rolldown/src/api/dev/dev-engine.ts`). A client that must reload
is not an error: `renderPatch` answers it with a
`{ type: 'Reload', reason }` value. The other napi
methods that can fail (`run`, `ensureCurrentBuildFinish`, `getBundleState`,
`close`) convert their error to a plain `napi::Error` with a reason string
instead. The thrown error reaches whichever audience called the method:

- `ensureLatestBuildOutput` is called by the consumer's dev-server
  middleware before serving a request. The consumer handles or propagates.
- `renderPatch` is called by the consumer's pull route when a client
  pulls, also for a lazy `import()`. The consumer handles or propagates.
- `close`, `run`, lifecycle-shaped methods are consumer-driven by
  construction.

**Callback (async lifecycle)** — work that happens asynchronously inside a
`BundlingTask` is reported through the `on_output` / `on_hmr_updates`
callbacks registered when the engine was constructed (see §10).

Used by: every error produced inside `BundlingTask::run_inner` —
`watch_change`, `generate_hmr_updates`, `rebuild`. The consumer subscribes
once at engine creation and is notified for every build's result. These
callbacks are the canonical channel for build errors reaching the end user
(via the consumer forwarding them into its own error overlay / HMR error
display).

Rule for picking the channel: **if the consumer cannot have set up a callback
in advance (because the error originates from a one-shot call), throw;
otherwise deliver to the callback**.

### 16c. Error routing inside `BundlingTask`

`run_inner` has three error-producing phases. Each phase owns the routing
decision for its own errors; `run_inner` itself does not have a top-level
error handler.

| Phase                  | Callback used    | If callback registered     | If not registered      |
| ---------------------- | ---------------- | -------------------------- | ---------------------- |
| `watch_change` hooks   | `on_output`      | deliver, then return early | log only, return early |
| `generate_hmr_updates` | `on_hmr_updates` | deliver, then may continue | log only, may stop     |
| `rebuild`              | `on_output`      | deliver                    | log only               |

A failure in a phase sets the matching per-stage flag (`hmr_errored` for
`watch_change` / `generate_hmr_updates`, `rebuild_errored` for `rebuild`).
At task end these collapse to `error_stage: Option<ErrorStage>` (precedence
`Rebuild > Hmr`, §10), reported to the coordinator via `BundleCompleted {
error_stage, .. }`. The coordinator uses it to transition into
`FullBuildFailed` / `Failed { last_error_stage }` (§11) regardless of
whether a callback was registered to receive the error itself.

`generate_hmr_updates` returns `HmrStageOutcome`. Its `may_continue` says
whether later stages may continue, preserving the pre-`BuildResult`
short-circuit: rebuild is skipped only when an HMR error had no callback to
surface it through (matching how the older `?` propagation behaved). Its
`push_handled` is set only for a pushed `Changed` update (§10, "Pulls before
the rebuild").

`watch_change` is short-circuiting: if a plugin's `watchChange` hook fails,
neither HMR generation nor rebuild can proceed safely, so `run_inner` returns
early.

### 16d. Engine-closed: surface to the binding consumer by default

Lifecycle errors (engine closed, coordinator gone, channel dropped) are
surfaced **to the binding consumer**, not silently swallowed. Vite needs
to see that it called `render_patch` after `close` so it can fix
the sequencing; swallowing hides the misuse and lets the bug spread.

**Per-method exception**: a method MAY return `Ok` instead of the lifecycle
error when "nothing to do, return" is the obviously correct answer for
that method's semantics. The exception applies when:

- The method is doing waiting / observation, not requesting work.
- "The thing you were waiting on can no longer happen" is a complete and
  honest answer.
- A throw would force the consumer to write `try/catch` around a normal
  shutdown event with no useful recovery action.

Current methods that take the exception:

- `DevEngine::wait_for_ongoing_bundle` (`dev_engine.rs:144-172`) — waiting
  for an in-flight build that just won't happen anymore; returning `Ok` is
  semantically correct. The doc comment on the method spells this out.
- `BindingDevEngine::ensure_current_build_finish` (the napi wrapper used
  by `DevEngine.ensureCurrentBuildFinish` in JS) — same shape, PR #9564.
- `DevEngine::ensure_latest_bundle_output` — only for a `close()` that races
  a call already past the entry guard. The method does request work, so it
  keeps `create_error_if_closed()` at entry and still surfaces a channel
  failure while the engine is open; once `close()` has begun, the output it
  would wait for can never be produced. Consumers float this call on page
  requests, so a rejection lands as an unhandled rejection with no useful
  recovery (rolldown#10729).

Every other lifecycle error path should surface. When adding a new method,
**default to surfacing**; only take the exception when there's an
affirmative semantic reason and document it on the method.

### 16e. The conversion path: `BuildResult` → `BindingResult` → JS

Three stops:

1. **`BuildResult<T>`** (`Result<T, BatchedBuildDiagnostic>`) — the bundler's
   native error type, used everywhere inside the rust crates.
   `BatchedBuildDiagnostic` carries one or more `BuildDiagnostic`s.

2. **`BindingResult<T>`** (`Either<BindingErrors, T>`,
   `crates/rolldown_binding/src/types/error/mod.rs`) — the napi boundary
   type. On the `Err` side, each `BuildDiagnostic` is converted to a
   `BindingError` via `to_binding_error(diagnostic, cwd)`
   (`crates/rolldown_binding/src/types/binding_outputs.rs:79`). The `cwd`
   is required for `DiagnosticOptions` to format paths relative to the
   project root. `BindingDevEngine` stores `cwd: Arc<Path>` so the struct
   methods and the two callback closures share one allocation.

3. **JS layer** (`packages/rolldown/src/utils/error.ts`) —
   `unwrapBindingResult(container)` returns `T` on success or throws a
   `BundleError` aggregating the individual `BindingError`s.
   `normalizeBindingResult(container)` returns `T | Error` without throwing,
   used by callbacks that don't have a useful `throw` semantic.

### 16f. Conventions

- **No `.expect()` / `.unwrap()` on `BuildResult` or any consumer-reachable
  `Result`.** A panic crosses the napi FFI boundary and can crash the Node
  process. `match` and route through the appropriate channel instead.
- **`create_error_if_closed()` is the entry guard.** Every `DevEngine`
  method that touches the coordinator runs it first. By default the
  resulting error is surfaced to the binding consumer (§16d); methods that
  take the "swallow as `Ok`" exception (§16d) must also handle the
  mid-call closed-race at every `.send(...)` and `.recv()` site.
- **Plugin errors are user-visible.** Never silently drop them; they always
  reach `on_output` or `on_hmr_updates`.
- **Each phase owns its delivery.** Inside `BundlingTask`, each phase
  function handles its own error delivery; `run_inner` is not a centralized
  error handler.
- **`error_stage` is the coordinator signal, callbacks are the consumer
  signal.** Both are produced on every error; the stage drives the state
  machine, the callback notifies the user.

### 16g. When to panic

Not every `Result` in the dev engine should be routed. Some `.expect(...)` /
`.unwrap()` calls are correct: they assert internal invariants — properties
our own code guarantees — and a panic surfaces a programming bug rather than
a runtime condition.

The rule:

- **Panic on invariant violations.** The codepath should be unreachable if
  our own state-machine logic, shutdown ordering, or message-protocol
  contracts are correct. If it fires we shipped a bug, and the panic makes
  it loud rather than swallowing it into a silent log.
- **Route runtime conditions.** Anything that depends on user code, plugin
  behavior, filesystem state, network, races with consumer-driven lifecycle
  events (e.g. `close()`), or input validation — route through the channels
  in §16b. A panic on these would crash the Node process for something the
  consumer must be able to observe and recover from.

A useful test when deciding: _could this error be triggered by anything
outside our crate?_ If yes, route it. If no, panic.

Existing panic sites in `rolldown_dev` that are intentional, not punts:

- `crates/rolldown_dev/src/watcher_event_handler.rs:10` —
  `coordinator_tx.send(...).expect(...)`. The coordinator's mpsc receiver is
  owned by the coordinator task, which only shuts down on the `Close`
  message. The fs watcher cannot trigger that path; if its `send` fails, our
  shutdown ordering is wrong.
- `crates/rolldown_dev/src/bundling_task.rs:69` — same pattern on the final
  `BundleCompleted` send. The coordinator awaits any in-flight `BundlingTask`
  before processing `Close` (§4), so by construction the receiver is alive
  when this send runs.
- `crates/rolldown_dev/src/bundle_coordinator.rs:323, 420` —
  `current_bundling_future.clone().unwrap()` is reachable only in states
  `*InProgress`, where the state machine guarantees `Some(_)`. A `None` here
  means a transition was missed.
- `crates/rolldown_dev/src/dev_engine.rs:117` — `join_handle.await.unwrap()`
  on the coordinator task. The coordinator's `run()` is internal code that
  must not panic; a `JoinError` here means we introduced a panic in
  coordinator logic and should fix _that_, not paper over the symptom.

When adding new panic sites, document the invariant being asserted in the
`.expect(...)` message so the next reader sees the contract without having to
reconstruct it.

---

## 17. Asset emission and delivery (full bundle mode)

Emitted files — a JS-imported image/SVG, a CSS `url(...)`, a `new URL('./x',
import.meta.url)` — move through the engine in **two phases**:

1. **Emit.** A plugin's `this.emitFile` calls `FileEmitter::emit_file`
   (`crates/rolldown_common/src/file_emitter.rs`), which hashes the source,
   assigns a `reference_id`, computes the final hashed filename, and stores an
   `OutputAsset` in the `files` map. The URL is resolvable _immediately_ via
   `get_file_name` — in full bundle mode the output layout is deterministic, so
   no `renderChunk` is needed (see the Vite `vite:asset` plugin's bundled-dev
   branch). In dev mode two emits share one file only when they have the same
   content and render the same file name (`FileEmitter::emit_dev_asset`). So
   the name of a file depends only on its own name and content, and it never
   changes after the emit. The emit order matters only when a rendered name is
   already taken, compared without letter case: then the later emit gets a
   numeric suffix.
   - Different content with the same name (a template without `[hash]`) gets
     the suffix in a build too, and in Rollup.
   - Same content with names that differ only in letter case (`Logo.png` and
     `logo.png`) gives two files in dev mode when the template has `[name]`. A
     build gives one file.

   A build keeps one file per content instead, and gives it the shortest name
   while building, as Rollup does.

2. **Drain + deliver.** `FileEmitter::add_additional_files` moves
   not-yet-delivered entries into `Vec<Output>`, marking each in the
   `emitted_files` set so every file is delivered **exactly once**. The drained
   outputs leave through one of three callbacks.

`add_additional_files` produces exactly two kinds of output — it iterates only
the `files` and `prebuilt_chunks` maps, **never `chunks`**:

- **`Output::Asset`** — one per `files` entry, i.e. everything emitted via
  `emit_file` (`this.emitFile({ type: 'asset', … })`): JS-imported images/SVG,
  CSS `url(...)` targets, `new URL('./x', import.meta.url)`, and
  `import.meta.ROLLUP_FILE_URL_*` — the static files that resolve to
  `assets/<name>-<hash>.ext`.
- **`Output::Chunk`** — one per `prebuilt_chunks` entry (`emit_prebuilt_chunk`),
  already-rendered chunks that carry their own `code` / `map` / `file_name`.

It does **not** produce:

- the rendered JS chunks (entry / dynamic-import / shared) — those come from
  `GenerateStage::generate` and are already in `output.assets` before
  `add_additional_files` runs (it only _appends_);
- `emit_file({ type: 'chunk' })` outputs — those go to the `chunks` map and are
  sent to the module loader as `AddEntryModule`, so the generate stage renders
  them into real chunks (`add_additional_files` never reads `chunks`);
- chunk sourcemaps — emitted with their chunk in the generate stage;
- files a plugin emits inside its `generateBundle` hook — added by the hook,
  which runs _after_ `add_additional_files` in `bundle_up`.

The asset _bytes_ always converge on `FileEmitter` + `add_additional_files`;
only the delivering callback changes per operation:

```mermaid
flowchart TD
  %% ===== triggers =====
  T1([initial load]) --> FULL["TaskInput: FullBuild"]
  T2([file edit]) --> D{"rebuild_strategy?"}
  T5([client pulls: update, lazy import, loadDynamic]) --> PULL["renderPatch (DevEngine)"]
  T4([stale page load]) --> REB["TaskInput: Rebuild"]
  T6([RecoverLostHmrUpdate / LazyCompiled with a lost HMR update]) --> REB

  %% ===== dispatch (handle_file_changes) =====
  D -->|"Never (default)"| HMR["TaskInput: Hmr"]
  D -->|"Always"| HR["TaskInput: HmrRebuild"]

  %% ===== function chains =====
  FULL --> RB
  REB --> RB["rebuild() → bundle_up:<br/>GenerateStage::generate (chunks)<br/>+ add_additional_files"]
  HMR --> GH["generate_hmr_updates():<br/>compute_hmr_update_for_file_changes (ids)<br/>+ add_additional_files"]
  HR --> GH
  HR -. "then" .-> RB
  PULL --> RP["render_patch (code)<br/>+ add_additional_files after a lazy scan"]

  %% ===== shared emitter (asset bytes converge here) =====
  FE[("FileEmitter.files<br/>emit_file writes;<br/>add_additional_files drains once<br/>(emitted_files gate)")]
  RB <-->|"emit / drain"| FE
  GH <-->|"emit / drain"| FE
  RP <-->|"emit / drain (lazy scan)"| FE

  %% ===== callbacks =====
  RB --> OUT[["on_output"]]
  GH --> HMRU[["on_hmr_updates"]]
  GH --> ADD[["on_additional_assets"]]
  RP --> ADD
  RP --> PRET[["renderPatch return"]]

  %% ===== sinks =====
  OUT --> MEM[("Vite memoryFiles")]
  ADD --> MEM
  MEM --> MW["memoryFilesMiddleware<br/>serves /assets/*"]
  HMRU --> B(["browser / client"])
  PRET --> B
  MW --> B
```

How to read it:

- **Asset bytes** (path to `memoryFiles`): every operation emits into
  `FileEmitter.files` and drains via `add_additional_files`; the outputs leave
  through `on_output` (build/rebuild) or `on_additional_assets` (HMR update /
  lazy scan). All converge on the consumer's `memoryFiles`.
- **Code / patch** (path to the client): build & rebuild ship chunks via
  `on_output`; an HMR update sends ids only via `on_hmr_updates`; every
  payload is the `renderPatch` return value. A pull with no lazy scan
  loads no module, so it emits no assets: the assets of an edit were
  emitted by the HMR update's partial scan.
- **`HmrRebuild`** is the only fork: `generate_hmr_updates()` runs first
  (→ `on_hmr_updates` + `on_additional_assets`), _then_ `rebuild()`
  (→ `on_output`). The shared `emitted_files` gate means an asset drained in the
  HMR phase is skipped by the later `bundle_up`.

### The three delivery callbacks

| Callback               | Fires from                                                                      | Carries                                                                 |
| ---------------------- | ------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| `on_output`            | `rebuild()` → `bundle_up`                                                       | full `BundleOutput` (chunks + assets, and `hmr_generation`)             |
| `on_hmr_updates`       | `generate_hmr_updates()`                                                        | one `HmrUpdate` for every client — **ids** only, no code                |
| `on_additional_assets` | `generate_hmr_updates()` **and** `render_patch()` after a lazy scan that merged | `BundleOutput` — emitted assets + their `add_additional_files` warnings |

`on_additional_assets` is the fix for the asset-not-served bug (vite#22596 and
its HMR analog): a pure HMR update and a lazy scan never go through
`on_output`, so without this callback their emitted assets would never reach
the consumer. It fires **before** the patch / lazy code reaches the client (in
`generate_hmr_updates` it runs before `on_hmr_updates`; in `render_patch`
before the code is returned, also when a step after the merge failed), so a consumer that serves built files (e.g. Vite,
which writes them to `memoryFiles`) can serve the asset by the time the browser
requests it. It carries only what `add_additional_files` produces (emit_file'd
assets + prebuilt chunks) — not the rendered chunks, and not assets emitted
inside a `generateBundle` hook (that hook does not run for HMR updates or
lazy scans). It is a
`BundleOutput` so `add_additional_files` warnings ride along, as on `on_output`.

---

## 18. Quick reference — concept-to-file map

| Concept                                        | File                                                            |
| ---------------------------------------------- | --------------------------------------------------------------- |
| Public dev API, coordinator spawn              | `crates/rolldown_dev/src/dev_engine.rs`                         |
| State machine, queueing, scheduling            | `crates/rolldown_dev/src/bundle_coordinator.rs`                 |
| One unit of build work                         | `crates/rolldown_dev/src/bundling_task.rs`                      |
| Shared context                                 | `crates/rolldown_dev/src/dev_context.rs`                        |
| `HmrSession` (epoch, gen, stamps, numbers)     | `crates/rolldown_common/src/hmr/hmr_session.rs`                 |
| `ClientHave` (request query, number sets)      | `crates/rolldown_common/src/hmr/client_have.rs`                 |
| HMR stage (update compute, `render_patch`)     | `crates/rolldown/src/hmr/hmr_stage.rs`                          |
| Graph rows (`nums`, `DevRowsView`)             | `crates/rolldown/src/hmr/module_graph_delta.rs`                 |
| `CoordinatorState` enum                        | `crates/rolldown_dev/src/types/coordinator_state.rs`            |
| `TaskInput` enum, merge rules                  | `crates/rolldown_dev/src/types/task_input.rs`                   |
| `CoordinatorMsg` enum                          | `crates/rolldown_dev/src/types/coordinator_msg.rs`              |
| `ErrorStage` enum                              | `crates/rolldown_dev/src/types/error_stage.rs`                  |
| `RebuildStrategy` enum                         | `crates/rolldown_dev_common/src/types/rebuild_strategy.rs`      |
| Incremental entry points, `with_cached_bundle` | `crates/rolldown/src/bundler/impl_bundler_incremental_build.rs` |
| HMR entry points                               | `crates/rolldown/src/bundler/impl_bundler_hmr.rs`               |
| `ScanStageCache`                               | `crates/rolldown/src/types/scan_stage_cache.rs`                 |
| Dev callbacks, `DevOptions`                    | `crates/rolldown_dev_common/src/types/dev_options.rs`           |
| Asset emit / drain (`add_additional_files`)    | `crates/rolldown_common/src/file_emitter.rs`                    |

---

## Related

- [design.md](./design.md) — the dev engine's design principles and the
  rebuild / error-flow contract this machinery realizes
- [hmr/design.md](../hmr/design.md) — the client-side HMR model that
  `compute_hmr_update_for_file_changes` and `render_patch` serve
- [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md) — `BundleMode`,
  `Bundle` / `BundleFactory`, and the `ScanStageCache` lifecycle the dev
  engine's incremental builds run through
- [rust-bundler](../rust-bundler/implementation.md) — the core `Bundler` struct and build
  lifecycle the dev engine drives
- [watch-mode](../watch-mode/implementation.md) — `rolldown_watcher`, the actor-based
  watch architecture; `rolldown_dev` reuses the same actor pattern
- [lazy-compilation](../lazy-compilation/implementation.md) — lazy entry compilation,
  reached via the `l` set of a pull to `DevEngine::render_patch` and the
  `LazyCompiled` message
- [dev-server-test-harness](../dev-server-test-harness/implementation.md) — browser
  test harness for the dev server
- `crates/rolldown_dev/` — dev engine implementation
- `crates/rolldown_dev_common/` — `RebuildStrategy`, dev options
