# Filesystem & I/O Concurrency Scaling — Implementation

> The rationale, OS/filesystem trade-offs, and cross-platform verification checklist live in [design.md](./design.md).

## Summary

Native source reads use a small reader pool with one shared queue that grows when reads are slow, and OS filesystem operations delegate to Oxc.

## Components & Invariants

### 1. Native source reads (`crates/rolldown_utils/src/futures.rs`)

The load hook runs before the filesystem fallback. On native targets, `read_on_io_pool` queues each file read in `io_pool`, and a reader thread (`rolldown-io-<n>`, where `<n>` is the lowest number no live reader has, so the name fits the 15 bytes Linux keeps) reads the source and sends the result through a oneshot channel to the waiting module task. Parsing and later hooks continue in that task. Wasm reads inline.

- **State.** Jobs wait in a lock-free `crossbeam_deque::Injector`. Atomics count the searching readers, the sleeping readers, the live readers, the limit and the time of the last take. One `Mutex` guards the reader list (each reader's thread handle, `notified` flag and visit slot), the stack of sleeping readers (the reader that ran last is woken first, so the others can idle out) and starting or removing a reader. Each reader also has its own `pending` flag, set while its slot holds a visit, so a busy reader takes the lock only for its own visit, and a visit left on a hung reader does not make the others take it. A submit and a take touch only the atomics unless a reader has to be woken or started. Sleeping readers wait in `thread::park_timeout`.
- **Wake rule.** After a push, a submit takes the lock only when no reader is searching and a reader sleeps, a reader may start, or every reader looks stuck. `wake_one` then unparks the top sleeping reader or starts one, and counts it as searching. A reader stops searching when it takes a job or finds the queue empty. A reader that takes a job and sees more queued makes the same check, so a burst wakes the readers one after another.
- **No lost wake-up.** A submit pushes, runs a SeqCst fence and then reads the counts. A reader that goes to sleep first counts itself as sleeping, runs a fence and looks at the queue again. A searcher that takes a job stops searching, runs a fence and looks again, so a submit that skipped the wake because of it loses nothing. A reader that exits updates the counts, runs a fence, looks again and wakes or starts a reader if a job is there. Either the submit sees the reader, or the reader sees the job. The fences on both sides make this hold whatever orderings `Injector` uses inside.
- **Count.** `limit` starts at `min(4, cores / 2)` (at least 1, at most the max) and grows by one, up to 4 on macOS, `clamp(cores, 4, 32)` elsewhere, or `ROLLDOWN_MAX_BLOCKING_THREADS` (read by `init_io_pool` when the binding loads), when a reader's last `SLOW_STREAK` (3) reads each took longer than `SLOW_READ` (250 us) while jobs are queued and no reader sleeps, or when a submit finds every reader busy and no take for longer than `STUCK_READ` (10 ms, meant for reads that never return; long reads, and a reader that has just ended one and not yet taken the next job, look the same). A reader counts a read only if `limit` did not change since its last read ended, so every growth starts each streak again.
- **Idle exit.** A sleeping reader that waits `IDLE_EXIT` (10 s) without a job leaves the stack and the reader list, and sets `limit` one lower but not below the start value, or to the start value when no reader is left. So an exit after a failed start raises `limit` back to the start value. Then it runs the exit hook that the binding passes to `init_io_pool` (`mi_collect`, see memory reclaim). The next submit starts a reader again.
- **Failures.** Every read runs under `catch_unwind`, on a reader or not: a panicking read fails only its own task (its dropped result sender), and the thread keeps running. A reader whose thread did not start leaves the list, with its visit if it had one, and `limit` drops to the live count, so no more readers start until reads are slow or stuck again. If no reader is left at all, the thread that tried runs the queued reads itself: a submit, or a reader that exits and finds a job left.
- **Known gap.** The stuck rule runs only at a submit. If every reader hangs and no read follows, the queued reads wait until one returns; the build waits on the hung reads anyway.
- **Memory reclaim.** `visit_io_workers` puts a visit in each live reader's slot, sets its `pending` flag and wakes it; a busy reader runs it after its current read, a sleeping one at once. A reader keeps at most one pending visit and skips it once its deadline has passed. A reader that exits is no longer in the list, so a round does not wait for it. See [memory reclaim](../memory-reclaim/implementation.md).

### 2. `OsFileSystem` (`crates/rolldown_fs/src/os.rs`)

- Wraps `Arc<oxc_resolver::FileSystemOs>`, delegating file reads (`read`, `read_to_string`) and metadata lookups (`metadata`, `symlink_metadata`, `read_link`, `canonicalize`) directly to Oxc's OS filesystem implementation, which reads through EOF and handles Yarn PnP paths.
- Per-path metadata caching is handled inside `oxc_resolver::Cache` (`CachedPath`), so newly created files that have not yet been probed and OS-specific filename normalization/case-folding rules behave identically to the underlying filesystem.

## Related

- [design.md](./design.md) — principles, rejected alternatives, and verification matrix
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md) — deferred cache teardown lifecycle
