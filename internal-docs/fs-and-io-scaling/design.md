# Filesystem & I/O Concurrency Scaling — Design & Principles

## Summary

Rolldown reads source files while the runtime's workers scan the module graph. The native reader pool limits concurrent reads and keeps blocking file calls off those workers. Oxc caches per-path metadata. [Implementation](./implementation.md)

## Design principles and trade-offs

Sharded persistent OS reader threads keep blocking file calls off the runtime's workers without funneling thousands of reads through Tokio's single global blocking-pool mutex. On macOS (XNU / APFS), `open`/`read`/`close` contends on vnode and namecache locks past ~4 concurrent readers, so macOS defaults to `4` reader shards (`ROLLDOWN_MAX_BLOCKING_THREADS` overrides this when set). On Linux (`ext4`/`xfs` lockless RCU path walk) and other native targets, file reads scale well with core count, so the pool defaults to `available_parallelism().clamp(4, 32)` and spawns each shard lazily on first use so small builds only start as many threads as they touch.

With warm fixtures on the 36-core M5 Ultra, replacing the sharded 4-reader pool with Tokio’s blocking pool (also capped at 4 blocking threads) added 8.0 ms at 14 workers and 15.0 ms at 36 workers on React 10k, along with 144 ms and 303 ms of aggregate system CPU, respectively; on the dashboard, the corresponding wall-time increases were 2.3 ms and 4.3 ms.

## Rejected Alternatives

- **Whole-directory `read_dir` snapshot caching (`ShardedDirCache` in `OsFileSystem`):**
  - Treating a miss in a cached `read_dir` listing as proof of `NotFound` broke two real behaviors: files written via `node:fs` mid-scan inside a `transform` hook became invisible (`UNRESOLVED_IMPORT`), and non-ASCII filenames that case-fold to ASCII on macOS APFS (such as `K.js` `U+212A` imported as `./K.js`) were rejected.
  - Falling back to the OS on misses paid a double syscall tax (`read_dir` + `lstat`), making builds 17–32 ms slower than plain `FileSystemOs`.
  - Removing `ShardedDirCache` completely and relying on `oxc_resolver`'s lock-free per-path `CachedMeta` (`AtomicU8`) keeps OS filename normalization/case-folding rules and keeps newly created files visible whenever that path has not already been probed in the same scan, while reducing peak RSS by 17–30 MiB and improving wall time by 1.7–4.4 ms on `react-10000` (trading only 9–13 ms on extension-probing `react-dashboard` builds on M5 Ultra).

## Unresolved Questions & Cross-Platform Verification Checklist

Because several constants and fast paths above interact directly with OS kernels, filesystems, and CPU topologies, **carefully verify the following before changing cross-platform defaults**:

- **Windows (`NTFS`) concurrency sweeps:** Verify whether Windows NTFS filter-driver workloads prefer scaling up to `available_parallelism().clamp(4, 32)` or a tighter upper bound (`ci: windows`).
- **Cold and remote storage.** Measure time to first parsed module and overall throughput on cloud block storage, VirtioFS and WSL2.

## Related

- [implementation.md](./implementation.md) — components, data structures, and invariants
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md) — when scan and resolver caches are cleared and dropped
