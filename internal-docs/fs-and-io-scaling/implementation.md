# Filesystem & I/O Concurrency Scaling — Implementation

> The rationale, OS/filesystem trade-offs, and cross-platform verification checklist live in [design.md](./design.md).

## Summary

Native source reads run on Tokio's blocking pool, and OS filesystem operations delegate to Oxc.

## Components & Invariants

### 1. Native source reads (`crates/rolldown/src/utils/load_source.rs`)

The load hook runs before the filesystem fallback. On native targets, the fallback reads the file with `spawn_blocking`, and the module task awaits the result. The blocking pool has at most `ROLLDOWN_MAX_BLOCKING_THREADS` threads, 4 by default (`crates/rolldown_binding/src/lib.rs`). Wasm reads inline.

### 2. `OsFileSystem` (`crates/rolldown_fs/src/os.rs`)

- Wraps `Arc<oxc_resolver::FileSystemOs>`, delegating file reads (`read`, `read_to_string`) and metadata lookups (`metadata`, `symlink_metadata`, `read_link`, `canonicalize`) directly to Oxc's OS filesystem implementation, which reads through EOF and handles Yarn PnP paths.
- Per-path metadata caching is handled inside `oxc_resolver::Cache` (`CachedPath`), so newly created files that have not yet been probed and OS-specific filename normalization/case-folding rules behave identically to the underlying filesystem.

## Related

- [design.md](./design.md) — principles, rejected alternatives, and verification matrix
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md) — deferred cache teardown lifecycle
