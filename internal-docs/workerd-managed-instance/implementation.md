# Workerd Managed Instance Implementation

`@rolldown/workerd` (`packages/workerd`) runs rolldown on the threadless
`wasm32-wasip1` binding, in runtimes without WebAssembly threads: workerd and web
pages without cross-origin isolation. Each `createInstance()` owns its N-API state, emnapi context and
unshared memory. Why it is its own package: [design.md](./design.md).

```
  src/workerd.ts, src/workerd-build.ts     public entry: createInstance, build(), transform(), minify()
        │  each call: runOperation(rolldown build / transformSync / minifySync)
  src/workerd-managed-instance.ts          instance handle: operations, broken state, dispose gate
        │
  src/wasip1/rolldown-binding.wasip1-deferred.js
        │                                  cli loader: module check, fresh claimed Memory,
        │                                  per-instance hosts, settlement barrier, dispose()
        │  imports @napi-rs/wasm-runtime; the bundles resolve it to src/workerd-wasm-runtime.js
  src/workerd-wasm-trap-guard.ts           guards every call into the instance's wasm
```

- The deferred loader is `@napi-rs/cli` output, committed verbatim. The
  rolldown layer adds which operations use the instance and whether its wasm
  trapped.
- `build.ts` `bundleManagedWorkerdLoaders()` bundles the entries self-contained
  (emnapi, wasm runtime, `buffer` polyfill) and aliases `src/binding.cjs` to
  `src/binding-workerd-proxy.ts`, which forwards each use to the entered
  instance: one `lazyExport` per name in the `napi-rs-artifact-metadata`
  header of the plain threadless loader `src/wasip1/rolldown-binding.wasip1.cjs` (a
  missing header fails the build), minus the seven host exports and
  `getRuntimeCapabilities` (static while no instance is active).
- Consumers import the wasm under a `CompiledWasm` rule (`docs/guide/wasi.md`).

## Package build

- `build.ts` `TARGET=workerd` (`workerd-pkg`) runs only
  `bundleManagedWorkerdLoaders()` (`workerd.mjs`, `workerd.browser.mjs`,
  `workerd.d.mts`) and copies `src/wasip1/rolldown-binding.wasm32-wasip1.wasm`
  and `src/workerd-wasm.d.ts` into `packages/workerd/dist`.
  The package has no runtime dependencies.
- Scripts: `build-workerd-pkg:debug|release` in `packages/rolldown` (threadless
  binding, then `build-node`); `build`, `build:release` and `build-node` (glue
  only) in `packages/workerd`; `just build-workerd`, `just build-workerd-release`.
- `napi.targets` in `packages/rolldown/package.json` lists only
  `wasm32-wasip1-threads`, so pre-publish adds no threadless binding package and
  no root facade. `build-binding.ts` still builds `--target wasm32-wasip1`,
  into its own output directory `packages/rolldown/src/wasip1`. napi deletes an
  unlisted flavor's files from the directory it builds into, and a WASI build
  points the root loaders (`binding.cjs`, `binding.d.cts`, `browser.js`) at its
  flavor, so the threadless build cannot share `src` with the other builds.
  napi also writes those root loaders into `src/wasip1`; nothing loads them, so
  `build-binding.ts` deletes them after the build.

## Invariants

1. **Fresh memory.** Every instance runs on a Memory no other instance used.
   The loader allocates and claims it; the entry forwards only the page counts,
   never a caller `memory`, because a second bundled copy of the entry has its
   own loader that would not know the Memory is in use.
2. **One active instance per bundled copy.** The binding proxy routes the
   pipeline to one instance's exports at a time; entering another instance
   throws "Another workerd Rolldown instance is currently active".
3. **Operations.** `runOperation` enters the binding proxy synchronously,
   starts the call, and holds the instance until its result settles, so it
   covers `closeBundle` and a failed build.
4. **Dispose gate.** `dispose()` rejects with "Cannot dispose this workerd
   Rolldown instance with N active binding operation(s) ..." while an
   operation runs on a healthy instance. Otherwise it sets the disposal-started
   flag, then runs the loader's `dispose()`; if that rejects, the handle stays
   undisposed and a later call retries. A broken instance is dropped even then
   (see [Traps](#traps)).
5. **No use after disposal starts.** `runOperation` and the internal
   `instanceExports()` throw once the flag is set. Once disposal completed, the
   handle drops the loader instance so it retains no memory. The Memory itself
   is reclaimed only once nothing references it and the host
   garbage-collects, which workerd rarely does.
6. **No new wasm call after a trap.** See [Traps](#traps).

The public handle has neither the raw binding exports nor the Memory: only
`build()`, `transform()` and `minify()` reach the exports, and they count every
use. A Memory a user kept would stay alive after `dispose()`. Objects taken
through the internal `instanceExports()` before disposal keep the dead
instance's own Memory alive until dropped; emnapi
refuses every `napi_*` call into the destroyed context, so they cannot reach
any live instance. `build()` moves the
result into plain data (`toPlainOutput` in `workerd-build.ts`, which calls
`takeData()` on each output), so a retained result stays readable after
disposal, keeps no instance alive, and its Wasm memory is free when `build()`
returns.

What a plugin keeps still holds its binding wrapper, whose methods close over
the instance's emnapi env, so it keeps that instance's Memory alive. The build's
data does not wait for the wrapper's GC finalizer: what JS gets during a build
reaches the build's data only weakly, and the build drops the data when it
finishes (see [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md),
"Build data that hooks get"). So the next build reuses that memory. Before, each
build's data waited for a GC that workerd may not run between requests: two
copies of three.js with `minify` and source maps on a 128 MiB instance went
87.2, 106.8, 110.1, 126 MiB and ran out of memory on build 7 (workerd
2026-07-30; build 5 on 2026-11-23); now they stay at 86.9 to 88.1 MiB over 10 builds.
Each plugin has one context per build. The native objects that are still made
per hook call hold no build data, only their own small part, which waits for
the GC (see "Not covered" there).
V8 counts wasm memory as external memory, next to about 7.4 MiB for the
compiled module and 7.5 MiB for an instance. In workerd 2026-11-23 (V8 15.8.62)
grown memory is counted rounded up to a power of two (67 MiB counts as 128 MiB);
workerd 2026-07-30 (V8 15.0) counts the exact size. Wasm memory never shrinks,
so an instance keeps the peak of its largest build until it is dropped.

`build()` waits one macrotask before it returns. emnapi releases a threadsafe
function's references (the plugin hooks, and through them the build's plugin
context data) in a `setImmediate` task, and outside Durable Objects workerd
cancels a request's pending timers, `setImmediate` included, when the request
returns. One wait is enough: when `bundle.close()` resolves, only emnapi's final
`finalize` tasks are still queued, and a `setTimeout(0)` runs after them. Without
the wait, 15 strong references leaked per build (20 builds of 1000 modules: live
heap after GC 8.6 to 11.9 MiB; with it 8.4 to 9.6, the rest mostly emnapi's
free-id list). Running those tasks costs about 3 ms per build in workerd
2026-11-23 (a one-module build 8.9 to 12.2 ms).

## Traps

A trap (`unreachable` from a Rust abort on out-of-memory or panic, an
out-of-bounds access, V8's stack-overflow `RangeError`) unwinds the wasm frames
on the stack without running their cleanup. From then on the instance's memory
and Rust state can be inconsistent: a future waiting on an abandoned frame
never finishes, and a lock or borrow that frame held stays taken. Why the
instance is dropped rather than reused: [design.md](./design.md).

Without a guard, a trap in a build surfaced in emnapi's threadsafe-function
turn (host turns and plugin hooks run there). emnapi rethrew it to the host as
an uncaught exception, the build's promise never settled, its operation held
the instance and the binding proxy for good, and later builds still ran on the
broken instance. In workerd the request ended as hung.

- **Where the guard sits.** emnapi calls into wasm from its own turns
  (threadsafe functions, async work, finalizers, promise reactions), where no
  rolldown frame sees an error, so the guard wraps the entry points. The
  workerd bundles resolve the deferred loader's `@napi-rs/wasm-runtime` import
  to `src/workerd-wasm-runtime.js`, which passes emnapi's public
  `instantiateNapiModule` options through `guardInstantiateNapiModule`
  (`src/workerd-wasm-trap-guard.ts`):
  - `getTable`: the instance's own function table, given an own `get()` that
    returns guarded functions. emnapi brand-checks the table (`@emnapi/core`
    2.0.0-beta.6), so a Proxy is rejected. Every napi callback,
    threadsafe-function `call_js`, finalizer and async-work callback emnapi
    runs comes from `table.get()`.
  - `beforeInit` and the returned `instance`: the loader sees an instance whose
    function exports are guarded (registration, the `napi_wasm_*` cleanup
    exports).
  - `overwriteImports`: keeps the memory, and the tail of what the instance
    writes to fd 2, where Rust's default allocation error handler prints
    "memory allocation of N bytes failed" before it aborts.

  `guardWorkerdWasmBoundary` in `build.ts` fails the build when the loader no
  longer imports `@napi-rs/wasm-runtime`. That proves only the import, so
  `createInstance()` also throws (after disposing the loader instance) when
  the bundle has the binding proxy but the instance has no guard, for example
  if the loader took `instantiateNapiModule` from elsewhere. The source entry
  the tests import runs without a guard, as it runs without the binding proxy.

- **Guard.** A depth counter. An exception out of a guarded call latches the
  trap (the error, the failed allocation size, the memory size) and calls the
  listeners. A nested guarded call rethrows it; the outermost one returns
  `undefined` to its caller (an emnapi turn, a timer, a plugin,
  `transformSync`), so nothing reaches the host as an uncaught exception. The
  rethrow does not always unwind every wasm frame: for a trap in a call made
  from a plugin hook (`this.parse()`), emnapi's `napi_call_function` catches
  the error when it leaves the hook and returns a status, so the outer wasm
  frame runs on the dead instance until it returns (seen: one `malloc` and one
  `free`). The outcome is the same: the listeners have already rejected every
  running operation. After the latch no guarded call enters wasm: each returns
  `undefined`, which ends a threadsafe-function dispatch, a promise reaction
  or a finalizer without work. Throwing there instead would leave emnapi's
  dispatch turn, which rearms itself and throws again. A trap in the loader's
  registration calls (`beforeInit`) is also swallowed, so
  `guardInstantiateNapiModule` rethrows it once emnapi's `instantiate`
  returns; otherwise the loader would go on and fail with an unrelated error.
- **Instance.** The guard's listener sets `broken` to an error naming the
  failed allocation (when the fd 2 tail has one), the memory in use and the
  maximum, with the trap as `cause`, and rejects every running operation with
  it. `runOperation` prefers that error to whatever the call returns or throws
  afterwards. Each operation then releases its binding-proxy reference as
  usual, so another instance can run builds. Every later call rejects with the
  same error. `dispose()` of a broken instance does not wait for operations,
  releases any still held, runs the loader's `dispose()` (its wasm calls are
  guarded, so they return at once), and drops the loader even if that rejects,
  since nothing could retry it. The error formats its own stack and its
  cause's when it is made: until then V8 keeps the stack frames, whose
  receivers reach emnapi's environment and the dead Memory, so a kept handle
  or error held the whole Memory after `dispose()`.
- **One-tick window (accepted).** A build whose output is complete but that
  still waits for its last settlement tick (`afterPendingFinalizers` in
  `build()`) rejects with the trap error when another call on the instance
  traps in that tick. Every operation still running on the instance fails;
  telling this one apart is not worth it for one timer tick.
- **Not guarded.** emnapi's own calls of the `malloc`, `free`,
  `emnapi_create_env` and `emnapi_delete_env` exports (it keeps its own copy of
  the exports), such as `free` from a `FinalizationRegistry` callback or
  `emnapi_delete_env` when the loader destroys the context. They run little
  code; a trap there still reaches the host.
- **Cost** (Node, release wasm, 2026-12-08). A call into wasm through the
  guard costs about 20 to 30 ns more. A 1000-module build calls into wasm
  about 20000 to 30000 times and is about 1% slower (a chain of 1000 modules:
  median 255.2 to 257.8 ms; a wide graph: 78.4 to 79.0 ms). A small
  `transform()` takes about 0.5 us more (22.7 to 23.2 us), from the guarded
  calls and the per-operation promise in `runOperation`.

## Tests

- `packages/workerd-tests/suite.mjs` (real workerd via Miniflare, against
  `packages/workerd/dist`). Before the cases it checks the bundle (no bare
  emnapi, wasm-runtime or Buffer import, both CurrentThread hosts) and packs the
  package to resolve `@rolldown/workerd` and `./wasm` under the `workerd`
  condition. Case 10 runs a 10 MiB instance out of memory while another
  build waits on it. Its last case runs `module-scope-worker.js`, the
  documented pattern: the instance is created while the module loads, where
  workerd allows no timers, random values or I/O, and two overlapping requests
  build on it.
- `memory.mjs`, against the source deferred loader by default: creates
  concurrent instances, checks that each has its own Memory, disposes each
  twice and checks that no instance stays live. Against the package entry it
  checks only what the handle shows (`disposed`, `memoryBytes`). It never
  runs a build.
  `--max-rss-growth-mb` adds an RSS limit; no CI step passes it.
- `packages/rolldown/tests/workerd-loader.test.ts`, `workerd-build.test.ts`
  and `workerd-wasm-trap-guard.test.ts` need no build artifacts and run in
  `test:main`; the last checks the guard against a hand-assembled wasm module
  (`unreachable`, a nested call through an import, the fd 2 tail, a trap
  during registration).
  `workerd-artifacts.test.ts` needs the single-thread `.wasm` and the built
  dist, and fails when either is missing, so `test:main` leaves it out and
  `test:workerd` runs it; `just test-workerd` runs it before `suite.mjs`. Its
  trap cases run out of memory with an overlapping build, and overflow the
  stack in `transform()`. Its memory case runs six builds in a child process that
  keeps every object a `FinalizationRegistry` watches, so no finalizer frees Wasm
  memory, and checks that builds 2 to 6 grow the memory by at most 1 MiB. `exports-consistency.test.ts` pins the export map.
- CI: `reusable-wasi.yml` builds the glue after `just build-rolldown-wasi-single`
  and runs `test:workerd`, `suite.mjs` and `memory.mjs`. The
  `build-rolldown-workerd` job of `reusable-release-build.yml` builds the
  release package, runs `memory.mjs` against it and uploads `workerd-artifact`,
  which `publish-to-npm.yml` and `publish-to-pkg.pr.new.yml` publish.

Related: [async-runtime/implementation.md](../async-runtime/implementation.md)
(WASI artifacts and loaders), [async-runtime/design.md](../async-runtime/design.md)
(why the threadless artifact exists).
