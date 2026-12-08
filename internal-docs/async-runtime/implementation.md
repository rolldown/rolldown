# Async Runtime Implementation

> The rationale lives in [design.md](./design.md). Cite sections by title.

## Summary

The scheduler is not in this repo. The
[`napi-async-runtime`](https://crates.io/crates/napi-async-runtime) crate owns
the executor, blocking lane, timer heap, generations and CurrentThread host
registry. Rolldown selects, configures, consumes and bridges it.
`rolldown_utils::async_runtime` re-exports the crate.

```
  crates/rolldown_utils          thin facades  →  napi_async_runtime::*        (Rust core calls these)
        │
  crates/rolldown_binding        config table, installs the crate's backend    (JS ⇄ Rust boundary)
        │
  packages/rolldown/src/*.ts     capability gating                              (no runtime API)
```

## Backend adapter

The napi backend and the JS host exports are the crate's adapter, enabled by
two features of the binding's `napi-async-runtime` dependency:

- `napi-task-host`, with the `napi-backend` it implies: the `AsyncRuntime`
  backend, `BindingRuntimeFlavor` and the CurrentThread task-host exports.
- `napi-timer-host-stub`: a record-only `registerTimerHost` (see "Timer host").

`napi-js-config` stays off, so the binding exports no `configureAsyncRuntime`
or metrics API. `install_async_runtime_backend()`, called from the binding's one
`#[module_init]` (`lib.rs` `init()`, after the panic hook and
`memory_reclaim::init()`), calls `install_exact` with the resolved options, so
the crate reads no environment variable.

- `begin_shutdown` / `shutdown_work_pending` / `finish_shutdown` are called only
  from napi's wasm cleanup exports, so a loader can turn the event loop between
  the phases. Native napi calls only `shutdown`.
- napi stops the runtime when the last env that loaded the addon is torn down
  and starts it again at the next load (worker pools, Electron reloads).
  `async-runtime-worker-teardown.test.ts` runs workers one after another in a
  process whose main thread never loads Rolldown: every build must succeed, and
  on Linux and macOS the runtime threads must go away after each worker and
  come back with the next.

### Process exit

On native, `process-exit.ts` calls `markProcessExiting()` from the main
thread's `process` `exit` event, which calls the crate's
`mark_process_exiting()`. After that, the backend's `shutdown` at environment
teardown returns at once: the workers stay parked and the process exit ends
them, as it ends main's global Rayon pool. The main entry (through `setup.ts`)
and the CLI import it; the CLI imports it right before the bundle commands,
after `--environment` has set the variables the binding reads when it loads. A
process that loads only another entry, such as `rolldown/utils`,
`rolldown/experimental` or `rolldown/config`, keeps the full `shutdown`: safe,
only slower to exit.

- Why: a full `shutdown` joins every pool worker. Each one then runs mimalloc's
  thread teardown, and those run one at a time under a lock all threads share.
  The pool threads own the pages of scan, link and generate, so the cost grows
  with the build: react-10000 on a 13-vCPU Linux VM (OrbStack on an M4 Pro)
  spent 14.4 ms from the `exit` event to the process end, main 9.2 ms, and
  6.9 ms with the skip.
- Not "stop without joining": workers would then run their thread teardown
  while the main thread runs the process teardown, mimalloc's included.
- Worker threads and WASI keep the full `shutdown`: only the native main
  thread marks the exit.
- Only a real exit marks it: `process._exiting` is true for a natural exit and
  for `process.exit()`, false for a plain `process.emit('exit')`. Electron
  emits `exit` when a renderer's context goes away while the process lives on;
  that teardown must still cancel and wait for the page's tasks.
- `process.exit()` runs no environment cleanup hooks at all, so on that path
  the workers were never joined, with or without the mark.

## Rust core: facades, module loader, Rayon

- `rolldown_utils/src/time.rs` re-exports `sleep_until`; `futures.rs` re-exports
  the rest, keeping `spawn` / `try_spawn` as one-generic-parameter wrappers (plus
  `can_spawn_os_threads`). The crate itself
  refreshes the shared-memory size on threaded WASI
  ([napi-rs `wasi-heap-sync-design.md`](https://github.com/napi-rs/napi-rs/blob/main/cli/docs/wasi-heap-sync-design.md);
  rolldown side: "Threaded WASI heap sync").
- The module loader wraps each module future in `supervised_module_task` and
  submits it with `try_spawn_detached`. Until the first poll,
  `ModuleTaskSupervisor::Drop` turns a rejected submission or a cancellation
  into one diagnostic. From the first poll on, the task's own
  `TaskMessageGuard` reports a panic or a cancellation. So each task reports
  exactly once. The
  consumer loop uses an **unbounded** channel: a bounded one could deadlock the
  `block_on`-pinned JS thread.
- CPU work runs in the Rayon registry of the calling thread. The crate builds
  the executor's own Rayon pool (never `build_global`) and polls spawned futures
  there, so their `par_iter` work stays on that pool. A Rayon call from a thread
  outside it (the JS thread inside `block_on`, say) would use the global
  registry.
- A worker that waits in a Rayon call runs other queued work on top of the
  waiting code, so code on the pool follows design.md, "Rules for code on the
  runtime".

### Spawned tasks do not inherit the tracing subscriber

The crate has no `tracing` dependency and propagates no thread-local
dispatcher. A spawned future runs under the global default subscriber unless
the caller wraps it (`with_current_subscriber()`). See
[devtools/design.md](../devtools/design.md).

### Rejected `try_spawn` fails the start

`Watcher::run()` and `DevEngine::run()` submit their coordinator with
`try_spawn` and map a rejection to an error (`WatcherStartError` for the
watcher, which keeps the coordinator for retry or drop, and a `BuildResult`
error for the dev engine).
A refused start is unreachable from JS: native stops the runtime only when the
last env is torn down, and on WASI a restart after dispose does nothing. The
convenience `spawn` / `spawn_blocking` instead destroy rejected work and return
an already-failed handle, which a caller would not notice.

## Configuration

- `RuntimeEnv::from_process()` is the only runtime env read: `ROLLDOWN_RUNTIME`,
  `ROLLDOWN_WORKER_THREADS` and `TOKIO_WORKER_THREADS` (native fallback when the
  Rolldown value is missing, zero or malformed). `ROLLDOWN_MAX_BLOCKING_THREADS`
  caps the native reader pool instead; `install_async_runtime_backend()` reads
  it at load through `rolldown_utils::futures::init_io_pool`. The park
  deadline and the drainer linger stay at the crate defaults.
- `resolve_runtime_config_for(target, env)` in `rolldown_utils::runtime_config` is the
  pure table; the binding passes the target it was built for:

  | target        | default flavor | `ROLLDOWN_RUNTIME=single` | `=multi`      | `ROLLDOWN_WORKER_THREADS`                                              |
  | ------------- | -------------- | ------------------------- | ------------- | ---------------------------------------------------------------------- |
  | `Native`      | MultiThread    | MultiThread               | MultiThread   | default `available`, falls back to `TOKIO_WORKER_THREADS`, at most 256 |
  | `WasiThreads` | MultiThread    | CurrentThread             | MultiThread   | default 2, clamped to [2, 4]                                           |
  | `Wasi`        | CurrentThread  | CurrentThread             | CurrentThread | ignored                                                                |

  `available` is `std::thread::available_parallelism()`, the smaller of the
  affinity mask and the cgroup quota. Source reads run on their own reader
  threads, not on these workers. MultiThread runs at least 2 workers,
  CurrentThread 1. `async_lanes` is 6 on native macOS when that is below the
  worker count, else unset (every worker). The blocking cap is 1
  on CurrentThread and `lanes - 1` on MultiThread. Why: design.md, "Sizing".

- `resolved_runtime_config()` is a `OnceLock` forced by `lib.rs` `init()`, so
  a later `process.env` change cannot make the report differ from the runtime.
- Thread names come from the `rolldown-rt` prefix: workers `rolldown-rt-<n>`,
  the wake helper `rolldown-rt-wake` and the timer `rolldown-rt-timer`. Linux
  keeps 15 bytes of a thread name, so workers (at most 256) keep their full
  names and the helpers read as `rolldown-rt-wak` / `rolldown-rt-tim`. With a
  longer prefix every runtime thread read the same in `top -H`, `perf` and
  `/proc/<pid>/task/<tid>/comm`, and the Linux tests that count workers there
  counted the helpers too.
- Root `Cargo.toml` `[patch.crates-io]` takes `napi-async-runtime`, with the
  napi crates, from one commit of
  [napi-rs/napi-rs#3770](https://github.com/napi-rs/napi-rs/pull/3770): wake
  coalescing, an adaptive idle spin (one idle drainer spins up to 50 us
  before it parks, only while recent spins found work), `async_lanes`, the
  worker exit hook, a local run queue per pool worker for what that worker
  schedules (a worker takes from its own queue, then other threads' wakes,
  then other workers' queues), sharded hot-path counters (its default
  `runnable-gauges` feature stays off here) (design.md, "Wakeups are batched
  and coalesced" and "Sizing"), and `mark_process_exiting` (see "Process
  exit"). The patch goes once that PR ships in a release.
- `[patch.crates-io]` `parking_lot_core`: on
  `wasm32-wasip1-threads` the released crate picks a parker that panics
  (stable rustc never sets `target_feature = "atomics"`); the fork parks on
  wasi-libc's pthread mutex and condvar for the threaded WASI triples only, as
  0.10 does, so a browser main thread spins in emnapi's futex hook instead of
  trapping (see [js-thread](../js-thread/design.md)). Drop it once DashMap and
  `parking_lot` 0.12 move to `parking_lot_core` 0.10
  ([Amanieu/parking_lot#538](https://github.com/Amanieu/parking_lot/pull/538)).

## CurrentThread task host

From the crate's `napi-task-host` feature: each napi env registers a weak
threadsafe function with a null JS function. Its native callback calls
`drive_current_thread_tasks`, acknowledges or fails the delivery, and drops the
payload inside `contain_current_thread_task_host_unwind`. No drive or cancel
token crosses JS.
`reserveCurrentThreadHostRegistration()` returns a two-word capability
(fail-closed on `u64` exhaustion); `registerCurrentThreadTaskHost(high, low)`
claims it once. The contract version is 4.

## Timer host

MultiThread uses the crate's timer heap. CurrentThread has no timer driver:
`registerTimerHost` (the crate's `napi-timer-host-stub`) only records the
registration (so `isCurrentThreadHostRegistrationActive` reads true and the cli
loaders' host contract holds) and never calls `schedule` / `cancel`. A
CurrentThread `sleep_until` hits the crate's "no live timer driver" panic. Why: design.md,
"Threads follow the artifact".

## Deferred drop worker

`crates/rolldown/src/utils/defer_drop.rs` frees heavy post-build values on one
plain `std::thread`, off the shared pool; its module doc lists the call-site
rules. On wasm the drop runs inline. If the thread cannot be created, drops run
synchronously. A panicking destructor is contained and a guard retires the
pending count, so `drain()` cannot wedge.

## TypeScript host layer

- No compatibility layer: package and binding ship from one commit. A missing
  host export fails with `ERR_NAPI_ASYNC_RUNTIME_BINDING_MISMATCH` (the workerd
  deferred loader throws a `TypeError` instead).
- The generated WASI loaders install both CurrentThread hosts through
  `installCurrentThreadHosts` from `@napi-rs/async-runtime`
  (`napi.wasm.asyncRuntime: true`), which owns the host protocol and the v4
  gate. The workerd deferred loader registers them through
  `registerWorkerdCurrentThreadTaskHost` / `registerWorkerdTimerHost` from
  `@napi-rs/async-runtime/workerd`. Native runs MultiThread, needs no host, and
  installs none.
- `__napiBindingTarget` reports the artifact ABI (`wasm32-wasi`), not the
  `capabilities.target` spelling (`wasi-threads`).

## WASI loaders and the crash latch

`@napi-rs/cli` emits every loader. At bundle time rolldown patches only
`binding.cjs` (the webcontainer fallback), and reads the threadless loader's
metadata header (`build.ts`);
`workerd-loader.test.ts` matches the browser loader's import block. A cli bump
that drops a loader piece fails in the lane that runs it:

| loader piece           | caught by                                                                                                                           |
| ---------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| context lifecycle      | `test:wasi-runtime-lifecycle`, `wasi-loader-behavior.test.ts`, `workerd-loader.test.ts`                                             |
| crash latch            | `test:wasi-worker-crash`                                                                                                            |
| pool worker preload    | `test:wasi-pool-preload`                                                                                                            |
| host exports           | every WASI load: `installCurrentThreadHosts` throws `ERR_NAPI_ASYNC_RUNTIME_BINDING_MISMATCH`, the workerd registrars a `TypeError` |
| any loader text change | CI "Check no diff" after the native build (`reusable-native-build.yml`)                                                             |

### Crash latch

This is the threaded Node loader's latch. Since `@napi-rs/cli` 3.12.0 the
threaded browser loader has it too (crash flags and report posted to its
workers, the crash reject in its disposer, `__wasiReentryClosed`, the timer
release), but no exit listener. No test crashes a browser worker.

After a pool worker's wasm thread dies, no teardown may re-enter wasm: it would
wait forever for the dead thread, in a raw atomic wait that ignores SIGTERM.

- The exit listener only terminates the workers.
- The disposer `Symbol.for('napi.rs.wasi.dispose')` terminates them and
  rejects, latched, with the crash as `cause` plus `workerThreadId`. It does not
  destroy the emnapi context: it calls `Context.abort()`, which drops emnapi's
  queued calls into wasm and unrefs its request-counter port, so the process
  exits.
- Inside wasm, the shutdown waits check a shared crash word between short
  slices and trap once it is set (`napi_wasm_thread_crash_flag_address` →
  `workerData.addonCrashFlag`).
- From the moment the crash flag is up, before any dispose, the loader drops
  emnapi's deferred calls (`__wasiSetImmediate`) and settles no host timer
  into wasm. So work in flight or started after that never settles; only the
  disposer ends it. Both crash paths also release the host timers in plain JS
  (`__releaseCurrentThreadHostTimers`).

Not covered: a worker that fails before its own code runs, or a Node pool
thread spawned before `beforeInit` that fails while loading, raises no addon
flag (one that loaded raises it through `napi_wasm_thread_crashed`). Until the
disposer calls `Context.abort()`, `FinalizationRegistry` `_free` on GC,
async-send type 1 `Promise.then` and `_emnapi_next_tick` are still ungated.

Open product call: should an idle preloaded Worker's load failure latch the
crash flag at all? Today it does, and since cli 3.12.0 that leaves the binding
unusable: builds started after it never settle, although emnapi's replacement
Workers load (`test:wasi-pool-preload`, load-failure case).

Test: `tests/wasi/worker-crash-latch.mjs` (CI "Threaded WASI worker crash latch").

## Data flow

```
 JS build call ──▶ env.spawn_future ──▶ SharedAsyncRuntime::spawn
                                             └─▶ try_spawn(task).detach()   [crate executor]
 module_loader.spawn_module_task ──▶ supervised_module_task ──▶ try_spawn_detached
 stages/* ──▶ rolldown_utils::rayon par_iter  (same pool under MultiThread)
```

CurrentThread wake (no token crosses JS):

```
 crate executor needs a turn
   └─▶ NativeCurrentThreadTaskHost::dispatch ─(napi_call_threadsafe_function)─▶ JS event-loop turn
         └─▶ call_native_current_thread_task_host (extern "C", native)
               └─▶ drive_current_thread_tasks(capability)  ──▶ ack / fail delivery
```

## Build gates and the no-tokio check

- The binding enables napi's `async-runtime` feature, never `napi/async`
  (which pulls `tokio_rt`).
- `build.rs` emits `rolldown_wasi_threads` only for `wasm32-wasip1-threads`;
  the two WASI targets share one rustc cfg set.
- `just check-no-tokio` (CI: Rust Validation) runs `cargo tree -i tokio -e no-dev` on
  `rolldown_binding` for native and both WASI targets, and `cargo tree -i tokio`
  (dev edges included) on `bench`. tokio stays a dev-dependency of `rolldown`,
  `rolldown_dev`, `rolldown_plugin_replace`, `rolldown_watcher` and the test
  crate `rolldown_testing`. `rolldown_testing`'s library has none: its HMR test
  client reads node's pipes on plain threads and waits with the runtime's
  timer.
- The configuration table (`rolldown_utils::runtime_config`) and its tests live outside
  the binding, so `just test-rust` runs them in the workspace run. The binding's own unit
  tests stay out of it: they would compile the rolldown crates a second time (the binding
  turns on napi features of `napi-async-runtime` and `rolldown_error` that the other crates
  build without), and `test:main` checks the same behaviors through the built binding.

## Workflow gating

`src/runtime-support.ts` maps the binding report to public features;
`assertRuntimeFeature` throws `ERR_ROLLDOWN_UNSUPPORTED_RUNTIME_FEATURE`.

### Dev and watch support (`devSupported`, `watchSupported`)

- `devSupported` is true only on MultiThread. `dev()` checks it before any
  callback, plugin hook, worker or `BindingDevEngine`.
- `watchSupported` is also true only on MultiThread: the watch debounce sleeps
  on the MultiThread timer heap, and CurrentThread has no timer driver (see
  "Timer host"). `watch()` checks it first and throws synchronously, before
  any options hook or watcher exists.
- On wasi-threads only `ROLLDOWN_RUNTIME` selects CurrentThread, so there the
  error tells the user to unset it.
- `tests/wasi-runtime-lifecycle-case.mjs` (run by
  `tests/wasi-runtime-lifecycle.mjs` on both threaded lanes) asserts that
  `dev` and `watch` in `getRuntimeSupport()` are both `!laneIsSingle`, and on
  MultiThread edits a watched file and waits for the rebuild. The threaded
  WASI CI job also runs `test:watcher` on MultiThread, and the browser suite
  (`packages/browser-tests`) edits a memfs file under `watch()` in a page.

### Plugin error metadata

Structured plugin error metadata works on every artifact. napi keeps a thrown value
without coercion (primitives too) and `ToNapiValue for JsError` returns it
verbatim; `BindingError::from_napi_error` shares it with `try_clone`.

**On every napi bump, rerun the three metadata regressions: threaded WASI,
threadless WASI, browser build.**

## WASI artifacts

Why two: design.md, "Why two WASI artifacts".

| Artifact                  | threaded (`wasm32-wasip1-threads`)                  | single-thread (`wasm32-wasip1`)          |
| ------------------------- | --------------------------------------------------- | ---------------------------------------- |
| directory                 | `packages/rolldown/src`                             | `packages/rolldown/src/wasip1`           |
| wasm                      | `rolldown-binding.wasm32-wasi.wasm`                 | `rolldown-binding.wasm32-wasip1.wasm`    |
| node loader               | `rolldown-binding.wasi.cjs`                         | `rolldown-binding.wasip1.cjs`            |
| browser loader            | `rolldown-binding.wasi-browser.js`                  | `rolldown-binding.wasip1-browser.js`     |
| deferred (workerd) loader | none                                                | `rolldown-binding.wasip1-deferred.js`    |
| worker scripts            | `wasi-worker.mjs`, `wasi-worker-browser.mjs`        | none                                     |
| npm dir / package         | `npm/wasm32-wasi` → `@rolldown/binding-wasm32-wasi` | none; `@rolldown/workerd` ships the wasm |

The short suffix `-wasm32-wasi` is the **threaded** package.

- `build-binding.ts` runs `napi build` (the cli commits its outputs
  atomically) and deletes the `.node` / `.wasm` artifacts on failure.
  The threadless flavor builds into its own directory
  ([workerd-managed-instance](../workerd-managed-instance/implementation.md),
  "Package build").
- `scripts/wasi/stage-wasi-packages.mjs` installs the bundled loaders into the
  threaded package, removes the vendored emnapi / wasm-runtime /
  `@napi-rs/async-runtime` dependencies, and fails on a bare runtime import left
  (`bare-runtime-imports.mjs`).
- The `emnapi` override in `pnpm-workspace.yaml` pins the runtime matching the
  linked C archives.

### Binding version is set after the build

The generated loader hard-codes the version it expects from each
`@rolldown/binding-*` package, read from `packages/rolldown/package.json` during
`napi build`. pnpm drops semver build metadata when it packs, so a
`+commit.<sha>` version would never match the published manifests.
`reusable-release-build.yml` therefore runs `Build Node binding` before
`Determine Version`. The npm release flow leaves `version` at its default,
`noop`.

### Declaration regen order

A WASI build writes only its own flavor's loaders and `.d.cts`. A native build
re-renders the threaded loaders from the `// napi-rs-artifact-metadata:` header
of the **committed** loader, writes the `.d.cts` back unchanged and points
`browser.js` at the threaded package. The threadless build writes only into
`src/wasip1`, so neither the native nor the threaded build touches its files,
and it leaves `src/binding.cjs`, `src/binding.d.cts` and `src/browser.js`
alone. So after a merge that takes another branch's WASI loader, that loader
keeps the other branch's exports until that flavor's WASI build runs again.
After a binding-surface change, a cli bump or such a merge, run each WASI
build, in any order, then native:

```text
just build-rolldown-wasi         # threaded loaders + .d.cts
just build-rolldown-wasi-single  # threadless loaders + .d.cts
just build-rolldown              # native last: browser.js and dist back to native
```

CI's "Check no diff" covers the threaded loaders after the native build
(`reusable-native-build.yml`) and the threadless ones after
`just build-rolldown-wasi-single` (`reusable-wasi.yml`).

### Threadless memory

The threadless loaders start at `napi.wasm.threadlessInitialMemory`: 128 pages,
8 MiB. 4 MiB is the stack set by `napi.wasm.stackSizeBytes`, 1.4 MiB static
data, and the rest leaves room for the data to grow. `initialMemory` (1 GiB) is
for the threaded flavor.

`crates/rolldown_binding/build.rs` links `wasm32-wasip1` with `--initial-memory`
set to the same 128 pages (read from `package.json`). Without it the module's
minimum is only stack plus data (88 pages), and wasi-libc's `malloc` starts its
heap there and grows past the loader's pages, never using the 2.5 MiB between.
`createInstance` therefore rejects `initialMemoryPages` below 128.
In workerd 2026-11-23 (V8 15.8.62), V8's external-memory counter rounds grown
wasm memory up to a power of two: over 32 and up to 64 MiB counts as 64 MiB,
over 64 and up to 128 MiB as 128 MiB. So this saves counted memory only for a
build whose peak was just over a power of two; react-1000 went from 67.3 to 65.4
MiB and still counts as 128. See [workerd managed
instance](../workerd-managed-instance/implementation.md).

The threadless build's global allocator is `WasmAllocator`
(`crates/rolldown_binding/src/wasm_allocator.rs`). wasi-libc's `malloc` grows
the memory by the fewest 64 KiB pages that fit a request. V8 changes the page
permissions of the whole memory on every `memory.grow`, so a grow costs more as
the memory gets bigger: in Node 26, a one-page grow took 6 us at 16 MiB and 73
us at 141 MiB. Small blocks placed past the end of the heap grew the memory
1,110 times in the first build of four copies of three.js (minify and source
map). With oxc's arena chunks capped at 32 KiB (oxc-project/oxc#31048, not yet
released), antd grew it 381 times.

After an allocation grows the memory, `WasmAllocator` allocates and frees one
1 MiB block, so `malloc` grows the memory by 1 MiB at once and the next small
blocks use that space. The three.js build then grew about 160 times, and its
first build was about 4% faster in Node and in workerd. antd grew 70 times and
was back to its time before the cap. Warm builds reuse freed memory, so they
rarely grow. Free space inside the heap is still used first, so the peak is at
most about 1 MiB (1 MiB plus one 64 KiB page) higher, and the block never takes the
memory past the next power of two, where V8's count and the usual maximum step up; in workerd, 2 of 12 three.js and antd builds peaked 1 MiB
higher, the rest did not change. 2 and 4 MiB steps were not faster, and added
up to 2 and 4 MiB to small builds. The threaded build keeps `System`: its
memory starts at 16384 pages (below).

`wasm32-wasip1-threads` keeps the linker's minimum (87 pages in the release
build). There napi's heap-sync `sbrk` starts at `__heap_end`, uses the loaders'
16384 pages before it grows, and never passes 2^31, so `--initial-memory` would
gain nothing. The low minimum also lets the `forced-growth` and `handoff` stress
lanes start the memory small; linked at 16384 pages, a build never grows there.

Why 4 MiB (napi-build's default is 64 MB, half of the 128 MB Workers budget):
the threadless build, and the JS thread of the threaded one (sync APIs, and the
whole build under `ROLLDOWN_RUNTIME=single`), run on this shadow stack. Real
bundles stay under 340 KiB. Deep nesting uses more: nested template literals
reach 1.8 MiB right before V8's own stack overflows with Node's and workerd's
default stack sizes (`RangeError: Maximum call stack size exceeded`), nested
JSX 1.2 MiB at depth 1000. 4 MiB keeps twice that. A larger V8 stack
(`node --stack-size`) can reach the end of the shadow stack first; the stack
sits at the start of memory, so that traps (`memory access out of bounds`)
instead of overwriting data.

For `initialMemoryPages`, the cli checks the page range and that it stays below
`maximumMemory`; a value below the wasm's `env.memory` minimum fails at the
first instantiate. `workerd-artifacts.test.ts` fails above 128 MiB. Production
committed memory needs Workers telemetry.

### Pool worker preload

Threaded Node loader only. After load, `__reconcileWasiThreadPool()` reads
`napi_wasm_runtime_pool_workers` (`workerThreads` plus the runtime's wake
helper under MultiThread, else 0, and 0 once a backend started) and fills
emnapi's idle pool without waiting. A terminated Worker stays tracked until it
exits. emnapi replaces an idle Worker whose load failed. Why: design.md,
"Threads follow the artifact".

`tests/wasi/pool-worker-preload.mjs` checks the counts per flavor, import-only
exit, load failure (the latch, the replacements, the disposer's rejection),
that every Worker exits after the disposer, and that the disposer settles
in-flight `transform()` work.

### Threaded WASI heap sync

Rolldown has no allocator, link-arg or handoff code of its own. `napi` turns on
napi-build's `wasi-heap-sync` feature, so `napi_build::setup()` in
`crates/rolldown_binding/build.rs` links the lock on `wasm32-wasip1-threads`.
On wasm the binding declares no `#[global_allocator]`
(`crates/rolldown_binding/src/lib.rs`), so std's `System` ends in wasi-libc's
`malloc` and goes through the lock. How: napi-rs `cli/docs/wasi.md`,
["Shared memory growth on `wasm32-wasip1-threads`"](https://github.com/napi-rs/napi-rs/blob/main/cli/docs/wasi.md#shared-memory-growth-on-wasm32-wasip1-threads).
Why: napi-rs
[`cli/docs/wasi-heap-sync-design.md`](https://github.com/napi-rs/napi-rs/blob/main/cli/docs/wasi-heap-sync-design.md).

| piece                   | where                                                                                                                                |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| stress harness          | `packages/rolldown/tests/wasi/threaded-memory-stress.mjs` (options in its header), scripts in `packages/rolldown/tests/package.json` |
| wasm section reader     | `packages/rolldown/tests/wasi/wasm-sections.mjs` (the `malloc` / `free` forward check, the memory import minimum)                    |
| worker-crash latch test | `packages/rolldown/tests/wasi/worker-crash-latch.mjs` (+ `crash-injector-{preload,worker}.mjs`)                                      |
| CI                      | `.github/workflows/reusable-wasi.yml`: the default cases in the `run` job, the variants in the `release-threaded` job                |

- **One napi-sys in the graph.** The shared size (`MAX_SEEN_PAGES`) is a static in
  napi-sys. With two copies (rolldown's napi and an `oxc_*_napi` crate on different
  ones) the allocator would publish into one and the handoff refresh would read
  the other. Check after any change to the napi pins:

  ```
  cargo tree --target wasm32-wasip1-threads -i napi-sys      # exactly one, from the registry
  cargo tree --target wasm32-wasip1-threads -d --depth 0     # no napi* line
  ```

- **A release-profile lane.** The code is profile-sensitive (LLVM in `release-wasi`
  once removed allocator code the debug build kept), so `release-threaded` builds
  the wasm the way the release workflow does and runs the heap-sync variants (V8
  flags, forced growth, heap ceiling, no growth) against that artifact, and only
  there. The debug `run` job runs the default cases. Both jobs run the crash
  latch and pool preload checks, since they also test Rust in the wasm: napi's
  crash flag exports, the crash checks in napi-async-runtime's waits and its
  `napi_wasm_runtime_pool_workers` export.

**Exposure.** Without V8's wasm trap handler, plain loads and stores are
bounds-checked against a thread's stale size too. Of the official Node builds
without the handler, aix-ppc64 and win-x86 have no native rolldown binding, so
the loader falls back to the threaded WASI package there when it is installed.
Elsewhere the loader takes it when the native binding fails to load, with
`NAPI_RS_FORCE_WASI=true` (WASI first, native as the fallback) or `=error` (WASI
only), or with `NAPI_RS_WASI_FLAVOR=wasm32-wasi` (exactly the threaded flavor).

When napi-rs drops the workaround (its design doc, "When to remove"), delete:

- the heap-sync options, cases and forward check of `threaded-memory-stress.mjs`,
  and `wasm-sections.mjs` once nothing reads it;
- the `test:wasi-threaded-stress*` scripts and their steps in `reusable-wasi.yml`,
  the heap-sync part of the `release-threaded` job, and the "No retry" comment on
  the MultiThread `Node Test` step;
- the comments and links that point here or at the napi-rs design doc
  (`crates/rolldown_utils/src/runtime_config.rs`,
  `crates/rolldown_binding/build.rs`, `packages/rolldown/tests/threaded-wasi.test.ts`,
  design.md "Threads follow the artifact");
- this subsection.

### Publishing and CI

- `napi.rootPublisher: "pnpm"` makes the pre-publish validator check
  `publishConfig.exports` instead of `exports`. `napi.targets` has no
  threadless target, so pre-publish adds no root facade subpaths to that map.
  No CI lane runs npm/Yarn installs.
- Packed packages are tested in Chrome (`packages/browser-tests`, the threaded
  `@rolldown/browser` with COOP and COEP), in the WebContainer fallback test,
  and for the `workerd` export condition of `@rolldown/workerd` (`suite.mjs`).
- Real workerd: `reusable-wasi.yml` runs `packages/workerd-tests/suite.mjs`
  and `memory.mjs`; `reusable-release-build.yml` runs `memory.mjs` against
  the release package.
- The managed workerd instance:
  [workerd-managed-instance](../workerd-managed-instance/implementation.md).

## Invariants

- No tokio in the shipped graph: `just check-no-tokio`.
- One env read, frozen snapshot: `RuntimeEnv::from_process`,
  `resolved_runtime_config()`.
- 256 ceiling, one lane kept runnable: `napi_async_runtime::resolve_thread_count`,
  `shared_blocking_tasks`.
- Native is MultiThread, threadless WASI is CurrentThread:
  `resolve_runtime_config_for`.
- Host capabilities are single-use and fail closed, and no token crosses JS:
  the crate's `napi-task-host` adapter.
- Panics are contained at every FFI or drop boundary. Rolldown's own
  boundaries pass caught payloads through
  `rolldown_std_utils::{panic_payload_message, discard_panic_payload}`; the
  task host's boundaries are the crate's, which drops payloads the same way
  (design.md, "Caught panic payloads are user code").
- One module task, one diagnostic: `ModuleTaskSupervisor::Drop` before the
  first poll, `TaskMessageGuard::Drop` after it.
- No JS runtime-ownership protocol: the N-API env lifecycle owns the runtime.

## Related

- [design.md](./design.md): principles and the two WASI artifacts
- [workerd-managed-instance](../workerd-managed-instance/implementation.md)
- [napi-rs `wasi-heap-sync-design.md`](https://github.com/napi-rs/napi-rs/blob/main/cli/docs/wasi-heap-sync-design.md):
  the threaded WASI memory-size bug and its fix
- [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md):
  rebuild ownership and `ScanStageCache`; deferred drops are in
  [Deferred drop worker](#deferred-drop-worker)
- [watch-mode](../watch-mode/implementation.md) and
  [dev-engine](../dev-engine/implementation.md) (the wait for pulls before a
  rebuild): the `sleep_until` consumers
- `docs/guide/wasi.md`: flavors, environment variables, support matrix
