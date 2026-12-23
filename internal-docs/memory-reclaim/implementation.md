# Memory reclaim

## Summary

Rolldown keeps long-lived worker threads and uses mimalloc. Freed memory stays resident until the thread that owns its page runs mimalloc again, so an idle process can hold gigabytes with almost nothing live. This feature returns that memory once Rolldown is idle. Builds that run back to back keep it until the last one ends, except that a large build returns the memory of its module ASTs right after it drops them. See [design.md](./design.md) for why it works this way.

## Components

- `crates/rolldown/src/utils/build_activity.rs`: a process-wide count of running builds, and two hooks: one for released memory and one for dropped module ASTs. `Bundle` and the HMR entries in `impl_bundler_hmr.rs` hold a `BuildActivity`, so `rolldown()`, watch and dev are all covered by one counter. Core knows nothing about mimalloc.
- `crates/rolldown_binding/src/memory_reclaim.rs`: owns the `rolldown-reclaim` thread, created on the first notification, never at import, and starts a `rolldown-purge` thread after a large build drops its module ASTs. Each JS thread that creates a bundler, watcher or dev engine registers a weak threadsafe function, so a round reaches that JS thread too.
- `BindingOutputChunk` and `BindingOutputAsset`: report their size to V8 through `napi_adjust_external_memory` and notify when finalized. `trackOutputExternalMemory` in `types/output_external_memory.rs` reports a whole output in one adjustment: past V8's external memory limit, each adjustment runs an incremental marking step on the JS thread, and one per object marked the whole heap there (about 0.3 s for 4000 objects with a 500 MB heap).
- `BuildData` in `build_activity.rs`: one per build, notifies when dropped. `BundleFactory::create_bundle` puts it in the `PluginContextMeta` that every plugin context of the build shares. The plugin driver and its contexts hold the build's data, such as every module's code, so it drops with the last of them. JS can keep a context past `close()`, for example the `this` of a `closeBundle` call, or an error thrown there whose stack is not formatted yet. Rollup keeps that data readable after `close()` too, so `close()` does not clear it.
- `ClassicBundler::close` and `BundleHandle::close` notify once they drop the build's plugin driver.

## Data flow

1. The last `BuildActivity` drops, a `BuildData` drops, or a finalizer or `close()` releases build data. Each one calls `notify_memory_released`.
2. `rolldown-reclaim` waits for a quiet window (`ROLLDOWN_MEMORY_RECLAIM_DELAY`, 500 ms by default, `off` disables) with no active build. A notification only records its time and sets a flag, and the thread sleeps until the window has passed since the last one. Only a notification that finds the flag cleared takes the lock, so a GC that finalizes thousands of wrappers takes it at most once per window. While a build runs, it sleeps until the next notification, since the last build to end always sends one.
3. Every Tokio worker, Rayon worker and started native I/O reader calls `mi_theap_quiescent_abandon` on its own theap, and on its theap of the AST heap if it has one (see `ast_heap.rs`). It settles the frees other threads queued on its pages, returns its empty pages, and gives up the pages that still hold live data. Then `mi_arenas_purge` returns the free memory to the OS. After that, each registered JS thread does the same and purges again. Tokio blocking threads are skipped.
4. When JS frees the output later, the free that empties a given-up page returns it to the arena on the freeing thread, so the thread that made the data is not needed again. The finalizers notify, and the next round's purge returns that memory to the OS.
5. A round that misses a Tokio worker or native reader runs again once the process has been quiet for the window plus 1, 2, 4 and 8 s.

A large build also returns memory while it runs, once. `finalize_modules` drops the module ASTs and calls `notify_asts_dropped` with their size. If it is at least 128 MiB, a `rolldown-purge` thread calls `mi_arenas_purge`. The AST heap's pages that the drop emptied went back to the arena, but nothing purges them until a thread collects, and the rest of the build often waits on JS plugins. A smaller build skips this purge, because the rest of the build and the next build would fault the purged pages in again. The size is what the ASTs use in their arenas right before `finalize_modules`. It is not the bytes the AST heap freed, since those also include the parse arenas that the scan stage drops after each copy and the free space of every arena, 2 to 5 times as much in total. This step needs no round, so it does not wait for a quiet window.

## Invariants

- A Tokio worker waits until every Tokio worker has taken its task, so the remaining tasks go to other threads, and settles after that wait. Tasks that only yield reach about half of the tokio workers. The wait has a 100 ms deadline, because an unbounded `Barrier` deadlocks with a worker stuck in a transform-time `block_on`.
- Each started native reader has its own queue. A round waits up to 100 ms in total for the readers to finish settling their pages before purging. A blocked reader keeps at most one queued visit and skips it if its deadline has passed.
- mimalloc must be 3.6 or newer, which added `mi_theap_quiescent_abandon`. Otherwise reclaim stays off.
- `libmimalloc-sys2` declares the 3.6 functions and options used here, with 3.x option numbers, only since 0.2 and only behind its `extended` and `v3` features. `mimalloc-safe` re-exports it as `ffi` since 0.2.1. `ast_heap.rs` uses these declarations, but `memory_reclaim.rs` still declares them itself, matching `mimalloc.h` of the version in `CHECKED_MIMALLOC`. A debug build panics at load with any other version, and CI tests a debug build, so a mimalloc update has to check them again. A release build with another version skips the options.
- A round must not create a theap. `mi_heap_get_theap` creates one on a thread that has none, so `ast_heap.rs` records which threads allocated from the AST heap, and a round abandons the AST heap's theap only on those threads.
- `mi_theap_quiescent_abandon` runs only on the thread that owns the theap, outside any other mimalloc call: in a Tokio task, a Rayon broadcast job, a native reader job or a JS callback. Its header also allows it for a foreign thread that is quiescent, which Rolldown cannot prove.
- `mi_arenas_purge` skips a call if another thread is already purging. `rolldown-purge` and `rolldown-reclaim` share a mutex so that the idle round can purge pages that workers released after the AST purge scanned their arenas. Otherwise those pages can stay resident until another notification or collection.
- The idle round queues JS callbacks only after its purge ends. The callbacks bypass the mutex so that the JS event loop never waits for a background purge. A callback that overlaps another purge can still skip its own purge.
- mimalloc options are written once at load, before the async runtime starts its threads. They are written as defaults, so a `MIMALLOC_*` environment variable still wins. Only options mimalloc reads at use time can be set this way: `page_reclaim_on_free` is copied into the main heap at process start, so setting it at load does nothing.
- `page_commit_on_demand = 1` is set on Windows only. Other systems commit pages eagerly, as by default. The value 2 is not used. It would also turn on for Linux with `vm.overcommit_memory=2`, which is not measured, and for FreeBSD by default. mimalloc reads FreeBSD's default `vm.overcommit=0` as no overcommit, though that value allows overcommit.
- Do not notify when nothing was built. A round runs `rayon::broadcast`, which creates rayon's global pool if no build has used it, one thread per core that never exits. So `ClassicBundler::close` notifies only when it has a bundle to close.
- Each Tokio thread runs `mi_collect(false)` in `on_thread_stop`, and collects its theap of the AST heap if it has one. At thread exit mimalloc collects the thread's pages again, but it holds the heap's `theaps_lock` while it does, and every thread shares that lock. Without the early collect, the threads collected one after another when the runtime shut down at environment teardown, and the JS thread that joins them waited about 19 ms on a 25k-module build. The early collect takes no shared lock, so the threads do it at the same time.
- Never wait for a new thread in `module_init`. On Linux it runs under the loader lock, and a new thread that touches dynamic TLS waits for that lock. The tokio runtime's threads start there too, which is fine since nothing waits for them. `rayon::ThreadPoolBuilder::build_global` waits until its threads start, and that deadlocked.
- Memory JS still holds cannot be reclaimed yet. Its finalizer triggers another round.

## Gaps

Tokio blocking threads exit after 10 s idle. A later round can purge the pages they release at exit. Native module reads use the separate reader pool covered by the round. A wrapper type that does not notify delays the purge until the next round, it does not leak. A thread that stays busy through every retry keeps its pages until the next round. A plugin context that JS keeps holds the build's data until V8 collects it. V8 does not see that native memory, so in an idle process that can be late.

`transform`, `minify` and `parse` from `rolldown/utils` never notify, so they never start a round. Their memory goes back only with a round that something else starts. Their async versions run on Node's libuv thread pool, which no round reaches. Their sync versions run on the calling JS thread, which a round reaches only if that thread created a bundler, a watcher or a dev engine.

## Measuring

On macOS, read the footprint with `proc_pid_rusage` (`ri_phys_footprint`). `vmmap` reads the process, and when it runs during a round, the purged pages stay counted as DIRTY afterwards. That was the "about 1 in 15 runs keeps 1.3 GB" outlier seen before. RSS on macOS does not drop after a purge at all.

Walk the output inside a function, and check with a `FinalizationRegistry` that every output was collected. A loop at the top level of a module keeps its last items alive, since the suspended async frame holds stale registers. That kept a whole build's output alive and once looked like memory mimalloc would not return.
