# Async Runtime — Design & Principles

## Summary

Rolldown runs async task polling, CPU parallelism and bounded blocking I/O in
one scheduling domain. On MultiThread, futures are polled on the executor's own
Rayon workers, so `par_iter` splits stay in that pool.

The scheduler is the external
[`napi-async-runtime`](https://crates.io/crates/napi-async-runtime) crate. Its
README documents the flavors, timers, blocking admission, the idle spin,
shutdown and the rules for code on MultiThread. It does not yet document the
other scheduling changes rolldown takes from
[napi-rs/napi-rs#3770](https://github.com/napi-rs/napi-rs/pull/3770) (wake
coalescing, per-worker local queues, in-place yield); principle 5 and "Sizing"
below describe them. This doc records why rolldown uses the
crate the way it does. Heavy post-build destruction runs on a separate serial
maintenance thread, so a rebuild never waits on a drop queued behind itself in
the shared pool. Every shipped artifact compiles this runtime, so no production
build contains tokio.

The machinery: [implementation.md](./implementation.md).

## Design Principles

1. **Threads follow the artifact.** Native runs only MultiThread and
   threadless `wasm32-wasip1` only CurrentThread; both ignore
   `ROLLDOWN_RUNTIME`. `wasm32-wasip1-threads` defaults to MultiThread, and
   `ROLLDOWN_RUNTIME=single` selects CurrentThread there. Threadless wasm must
   not import shared memory, construct workers, park with `Atomics.wait` or
   spawn threads.

   No CurrentThread artifact runs timers. The watch debounce and the dev
   engine's wait for pulls before a rebuild (`wait_until_quiet`) are the only
   `sleep_until` callers, and watch and dev run only on MultiThread (native,
   and threaded WASI by default). So the binding answers the cli loaders'
   `registerTimerHost` without a timer driver, and a CurrentThread
   `sleep_until` panics loudly instead of hanging.

   On `wasm32-wasip1-threads` the default is 2 workers (clamped to [2, 4]).
   Every thread allocates through wasi-libc dlmalloc, whose global lock spins
   on `sched_yield`. Measured on Node on macOS (M4 Pro and M5 Ultra; no
   Linux or Windows data): 4 workers build 5% to 22% faster than 2, for 17%
   to 26% more CPU and 22 to 27 MB more RSS. On the M4, main's tokio build
   with 8 workers used 2.3 times the CPU of 4 and was about as fast as 2, so 4
   is the ceiling. The default stays at 2 because small builds pay for each
   Node Worker: going from 2 to 4 workers made a tiny build 5 ms slower and
   26 MB larger. MultiThread there also needs the `parking_lot_core` patch
   and napi's heap-sync allocator lock
   ([napi-rs `wasi-heap-sync-design.md`](https://github.com/napi-rs/napi-rs/blob/main/cli/docs/wasi-heap-sync-design.md)).

   The capability contract follows the flavor in effect: dev and watch mode
   need MultiThread. Watch was off on every WASI artifact because WASI ran
   only CurrentThread, which has no timer driver for the watch debounce.
   MultiThread has one, so watch is on for threaded WASI under MultiThread:
   in Node, in WebContainer and in a cross-origin isolated page. Wasm has no
   OS file events, so notify's `RecommendedWatcher` there is its
   `PollWatcher`: each watch task starts one std thread (one more Worker)
   that stats every watched path every 100 ms, and the first rebuild starts
   the timer thread (another Worker). Idle CPU grows with the watched files
   (M4 Pro, Node: 100 files 2%, 1,000 files 9%, 5,000 files 22% of one
   core); `watch.watcher.pollInterval` lowers it. Native uses OS events and
   costs about nothing while idle. `watch()` throws
   `UnsupportedRuntimeFeatureError` synchronously and `dev()` rejects with it,
   both before any callback, plugin hook, watcher or runtime setup exists, so
   there is nothing to tear down. Callers check `getRuntimeSupport()` first or
   catch the error.

   On threaded WASI under Node the loader preloads one pool Worker per
   MultiThread worker at load, taking the Worker boot off the first build. The
   cost is a few ms more load time and about 20 MB more peak RSS in a process
   that only imports rolldown. Upstream (cli loader + emnapi) owns it.

2. **CPU and async work share a pool.** Module-task futures run on the Rayon
   pool the link and generate stages use, so nested Rayon work never creates a
   second CPU pool. On native the pool has one worker per available CPU.

3. **Async work may use fewer lanes than the pool.** `async_lanes` caps how
   many workers run futures and blocking closures at once; the other workers
   still run Rayon work those futures start. Native macOS uses
   `min(workers, 6)`, every other target uses the whole pool.
   See "Sizing" below.

4. **Blocking work cannot take every lane.** The blocking cap is
   `async_lanes - 1`, so blocking closures cannot starve runnable futures,
   as long as no blocking closure waits for a future (see "Rules for code on
   the runtime"). There is no hidden reserve worker.

5. **Wakeups are batched and coalesced.** A wake enqueues a runnable; at most
   one bounded drain loop per lane goes to Rayon. One Rayon job per wake would
   turn every wake into a job submission and a thread wakeup, a context-switch
   storm on large module graphs. A push also wakes nobody while an earlier
   wake has not reached the queue yet; that drainer wakes the next one if more
   than one runnable waits, as tokio's last searching worker does. Reader
   completions arrive in bursts, and waking one parked drainer per completion
   cost the PR 3 to 15% against tokio before this. Before it parks, one idle
   drainer at a time spins for a tenth of the linger (50 us, at most 100 us),
   counted the same way, so pushes from the JS thread and the reader threads need no wake
   syscall while it watches. In a JS-plugin-heavy Vite build (lobehub) the JS
   thread is the bottleneck and spent 2.6x tokio's time in those wakes
   (+3.7% wall); with the spin it matches main. The spin is adaptive: it runs
   only while recent spins found work. The runtime keeps the share of spins
   that found work, weighted toward the last ~8, and below one half an idle
   drainer parks at once, as it does when another drainer is spinning, so no
   wake is lost. Every 8th skipped spin runs anyway, so the share can rise
   again. See "Sizing" for the numbers.

   A busy drainer also does not hand its Rayon worker back after every 64
   runnables. Leaving made `finish_draining` respawn a drainer through
   `spawn_fifo`, and each respawn woke Rayon sleepers that found nothing. It
   also did not let pending Rayon work run: the respawned drain job goes on
   top of the worker's own deque, and Rayon takes its own deque first. For
   500 us after its first budget exhaustion the outermost frame instead asks
   Rayon for one pending job at each 64-runnable boundary, runs it in place if
   there is one, and keeps draining, then leaves as before. The window bounds
   the extra wait it adds for a Rayon `join` that picked up the drain job: at
   most 500 us, 64 more runnables and one Rayon job. Turned off in the same
   binary (paired rounds with an A/A control), the JS-hook benchmark used
   1.0 to 2.5% more CPU on every 4-vCPU CI runner (Linux x64, arm64
   Neoverse-N2 and V3, Windows) and took 0.3 to 2.0% longer (significant on
   AMD x64, V3 and Windows); on the M4 Pro async hooks took 1.7% longer with
   3.3% more CPU. The 15 benchmark cases did not change. A Rayon job injected
   while every worker drains a steady stream starts after about 25 us with
   it; without it, only when a worker goes idle.

6. **Configuration is frozen at load.** Flavor and worker count come from
   `ROLLDOWN_RUNTIME` and `ROLLDOWN_WORKER_THREADS` (on native,
   `TOKIO_WORKER_THREADS` is the fallback worker count); the async lanes and
   the blocking cap follow from them. They are read once when the binding
   loads, so the threaded WASI loader can size its Worker pool from the same
   snapshot. There is no JS configuration API.

7. **Generations do not overlap.** Shutdown closes admission, cancels or
   finishes accepted work and joins every worker thread, so TLS destructors
   retire inside the barrier, before a restart creates the next pool. Cloned
   task wakers can outlive that barrier, so napi-rs pins the native addon image
   once a module that registered a custom backend has exported.

8. **Caught panic payloads are user code.** A payload's destructor can panic
   again. Drop a caught payload under its own `catch_unwind` and never let the
   nested panic out: `rolldown_std_utils::panic_payload` leaks the nested
   payload. Otherwise a second panic can escape a napi cleanup callback or
   leave a close path stuck. The deferred-drop thread catches a panicking
   `Drop` with one `catch_unwind` and drops the caught payload as is. It
   retires its pending count from a guard built before the drop, so even a
   panic that escapes cannot wedge `drain()`.

9. **Detached tasks behave like tokio.** Dropping a `JoinHandle` detaches the
   task; runtime shutdown may cancel accepted work by dropping its future. The
   module loader supervises each task until its first poll, and the task's own
   guard takes over from there. So a panic, a shutdown cancellation or a
   rejected submission becomes exactly one build diagnostic and completion
   accounting cannot hang.

10. **No tokio in any shipped build.** There is no runtime feature to pick.
    `just check-no-tokio` proves the binding (native and both WASI targets) and
    the bench harness are tokio-free. On threaded WASI, napi async work
    (`parse`, `transform`) is served by the loader's emnapi worker pool, not by
    a runtime rolldown owns.

11. **No slack in timers or locks.** A timer fires at its exact deadline, so a
    zero-length sleep is ready on its first poll, and the runtime's locks are
    fair only on average. Code must not depend on timer rounding or on the
    order in which waiters get a lock. The watcher enforces this with its
    debounce floor and by taking queued input before a due deadline; see
    "Rolldown's Approach" in
    [watch-mode/implementation.md](../watch-mode/implementation.md).

## Why two WASI artifacts

Can one `.wasm` switch between threaded and single-threaded at runtime? No.
The reasons are in the binary, not preference.

**JS controls size, not sharedness.** Both binaries import `env.memory`, and
the loader builds the `WebAssembly.Memory`, so JS picks `initial`, `maximum`
and growth. The `shared` flag is part of the module's declared import type,
fixed at compile time, and `WebAssembly.instantiate` checks it in both
directions:

- non-shared memory → threaded module: `LinkError`
- shared memory → threadless module: `LinkError`

The built binaries show it (flags byte: bit 0 = has maximum, bit 1 = shared):

```
rolldown-binding.wasm32-wasi.wasm        (wasm32-wasip1-threads)
  memory import env.memory   flags=0x03  shared=true
  host import  wasi.thread-spawn
  export       wasi_thread_start

rolldown-binding.wasm32-wasip1.wasm      (wasm32-wasip1)
  memory import env.memory   flags=0x01  shared=false
  (no thread-spawn import, no wasi_thread_start export)
```

**Three compile-time facts block a runtime switch:**

1. The memory type: one binary declares `shared=true`, the other `false`, and
   instantiation enforces it.
2. The thread ABI: the threaded binary imports `wasi.thread-spawn`, which the
   JS runtime answers with a Worker that re-instantiates the same module on the
   same shared memory at `wasi_thread_start`. The threadless binary has none of
   this: the import, the entry and the TLS setup are absent.
3. Rust std: on `wasm32-wasip1-threads`, `thread::spawn` works through that
   ABI. On `wasm32-wasip1` it compiles but fails at runtime, so the scheduler
   runs CurrentThread on host-driven turns.

**Rejected: compile the threadless target with `+atomics`.** The spec allows
atomics on non-shared memory (only `memory.atomic.wait` traps). It changes none
of the three facts above.

**Rejected: ship only the threaded binary.** Shared memory needs
`SharedArrayBuffer`. workerd, StackBlitz-class embedders and pages without
cross-origin isolation have none, so the one binary would fail with
`LinkError` exactly where the threadless flavor is needed.

## Why one scheduling domain

How the design answers each pressure:

| Pressure                                             | Answer                                                                                                                                                                                                                                                                       |
| ---------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Filesystem reads block                               | Source reads go to a small native reader pool that grows when reads are slow (`read_on_io_pool`); wasm reads inline.                                                                                                                                                         |
| CPU-heavy module tasks run inside async tasks        | Futures are polled on the Rayon workers that run `par_iter`.                                                                                                                                                                                                                 |
| Many rolldown processes on one host oversubscribe it | Async, CPU and blocking work share one pool whose size `ROLLDOWN_WORKER_THREADS` sets; blocking work takes existing lanes, not new threads.                                                                                                                                  |
| A browser main thread cannot park                    | Threadless wasm runs CurrentThread on host-driven turns and never parks; on threaded wasm, once the pool runs, the JS thread spawns and wakes work without a lock or a wait (the crate README lists the lifecycle edges that still lock); deferred drops run inline on wasm. |

**A dedicated read pool.** Reads first ran on the blocking
lane, to avoid a second pool. The readers wait in `open` and `read`, not on the
CPU, so they do not compete with the workers, and macOS gets slower past about
4 concurrent opens. See [fs-and-io-scaling](../fs-and-io-scaling/design.md).

**Rejected: a small fixed blocking cap.** On MultiThread, `async_lanes - 1` is a
liveness rule (one lane always stays runnable), not a tuned value; CurrentThread
admits one blocking task and runs it inline.

## Rules for code on the runtime

One pool runs futures, blocking closures and Rayon jobs. The cost is that work
can stack on one thread. The runtime does not prevent it, so code that runs on
the pool follows the rules below.

**How work stacks.** A worker that waits in a Rayon call (`join`, `scope`,
`par_iter`, `install`) does not sleep. Rayon gives it other queued jobs. One of
them can be a drain job of the runtime, which polls other futures and runs
blocking closures on top of the code that waits. That code continues only after
everything above it has returned. `block_on` on a worker stacks work in the
same way.

Three facts follow:

- Work above you cannot wait for you. You are below it on the same stack.
- A parked worker keeps the lane of every drain frame on its stack. When parked
  workers hold all `async_lanes`, no future is polled, even if other workers
  are idle. So the blocking cap (principle 4) keeps a lane free only while no
  blocking closure waits for a future.
- A task that a worker woke can sit in that worker's private slot. No other
  thread can run it until that worker returns to its drain loop.

**The rules.**

1. **A worker waits only for the OS.** A blocking closure, a Rayon job, a poll
   or a `Drop` may read and write files. It may wait for a plain OS thread
   (deferred drop, sourcemap worker, devtools writer, cache flush) if that
   thread never waits for the runtime or for JavaScript. It must not wait for a
   future, a task, a JS callback, or a channel or lock that only those feed. It
   must not call `block_on`. Tests and the bench call `block_on` from their own
   thread.
2. **No blocking lock across a Rayon call, a `block_on` or an `.await`.** This
   covers `Mutex` and `RwLock` guards (std, parking_lot), every DashMap and
   DashSet guard, entry and iterator, a `RefCell` borrow, and a running
   `OnceLock` or `LazyLock` initializer. Copy what you need, drop the guard,
   then call. Work stacked on your thread, or on a thread that runs one of your
   jobs, may take the same lock and never return. A value that only your own
   function can reach (a local, or a `&mut` you hold) is fine; a thread-local
   is reachable by stacked work. So is an `async_lock::Mutex`: a task that
   wants it gets `Pending`.
3. **A Rayon job is plain CPU or file work.** It ends without help from a
   future. Await what the job needs first and pass the value in. To use a Rayon
   result in a future, spawn the job and await its channel (`spawn_on_rayon`).
4. **Across a Rayon call the thread is not yours.** Do not keep a thread-local
   borrow open across it. A task must carry its own tracing span, because it
   can see the span of the code below it. Time measured around the call
   includes the work of other tasks. Keep blocking closures short: one that
   waits 30 s can hold the Rayon call of another build for 30 s.

**What checks them.** clippy checks the `.await` part of rule 2
(`await_holding_lock`, `await_holding_refcell_ref`, and the DashMap types in
`clippy.toml`). Review checks the rest. The Rust tests that build through
`rolldown_testing`'s `IntegrationTest` (every fixture and most tests under
`crates/rolldown/tests`), the Node tests and the bench run each build on a
runtime worker, so they run the real layout. A Rust test that awaits
`Bundler` itself on its own thread sends the build's Rayon calls to Rayon's
global pool, where nothing stacks. clippy does not see a guard inside another
type (`Option<Ref>`).

**Rejected: prevent stacking in the runtime.** Three designs were tried. Each
closed one hang and opened another. Polling futures on their own threads would
end stacking, but it gives up principle 2.

## Sizing

Measured on an M4 Pro (14 cores), an M5 Ultra (36 cores, macOS) and a 32-vCPU
Linux VM on the M5 Ultra, against main (tokio plus the global Rayon pool), with
interleaved runs on the rolldown benchmarks. The Linux numbers about thread
counts come from an OrbStack VM on a Mac: macOS schedules its vCPUs (on
performance and efficiency cores on the M4 Pro), so those conclusions are not
bare-metal Linux evidence; bare-metal Linux is unmeasured. The local-queue and
idle-spin numbers also come from 4-vCPU GitHub Actions Linux runners (x64,
Neoverse-N2, Neoverse-V3).

- The PR's old default, 1.5 x physical cores, lost up to 40% on the M5 Ultra
  (react-10000 578 vs 414 ms, 2.3x the CPU): idle workers cost CPU and wakeups,
  and more so on macOS.
- With wake coalescing and one worker per CPU it matches main within about 1.5%
  on all three machines.
- What still grows with the worker count is the scan. It uses about 8 cores on
  average, bounded by the reads and by how fast the graph is found, so extra
  module-task workers only spread the work thinner. On macOS the resolver's
  `lstat` calls on the workers do slow the readers' `open` calls when measured
  alone (a microbenchmark, and a readdir cache that cut the time per `open`
  from 50 to 33 us), but that was never shown to be why fewer lanes are
  faster: the JS-hook benchmark, which reads no files, also gets faster with
  fewer lanes.
- Capping the async lanes at 8 on the 36-core Mac while the pool keeps 36 for
  the link and render stages: react-10000 -6%, react-dashboard -4%, Vite
  react-dashboard -13%, three -6% against main (an older runtime, before the
  adaptive spin, the local queues and the in-place yield). On the Linux VM any
  cap was slower (8 lanes +10 to +17%), so the cap is macOS only.
- macOS now caps at 6. Re-measured with the current runtime on the M4 Pro (14
  cores: 10 performance, 4 efficiency): one release binary with the lane count
  switched by a test-only env var, the 15 benchmark cases plus the two JS-hook
  cases, paired rounds in rotating order, an A/A control at -0.1% wall.
  Against 8 lanes (30 pairs): no cap had the same wall time (-0.07%
  [-0.30, +0.18]) with 5.6% more CPU (every case) and 0.7% more peak RSS, and
  the JS hooks took 1.2% longer with 7.8% more CPU; 10 lanes was like no cap.
  6 lanes was 1.1% faster ([-1.43, -0.84]) with 8.1% less CPU (every case),
  and the JS hooks 0.9% faster with 4.5% less CPU. A second run (16 pairs) gave
  6 lanes -1.4% wall, 7 lanes -0.5%, 5 lanes +0.1% (5 cases slower, 3 faster)
  and 4 lanes +4.5% (14 cases slower); CPU falls with every lane removed (7:
  -3.7%, 5: -10.3%, 4: -12.3%), but below 6 the wall time is lost, so 6 is
  the fastest count. One case paid in some runs: Vite three was about 1%
  slower with 6 lanes (+0.2 to +1.5%). With 500 us reads (alone or with a JS transform hook per
  module) every count measured, from 4 lanes to no cap, was within 0.4% wall
  time and within noise on CPU: the reads bound the build. Not measured: other
  Macs. The cap now also applies to 7- and 8-core Macs, and 6 lanes on the
  36-core Mac (or any Mac with more performance cores than the M4 Pro) may be
  too few; only 8 was measured there. Several builds at once in one process:
  see "Unresolved Questions".
- On Linux nothing in the kernel makes fewer lanes cheaper. The lane cap does
  not follow the reader count, which grows when reads are slow.
- On a 13-vCPU Linux VM the scan was slower than main's. That VM is OrbStack on
  the M4 Pro: macOS schedules its vCPUs on performance and efficiency cores, so
  its numbers are not bare-metal Linux numbers, and nothing that depends on
  thread counts or core types was tuned from it. Two runtime changes
  closed part of it, and only together; why both are needed is not known.
  - Queue order. A new module task's first poll only starts its read, so reads
    overlap with parsing only if that poll comes soon. With one shared FIFO,
    what the workers scheduled waited behind the parse work the readers had
    woken, and reads came in bursts (react-10000: 7 of 25 five-millisecond
    windows with no read; main had none). The runtime first took what pool
    workers scheduled from a second queue (one for all workers) before other
    threads' wakes. Alone, this removed the bursts but not the scan time. It
    now gives each worker its own local queue, as tokio does: a worker takes
    from its own queue first, then other threads' wakes, then other workers'
    queues, and every 61st take looks at other threads' wakes first. That made
    the 15-case benchmark about 0.7% faster on the N2 and x64 CI runners and
    about 0.3% slower on the M4 Pro.
  - Per-runnable shared counters: each update moved one cache line between
    all workers. The event counters are now sharded per thread, and the live
    gauges sit behind a feature that rolldown leaves off. Alone, no measurable
    change.
  - Together: react-10000's scan about 4.5 ms faster than before, in three
    separate runs. In the 15-case benchmark (interleaved, 20 rounds) no case is
    significantly slower than main; a phase-timing run still showed react-3000
    and react-10000 about 2% slower. react-10000's scan is still about 6 to 7%
    slower.
- JS hooks were 4 to 6% slower on that VM because the JS thread woke workers
  itself: 3 to 5 times main's JS-thread futex wakes on a hook-heavy build. Only
  one idle drainer spins at a time, and it stopped spinning when it found work,
  so the JS thread's next push had to wake a parked one.
- Rejected: a spinner that hands its spin to a parked lingerer when it finds
  work, as tokio's last searching worker notifies another worker. On that VM it
  cut the JS-thread wakes to about 1.3 to 2 times main's and the hook
  round-trip gap from +4.6% to +1.1% (sync) and +5.7% to +2.9% (async), but the
  VM is not Linux evidence, and on macOS (M4 Pro) it gained no wall time, cost
  about 11% more CPU on the hook benchmark and made react-dashboard (a JS plugin
  per CSS file) 1.4 to 2.3% slower. Every target keeps one spinner without a
  handoff; threadless WASI has no spin at all.
- The spin pays only for fast answers. On 4-vCPU GitHub Actions Linux runners,
  turning it off made the JS-hook benchmark 26 to 30% slower on Neoverse-N2
  and 3 to 5% on x64; there 99.8 to 99.9% of spins found work, most within
  5 us. With slow reads (500 us each) only 20 to 38% of spins found work, and
  the 50 us spin made the build use 4 to 8% more CPU than main, all user time;
  with the spin off it used 1.6 to 1.9% less than main at the same wall time.
  Warm builds barely spin on those runners (14 to 220 idle episodes per
  build). So the spin is adaptive (principle 5). Its cutoff is one half, but
  the real cutoff is soft, near a 0.7 to 0.8 hit rate: a few misses in a row
  turn the spin off, and then only the probes (every 8th skipped spin) can
  raise the share. Hooks and slow reads are far from it on both sides.
- With the adaptive spin, slow reads use 4.6 to 5.9% less CPU at the same wall
  time (+0.8 to +1.9% against main), and warm builds and the hook benchmark
  did not change (x64, Neoverse-V3, M4 Pro). On the M4 Pro with slow reads it
  spun half as often, and 58 to 71% of its spins found work, against 31 to 51%
  before. With the rule switched on and off in one binary on Neoverse-N2, warm
  builds and hooks moved less than 0.5% (not significant), slow reads used 5
  to 6.4% less CPU, and slow reads with a JS transform hook on every module kept
  the same wall time with 4% less CPU (7.5% on Neoverse-V3).
- Rejected: stop spinning after K misses in a row, until a park ends within
  the spin window. Slow-read misses come in short runs, so with K = 2 the
  spin still ran 36 to 58% of its misses and lost 34 to 66% of its hits.
  Also rejected: spin only while JS calls are pending. The runtime cannot see
  napi's calls without a new link between the crates, a pending call can be a
  slow async hook, and warm file reads are fast answers too.
- Not taken: a fixed 10 us spin with no hit rate. It came within about 1% of
  the adaptive spin everywhere measured: more CPU saved with slow reads plus a
  JS hook, less with plain slow reads. On the Neoverse-N2 hook benchmark it was about
  1% slower than the 50 us spin (the adaptive spin: 0.4%, not significant),
  because 2 to 3.5% of the hits came after 10 us and became a park and a wake,
  which is expensive there.

## Unresolved Questions

- **Is 6 the right macOS lane cap?** It was chosen on the 14-core M4 Pro
  only (see "Sizing"). Macs with more performance cores may want more lanes,
  small Macs fewer; a cap that follows the performance-core count is a guess
  until a second machine is measured.

  With k builds at once in one process (k copies of three, M4 Pro), 6 lanes
  is slower than 8 around k = 7 to 10: at k = 8 +4% and +20% in two runs,
  because a run took either about 850 or about 1,030 ms. It is still faster
  than main at every k measured: 3.5% at k = 4, 10 to 22% at k = 6 to 12.
  The cause: Rayon gives a new job to a thread that waits in a join before
  it wakes a sleeping one (a waiting join counts as searching for work), so
  the join of a build that is behind runs another build's minify, about
  230 ms. With 8 lanes the same happens from about 12 builds. A minify pool
  of its own removes it (6 lanes: k = 8 -11.5%, k = 12 -10.3%) and costs
  single builds 0.4% wall and 1% RSS. It is a second CPU pool, so whether to
  add it is an open decision.

- **Should the vitest suite run inside workerd?** Not today: the tests read
  fixtures from disk, spawn processes and use snapshots, and workerd has no
  `fs` or `process`. Preferred: port scenarios case by case into
  `packages/workerd-tests/worker.js` (fixtures as virtual modules, the Node
  driver asserts). `@cloudflare/vitest-pool-workers` would be a standalone
  project, worth it only if many tests must live inside workerd.
- Should an idle preloaded Worker's load failure latch the crash flag? See
  implementation.md, "Crash latch".

## Related

- [implementation.md](./implementation.md) — the machinery
- [napi-rs `wasi-heap-sync-design.md`](https://github.com/napi-rs/napi-rs/blob/main/cli/docs/wasi-heap-sync-design.md) —
  the threaded WASI memory-size bug and its fix
- [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md) —
  rebuild ownership and `ScanStageCache`; deferred drops are in
  implementation.md, "Deferred drop worker"
