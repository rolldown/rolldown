# Filesystem & I/O Concurrency Scaling — Design & Principles

## Summary

Rolldown reads source files on Tokio's blocking pool while Tokio workers scan the module graph. Oxc caches per-path metadata. [Implementation](./implementation.md)

## Design principles and trade-offs

The blocking pool keeps blocking file calls off the Tokio workers. It has at most `ROLLDOWN_MAX_BLOCKING_THREADS` threads, 4 by default, and its threads exit when idle, so an idle process keeps no reader threads.

## Rejected Alternatives

- **Sharded persistent reader threads:**
  - #12040 routed native reads through `rolldown-io-*` threads with one queue each, 4 on macOS and `available_parallelism().clamp(4, 32)` elsewhere, to avoid the shared queue of Tokio's blocking pool.
  - On a 14-core M4 Pro, removing them changed wall time by -0.7% on react-10000 and +0.3% on react-dashboard, within noise. CPU cycles went up by about 1%, and peak footprint went down by 15 MiB and 11 MiB. On macOS the pool had 4 threads, the same as the blocking pool.
  - The threads never exit, so idle memory reclaim had to visit each of them, and `ROLLDOWN_MAX_BLOCKING_THREADS` also set their count. They were removed again.
- **Whole-directory `read_dir` snapshot caching (`ShardedDirCache` in `OsFileSystem`):**
  - Treating a miss in a cached `read_dir` listing as proof of `NotFound` broke two real behaviors: files written via `node:fs` mid-scan inside a `transform` hook became invisible (`UNRESOLVED_IMPORT`), and non-ASCII filenames that case-fold to ASCII on macOS APFS (such as `K.js` `U+212A` imported as `./K.js`) were rejected.
  - Falling back to the OS on misses paid a double syscall tax (`read_dir` + `lstat`), making builds 17–32 ms slower than plain `FileSystemOs`.
  - Removing `ShardedDirCache` completely and relying on `oxc_resolver`'s lock-free per-path `CachedMeta` (`AtomicU8`) keeps OS filename normalization/case-folding rules and keeps newly created files visible whenever that path has not already been probed in the same scan, while reducing peak RSS by 17–30 MiB and improving wall time by 1.7–4.4 ms on `react-10000` (trading only 9–13 ms on extension-probing `react-dashboard` builds on M5 Ultra).

## Unresolved Questions

- **More read concurrency on Linux and Windows.** Whether more than 4 blocking threads speed up source reads there is not measured. Measure before raising the default.
- **Cold and remote storage.** Measure time to first parsed module and overall throughput on cloud block storage, VirtioFS and WSL2.

## Related

- [implementation.md](./implementation.md) — components, data structures, and invariants
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md) — when scan and resolver caches are cleared and dropped
