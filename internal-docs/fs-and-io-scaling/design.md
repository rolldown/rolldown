# Filesystem & I/O Concurrency Scaling — Design & Principles

## Summary

Rolldown reads source files while the runtime's workers scan the module graph. The native reader pool keeps blocking file calls off those workers, starts small and adds readers only when reads are slow. Oxc caches per-path metadata. [Implementation](./implementation.md)

## Design principles and trade-offs

Reader threads only wait in `open` and `read`, so the workers keep computing while reads are in flight. Reading on the workers instead was 1 to 6% slower on macOS with a warm cache, and 19 to 62% slower on Linux when each read waited on storage.

- **One queue.** Every reader takes from one queue. A slow or stuck read holds back only its own reader. With one queue per reader and round-robin hand-out, every read queued behind a stuck one waited too, for the life of the process.
- **Wake one searcher.** A submit wakes a sleeping reader only when no reader is already looking for work; the reader that takes a job and sees more queued wakes the next. With a warm cache, busy readers then take reads one after another without a wake-up each. At most one wake-up is in flight at a time, so a queued read may wait for wake-ups, but never for a busy reader's read while another reader sleeps. Handing a read to an awake, busy reader instead cost about 1% from 8 readers up and doubled the latency of slow reads.
- **Few readers, more when reads are slow.** The pool starts with `min(4, cores / 2)` readers, at least 1. With a warm cache, half the cores as readers was about 1% faster on 4-core machines, and 4 readers were as fast as 13 on a 13-vCPU Linux VM with 3 to 9% less memory. But when each read waited 0.5 ms on storage, half the readers made builds 55 to 60% slower on 4 cores, and on Linux 13 readers were about 3x faster than 4. So a reader that sees 3 slow reads in a row (over 250 us each, against 20 to 130 us from a warm cache) while jobs are still queued and no reader sleeps adds one reader, up to the old fixed count (4 on macOS, `clamp(cores, 4, 32)` elsewhere) or `ROLLDOWN_MAX_BLOCKING_THREADS`. After each growth every reader starts its streak again, so the next growth needs 3 slow reads under the new count.
- **Why 3 in a row.** With a warm cache on macOS, single reads of 1 to 10 ms happen in about one build in five while the queue is thousands of reads deep. They spend under 0.2 ms on the CPU, so they wait on kernel locks or for a core. Growing on one such read started a loop: more readers, more contention in APFS, more slow reads, up to 14 readers. Warm Windows builds also passed 1 ms. Slow storage makes every read slow, so 3 in a row still finds it at once.
- **Never past the old count.** A slow read is measured in wall time, which also counts kernel lock waits and waits for a core, and nothing checks that a growth helped. With 2 or 3 builds at once on a 14-core M4 Pro, every process grew from 4 to 14 readers and the batch took 7 to 35% longer than with the 4-reader pool; capped at 4 it was even. On Linux and Windows the cap is the old count already.
- **Idle exit.** A reader with no work for 10 s exits, so a watch process or dev server does not keep it. Starting a thread again costs tens of microseconds.
- **No monitor thread.** Growth is decided when a read is submitted and when a read ends. A submit also adds a reader when every reader is busy and none took a job for 10 ms, so reads that never return cannot hold the queue as long as new reads come in, until the pool reaches its max. On macOS with 8 or more cores the pool starts at its max of 4, so this rule never adds a reader there. The rule cannot tell a hung read from a long one, and a reader that has just ended a read still looks busy until it takes the next job. So reads over 10 ms can add a reader even when none hangs; the max bounds this. If every reader hangs and no read follows, the queued reads wait for one to return; a monitor thread would cover that, but the build waits on the hung reads anyway.

With warm fixtures on the 36-core M5 Ultra, replacing the sharded 4-reader pool with Tokio’s blocking pool (also capped at 4 blocking threads) added 8.0 ms at 14 workers and 15.0 ms at 36 workers on React 10k, along with 144 ms and 303 ms of aggregate system CPU, respectively; on the dashboard, the corresponding wall-time increases were 2.3 ms and 4.3 ms.

## Rejected Alternatives

- **Reads on the runtime's workers (inline or on blocking lanes).** See above: slower on macOS, and much slower on Linux with slow storage.
- **A fixed smaller reader count on small machines.** Faster by about 1% with a warm cache, 55 to 60% slower with slow reads.
- **Grow on one read over 1 ms.** It fired in about one warm macOS build in five and in every warm Windows build. It found 0.5 ms storage only because loaded reads then pass 1 ms.
- **Growth up to the cores on macOS.** About 2.8x faster than 4 readers on a 14-core M4 Pro when every read slept 0.5 ms (a best case for more readers), but 7 to 35% slower with parallel builds (see above).
- **Grow only while the read rate rises.** A prototype matched the plain rule on a quiet machine but stopped at 5 to 7 readers under CPU load, where the plain rule reached 16 to 17 thousand reads per second against 5 to 7 thousand. It needs a better estimator.
- **One `Mutex` around the queue.** Every submit and every take locked it. That cost 0.5 to 0.8% on a 14-core M4 Pro, where std's mutex is pthread based; `parking_lot` did not help, parking readers with `thread::park` helped a little, and the lock-free queue removed the cost.
- **Whole-directory `read_dir` snapshot caching (`ShardedDirCache` in `OsFileSystem`):**
  - Treating a miss in a cached `read_dir` listing as proof of `NotFound` broke two real behaviors: files written via `node:fs` mid-scan inside a `transform` hook became invisible (`UNRESOLVED_IMPORT`), and non-ASCII filenames that case-fold to ASCII on macOS APFS (such as `K.js` `U+212A` imported as `./K.js`) were rejected.
  - Falling back to the OS on misses paid a double syscall tax (`read_dir` + `lstat`), making builds 17–32 ms slower than plain `FileSystemOs`.
  - Removing `ShardedDirCache` completely and relying on `oxc_resolver`'s lock-free per-path `CachedMeta` (`AtomicU8`) keeps OS filename normalization/case-folding rules and keeps newly created files visible whenever that path has not already been probed in the same scan, while reducing peak RSS by 17–30 MiB and improving wall time by 1.7–4.4 ms on `react-10000` (trading only 9–13 ms on extension-probing `react-dashboard` builds on M5 Ultra).

## Unresolved Questions & Cross-Platform Verification Checklist

Because several constants and fast paths above interact directly with OS kernels, filesystems, and CPU topologies, **carefully verify the following before changing cross-platform defaults**:

- **Windows (`NTFS`) concurrency sweeps:** Verify whether Windows NTFS filter-driver workloads prefer scaling up to `available_parallelism().clamp(4, 32)` or a tighter upper bound (`ci: windows`).
- **Cold and remote storage.** Measure time to first parsed module and overall throughput on cloud block storage, VirtioFS and WSL2.
- **Readers that wait for a core look like slow storage.** On macOS the cap of 4 bounds this. On Linux and Windows a busy machine can still grow the pool up to the old count (the cores, 4 to 32). A check that growth raised the read rate would be the general fix.

## Related

- [implementation.md](./implementation.md) — components, data structures, and invariants
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md) — when scan and resolver caches are cleared and dropped
