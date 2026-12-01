# Filesystem & I/O Concurrency Scaling — Implementation

> The rationale, OS/filesystem trade-offs, and cross-platform verification checklist live in [design.md](./design.md).

## Summary

Native source reads use a bounded reader pool. OS filesystem operations delegate to Oxc, and the resolver maintains an index of eligible package exports.

## Components & Invariants

### 1. Native source reads (`crates/rolldown_utils/src/futures.rs`)

The load hook runs before the filesystem fallback. On native targets, `read_on_io_pool` sends one closure to one of four persistent OS threads (`rolldown-io-0..3`) in round-robin order. The closure reads the source and sends the result through a oneshot channel to the waiting module task. Parsing and subsequent hooks continue in that task. Wasm uses the existing inline filesystem path.

### 2. `OsFileSystem` (`crates/rolldown_fs/src/os.rs`)

- Wraps `Arc<oxc_resolver::FileSystemOs>`, delegating file reads (`read`, `read_to_string`) and metadata lookups (`metadata`, `symlink_metadata`, `read_link`, `canonicalize`) directly to Oxc's OS filesystem implementation, which reads through EOF and handles Yarn PnP paths.
- Per-path metadata caching is handled inside `oxc_resolver::Cache` (`CachedPath`), so newly created files that have not yet been probed and OS-specific filename normalization/case-folding rules behave identically to the underlying filesystem.

### 3. Package exports index (`crates/rolldown_resolver/src/resolver.rs`)

- `FastExportsTable` indexes exact subpaths in large package exports maps, separately for imports and requires. Reuse depends on the actual importer directory, the nearest package scope, and the absence of a closer installation.
- Oxc resolves requests affected by the importing file’s tsconfig, browser mappings in the importing or target package, and custom alias fields. Package imports beginning with `#` also go through Oxc.
- A partial scan clears the tables and their directory associations so a changed manifest or a newly installed package can take effect.

## Related

- [design.md](./design.md) — principles, rejected alternatives, and verification matrix
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md) — deferred cache teardown lifecycle
