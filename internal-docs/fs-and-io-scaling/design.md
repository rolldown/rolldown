# Filesystem & I/O Concurrency Scaling — Design & Principles

## Summary

During module graph scanning, Rolldown concurrently resolves thousands of specifiers and reads thousands of source files while parsing JavaScript/TypeScript on Tokio workers. Unbounded or poorly coordinated VFS calls cause severe kernel lock contention on high-core hosts (such as 36-core Apple Silicon with APFS) and cross-thread async runtime wakeup thrashing. This design bounds concurrent kernel VFS calls, caches directory snapshots per scan, and adaptively batches I/O completions onto Tokio. For the concrete machinery, see [implementation.md](./implementation.md).

## Design Principles & Trade-offs

1. **Keep Tokio workers off blocking filesystem reads without bottlenecking on a single global mutex.**
   - Blocking `std::fs::read` directly on Tokio worker threads stalls async task polling across all active module tasks. Conversely, Tokio's default `spawn_blocking` funnels bursts of 10k–25k file reads through a single shared queue lock and dynamically spawns/parks threads. Dedicated OS reader shards (`rolldown-io-*`) avoid blocking async workers and shard channel contention.

2. **Bound concurrent VFS operations to stay out of kernel vnode/fd spinlock collapse (`IO_SHARDS = 4`, `READDIR_STRIPES = 2`).**
   - Empirically on 36-core macOS / APFS (`Mac17,15`), concurrent `open`/`read`/`close` and `read_dir` throughput follows a sharp U-curve: fewer than 4 reader shards starves I/O, `4` file-reader shards + `2` `read_dir` stripes achieves minimum wall time, and `>= 5+4` triggers multi-second kernel spinlock contention (`sys` CPU spikes).
   - **Trade-off (system-specific):** `4 + 2` is tuned for warm local SSDs on macOS/APFS. Cold-cache NVMe on Linux (`ext4`/`xfs`) or high-latency filter-driver / network filesystems (Windows NTFS + Defender, VirtioFS, WSL2, NFS) may benefit from higher I/O queue depth.

3. **Adaptive burst batching (`MAX_SPAWN_BATCH = 8`) amortizes cross-thread Tokio wakeups.**
   - Spawning 20,000+ individual tasks from external OS threads onto a 36-worker Tokio runtime hammers Tokio's global injection queue mutex and OS condvar wakeups (`__psynch_cvsignal` on XNU).
   - Probing `try_recv()` after completing one read gives zero batching latency when the queue is shallow, while draining up to 8 ready reads into one `rt.spawn(...)` cuts cross-thread wakeups by up to 87.5% during wide fanout.
   - **Trade-off (system-specific):** Reading up to 7 additional queued files before spawning the first continuation assumes individual reads are sub-100 µs (warm local SSD). On high-latency cold disks or multi-megabyte files, synchronous batching can introduce head-of-line delay.

4. **Snapshot directory entries once per scan instead of issuing repeated `stat` probes.**
   - Module resolution probes multiple extensions, index files, `package.json`, `tsconfig.json`, and `node_modules` ancestors per specifier. Caching sorted `read_dir` entries (`ShardedDirCache`) plus 4-level negative ancestor checks turns repeated `stat` syscalls into in-memory binary searches while falling back to the OS for symlinks and potential case-insensitive matches.

5. **Avoid `fstat` for typical small source files (`< 16 KiB`).**
   - Most JS/TS source modules fit within 16 KiB. Reading directly into a 16 KiB stack buffer first avoids an extra `fstat` syscall per module, falling back to `file.metadata()` + `read_to_end` only when the first read fills the buffer.

## Unresolved Questions & Cross-Platform Verification Checklist

Because several constants and fast paths above interact directly with OS kernels, filesystems, and CPU topologies, **carefully verify the following before changing cross-platform defaults**:

- **Linux (`ext4`/`xfs`) and Windows (`NTFS`) concurrency sweeps:** Re-sweep `(IO_SHARDS, READDIR_STRIPES)` on Linux (both warm page cache and cold NVMe) and Windows NTFS (`ci: windows`) to determine whether `IO_SHARDS = 4, READDIR_STRIPES = 2` should become per-OS `#[cfg(target_os = ...)]` constants.
- **Cold-disk / virtual-FS head-of-line latency in `MAX_SPAWN_BATCH = 8`:** Verify on cold cloud block storage, Docker `overlay2`, VirtioFS, and WSL2 that synchronous batching of 8 reads does not stall initial AST parsing; consider an elapsed-time or byte-size bailout if needed.
- **Partial reads on FUSE / network filesystems in `read_bytes_fast` / `read_to_string_fast`:** On POSIX local filesystems a read returning `n < 16384` implies EOF, whereas FUSE, NFS/SMB, or interrupted reads (`EINTR`) may return short reads before EOF. Verify or guard with an EOF/retry check for non-local filesystems.
- **Case-insensitive Unicode & Windows path edge cases in `ShardedDirCache`:** Verify NFD/NFC Unicode filenames on macOS APFS, case-folded non-ASCII filenames and trailing dots/spaces on Windows NTFS, and user JS plugins writing files via `node:fs` mid-scan into already-cached directories.
- **Parallelism thresholds across core counts and NUMA (`ScanStage >= 256`, `build_lookup_table >= 512 KiB`):** Verify on 2–4 vCPU CI runners, 8-core laptops, and multi-CCD / dual-socket x86_64 servers.

## Related

- [implementation.md](./implementation.md) — components, data structures, and invariants
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md) — when scan, directory, and resolver caches are cleared and dropped
