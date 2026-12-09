# JS Thread Locks: Design & Principles

## Summary

Rolldown's sync JS API (the plugin context methods such as `this.getModuleInfo`, `this.emitFile` and
`this.addWatchFile`, the dev engine getters, `transformSync`) runs on the JS thread and takes locks
that worker threads also take. On threaded WASI in a browser page, the JS thread is the page's main
thread, and a plain wait there traps with "Atomics.wait cannot be called in this context". This doc
gives the three rules that keep such a lock safe on every host, and why rolldown keeps the locks
instead of removing them. The machinery is in [implementation.md](./implementation.md).

## Rules

1. **I1, no trap.** Every wait the JS thread can do is a wait the host allows. On threaded WASI that
   means it goes through wasi-libc's futex hook `__wasilibc_futex_wait_maybe_busy`. emnapi
   overrides that hook: on a browser main thread it spins until the value changes, on other threads
   it does `memory.atomic.wait`. In code: a lock that the JS thread takes and a worker can hold is a
   `parking_lot` lock, a DashMap or DashSet, or a `once_cell` cell, never a `std::sync` primitive.
   Rolldown's `parking_lot_core` fork and `parking_lot_core` 0.10 park through wasi-libc's pthread
   mutex and condvar, which use the hook. std's locks call `memory.atomic.wait32` directly.
2. **I2, no hang.** No thread holds such a lock while it waits for the JS thread: no `.await`, no JS
   call, no `block_on`, and no file system call. In a browser page every file system call of a worker
   is sent to the main thread (`createFsProxy`), so a worker that reads a file under a lock while the
   main thread spins for that lock never gets an answer. With I2, every spin of the JS thread ends
   when the holder finishes its CPU work.
3. **I3, short.** The critical sections of these locks do CPU work only and stay short, so the JS
   thread spins for microseconds. For example, `FileEmitter::emit_file` keeps the hash it computes,
   so a flush does not hash every asset again under the `files` shard locks.

The JS thread itself never calls JS while it holds one of these locks.

## How each primitive waits on `wasm32-wasip1-threads`

| Primitive                                                                        | Wait                                           | On a page main thread |
| -------------------------------------------------------------------------------- | ---------------------------------------------- | --------------------- |
| std `Mutex`, `RwLock`, `Condvar`, `Once`, `OnceLock`, `LazyLock`, `park`, `mpsc` | `memory.atomic.wait32` directly                | traps                 |
| `parking_lot`, DashMap, `once_cell` with `parking_lot` (through the fork)        | pthread mutex and condvar, then the futex hook | spins (emnapi)        |
| `parking_lot` 0.13 (`parking_lot_core` 0.10)                                     | pthread mutex and condvar, then the futex hook | spins (emnapi)        |
| `once_cell::sync` without the `parking_lot` feature                              | `thread::park`                                 | traps                 |
| emnapi's own locks (TSFN queue, async work)                                      | the futex hook                                 | spins (emnapi)        |
| crossbeam queues, futures channels, atomics, `memory.atomic.notify`              | no wait                                        | fine                  |

`std::thread::available_parallelism()` is 1 on `wasm32-wasip1-threads`, so every DashMap there has
only 4 shards. A JS-thread read meets a worker's write much more often than on native.

## Why not remove the locks

- **Lock-free maps.** papaya parks on resize and allocation with std's `Mutex` and `thread::park`.
  A skip list costs string compares on the hot worker paths. And `emitFile` with `getFileName` needs
  one name table that Rust plugins on workers also write.
- **Snapshots for JS.** They cover reads only. `emitFile`, `addWatchFile` and
  `setModuleSideEffects` write shared state, and a snapshot per call costs O(modules).
- **Run the locked work on a worker.** The API is sync, so the JS thread must still wait for the
  result, and now it also needs a free worker.
- **A `try_lock` and spin facade for the JS thread.** It misses the unlock side: when the JS thread
  releases a shard that a worker parked on, `parking_lot_core` wakes it under the bucket lock and the
  parker's lock. It also needs a second API next to every DashMap call.
- **A spin-only parker for marked threads.** It needs a new API in the fork to know which thread may
  not wait. wasi-libc and emnapi already make that decision in the futex hook.

So rolldown routes every wait it controls through the platform's wait (I1) and keeps the holders
short and independent of the JS thread (I2, I3). The async runtime has a stricter rule, "a thread
outside the pool never locks or waits" ([async-runtime](../async-runtime/design.md)), because its
locks sat on the hottest path and had long holders. The plugin context cannot follow that rule:
`emitFile` and `getFileName` must share state with workers.

## Known gaps

- A std `OnceLock` or `LazyLock` that the JS thread reads first while a worker runs its initializer.
  `PendingSourcemap` (std `OnceLock` and `Mutex`) is reachable from the JS thread through
  `getCombinedSourcemap`; it is safe only because the plugin driver hands it to the sourcemap worker
  after the last transform hook, so the two never overlap. A change to that order must move it to
  `parking_lot` and `once_cell`.
- Third-party std locks: `event-listener` inside `ProgressWatch` (a `PluginDriver` dropped on the JS
  thread notifies it), napi-rs's threadsafe function `RwLock` (no writer on another thread) and class
  registry (JS thread only).
- `oxc_resolver_napi`'s `ResolverFactory` shares one resolver between its sync and async methods.
  A sync call can wait for an async task that reads files in a resolver cache initializer, which
  breaks I2 in a browser page. Rolldown's own `TsconfigCache` gives the async `transform()` tasks
  their own resolver on wasm for this reason.
- On native, `BundleFactory::create_bundle` runs on the JS thread and waits for the deferred-drop
  worker (`defer_drop::drain`). That is a short stall, not a trap, and wasm drops inline.
- A spin on the main thread is jank while a preempted worker holds a shard, not a trap.

## Related

- [implementation.md](./implementation.md): the locks on JS paths, the debug marker and the tests
- [async-runtime](../async-runtime/design.md): the runtime's own rule for the JS thread
- [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md): finalizers on the JS thread
