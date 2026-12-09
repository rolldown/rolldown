# JS Thread Locks: Implementation

> The rationale and principles behind this live in [design.md](./design.md).

## Summary

Which locks the JS thread takes, how each one waits, and how the tests check it.

## The wait primitive

- `[patch.crates-io] parking_lot_core` points at a fork whose threaded WASI parker is `unix.rs`
  (pthread mutex and condvar), as in `parking_lot_core` 0.10. DashMap, `parking_lot` 0.12 and
  `once_cell` all park through it. The fork's `core/tests/wasi_futex_hook.rs` overrides the futex
  hook like emnapi and checks that a marked thread's waits in `Mutex`, `RwLock`, `Condvar` and `Once`
  go through it (the released 0.9 parker bypasses it: 0 waits).
- `rolldown_binding` turns on `once_cell`'s `parking_lot` feature on wasm only, so `once_cell::sync`
  cells (oxc_resolver's path cache, DashMap's shard count) park through the same parker.
- Rolldown's own locks on JS paths use `parking_lot` 0.13, whose `parking_lot_core` 0.10 is
  pthread based on WASI already.

## Locks the JS thread takes

| JS call                                                         | Lock                                                                                                  |
| --------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| `getModuleInfo`, `getModuleIds`, `moduleSideEffects` getter     | `module_infos` (DashMap), `ModuleSideEffectsOverrides` maps                                           |
| `moduleSideEffects` setter                                      | `ModuleSideEffectsOverrides` maps                                                                     |
| `addWatchFile` (plugin, `load` and `transform` contexts)        | `watch_files` (DashSet), `PluginDriver::transform_dependencies` (DashMap)                             |
| `emitFile`, `getFileName`                                       | `FileEmitter` maps (DashMap), `FileEmitter::tx` (`parking_lot::Mutex`)                                |
| persistent cache: `markNotCacheable`, logs, `meta`              | `ModuleCacheRecorder` (`parking_lot::Mutex`)                                                          |
| `bundle.generate` / `write` / `scan`, dev engine, watcher close | `SharedJsCallbackRelease`, `JsCallbackRelease`, callback slots (`parking_lot`)                        |
| `watcher.run()`                                                 | `Watcher::coordinator_state` (`parking_lot::Mutex`)                                                   |
| `transformSync`, `resolveTsconfig`, `TsconfigCache`             | oxc_resolver maps and cells; on wasm the async `transform()` tasks use a second resolver (`for_task`) |
| `this.load` waiters, `ProgressWatch`                            | `parking_lot::Mutex`; reached from the JS thread only through drops                                   |
| `getCombinedSourcemap`, `sendMagicString`                       | std, but never contended: see `PendingSourcemap` and `TransformPluginContext::pending_sourcemap`      |

`PluginDriver::tx` and `log_hook_tasks` are worker-only today and use `parking_lot` too, so the rule
"shared state uses `parking_lot`" has no exception to remember.

## Debug marker for blocking calls

`rolldown_utils::js_thread::mark()` runs in the binding's `module_init`, on the thread that loads
the binding. `js_thread::assert_may_block(what)` panics in debug builds on a marked thread. It sits
before waits that always block: `rolldown_utils::futures::block_on`, the scan stage's sourcemap
worker join and the output writer's thread scope. `defer_drop::drain` and the persistent cache's
flush join are left out: on native they can run on the JS thread by design (design.md, "Known
gaps"), and on wasm they never wait.

## Tests

- The fork's `wasi_futex_hook` test (wasmtime 35, `-W threads=y -S threads=y`): every primitive
  waits through the hook.
- `BindingPluginContext.__testHoldLock(lock)` (debug builds only) makes a blocking worker take every
  shard of one structure (`moduleInfos`, `moduleSideEffectsOverrides`, `watchFiles`,
  `transformDependencies`, `fileEmitter`, `cacheRecorder`) and resolves once it holds them. The
  worker spins until `releaseAfter(ms)` of the result, so it never waits for the JS thread. The test
  then calls the method on the JS thread and checks that the call waited and gave the right result:
  - `packages/rolldown/tests/js-thread-locks.test.ts` on native and threaded WASI in Node.
  - `packages/browser-tests/tests/browser/js-thread-locks.test.ts` in Chromium, where a wait that
    bypasses the hook traps.
- `js_thread::tests` checks the marker itself.

## Related

- [design.md](./design.md): the rules and the rejected alternatives
- [async-runtime](../async-runtime/implementation.md): the `parking_lot_core` patch and the runtime
