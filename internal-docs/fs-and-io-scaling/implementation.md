# Filesystem & I/O Concurrency Scaling — Implementation

> The rationale, OS/filesystem trade-offs, and cross-platform verification checklist live in [design.md](./design.md).

## Summary

Native source reads use a platform-sized sharded reader pool, and OS filesystem operations delegate to Oxc.

## Components & Invariants

### 1. Native source reads (`crates/rolldown_utils/src/futures.rs`)

The load hook runs before the filesystem fallback. On native targets, `read_on_io_pool` dispatches each file read in round-robin order across a sharded pool of lazily spawned persistent OS threads (`rolldown-io-0..N`), each with its own `mpsc` queue (avoiding Tokio's single global blocking-pool mutex). By default, `N` is `4` on macOS (avoiding XNU/APFS vnode & namecache lock contention) and `available_parallelism().clamp(4, 32)` on Linux and other native targets, with `ROLLDOWN_MAX_BLOCKING_THREADS` overriding `N` when set. The worker reads the source and sends the result through a oneshot channel to the waiting module task. Parsing and subsequent hooks continue in that task. Wasm uses the existing inline filesystem path. The [idle memory reclaim round](../memory-reclaim/implementation.md) also visits native readers that have already started.

### 2. `OsFileSystem` (`crates/rolldown_fs/src/os.rs`)

- Wraps `Arc<oxc_resolver::FileSystemOs>`, delegating file reads (`read`, `read_to_string`) and metadata lookups (`metadata`, `symlink_metadata`, `read_link`, `canonicalize`) directly to Oxc's OS filesystem implementation, which reads through EOF and handles Yarn PnP paths.
- Per-path metadata caching is handled inside `oxc_resolver::Cache` (`CachedPath`), so newly created files that have not yet been probed and OS-specific filename normalization/case-folding rules behave identically to the underlying filesystem.

## Related

- [design.md](./design.md) — principles, rejected alternatives, and verification matrix
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md) — deferred cache teardown lifecycle
