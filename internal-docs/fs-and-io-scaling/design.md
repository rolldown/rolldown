# Filesystem & I/O Concurrency Scaling — Design & Principles

## Summary

Rolldown reads source files while Tokio workers scan the module graph. The native reader pool limits concurrent reads and keeps blocking file calls off those workers. Oxc caches per-path metadata. [Implementation](./implementation.md)

## Design principles and trade-offs

Four OS threads provide bounded read concurrency. With warm fixtures on the 36-core M5 Ultra, replacing the four readers with Tokio’s blocking pool added 8.0 ms at 14 workers and 15.0 ms at 36 workers on React 10k. It also added 144 ms and 303 ms of aggregate system CPU, respectively. On the dashboard, the corresponding wall-time increases were 2.3 ms and 4.3 ms. The worker counts refer to each of the Rayon and Tokio pools. Both variants allowed four Tokio blocking threads.

The original macOS tuning sweep also varied directory caching. The four-reader setting still beats the blocking-pool alternative after removing that directory cache. The best reader count for cold storage, other filesystems and other operating systems remains open.

## Rejected Alternatives

- **Whole-directory `read_dir` snapshot caching (`ShardedDirCache` in `OsFileSystem`):**
  - Treating a miss in a cached `read_dir` listing as proof of `NotFound` broke two real behaviors: files written via `node:fs` mid-scan inside a `transform` hook became invisible (`UNRESOLVED_IMPORT`), and non-ASCII filenames that case-fold to ASCII on macOS APFS (such as `K.js` `U+212A` imported as `./K.js`) were rejected.
  - Falling back to the OS on misses paid a double syscall tax (`read_dir` + `lstat`), making builds 17–32 ms slower than plain `FileSystemOs`.
  - Removing `ShardedDirCache` completely and relying on `oxc_resolver`'s lock-free per-path `CachedMeta` (`AtomicU8`) keeps OS filename normalization/case-folding rules and keeps newly created files visible whenever that path has not already been probed in the same scan, while reducing peak RSS by 17–30 MiB and improving wall time by 1.7–4.4 ms on `react-10000` (trading only 9–13 ms on extension-probing `react-dashboard` builds on M5 Ultra).

## Unresolved Questions & Cross-Platform Verification Checklist

Because several constants and fast paths above interact directly with OS kernels, filesystems, and CPU topologies, **carefully verify the following before changing cross-platform defaults**:

- **Linux (`ext4`/`xfs`) and Windows (`NTFS`) concurrency sweeps:** Re-sweep `IO_SHARDS` on Linux (both warm page cache and cold NVMe) and Windows NTFS (`ci: windows`) to determine whether `IO_SHARDS = 4` should become a per-OS `#[cfg(target_os = ...)]` constant.
- **Cold and remote storage.** Measure time to first parsed module and overall throughput on cloud block storage, VirtioFS and WSL2.
- **Deferred barrel resolution.** Check the 256-record parallelism threshold on small CI runners and multi-socket systems.

## Related

- [implementation.md](./implementation.md) — components, data structures, and invariants
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md) — when scan and resolver caches are cleared and dropped
