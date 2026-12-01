# Filesystem & I/O Concurrency Scaling — Implementation

> The rationale, OS/filesystem trade-offs, and cross-platform verification checklist live in [design.md](./design.md).

## Summary

Filesystem metadata caching lives in `crates/rolldown_fs/src/os.rs` (`OsFileSystem` + `ShardedDirCache`), off-thread file reading and adaptive Tokio task batching live in `crates/rolldown_utils/src/futures.rs` (`ShardedIoPool`), and the package exports index lives in `crates/rolldown_resolver/src/resolver.rs`.

## Components & Invariants

### 1. `ShardedIoPool` (`crates/rolldown_utils/src/futures.rs`)

- Active on non-Wasm targets (`#[cfg(not(target_family = "wasm"))]`).
- Spawns `IO_SHARDS = 4` persistent OS threads (`rolldown-io-0..3`), selected round-robin via an atomic counter.
- Supports two command variants:
  - `IoCmd::Plain`: executes a closure and signals completion (used by `read_on_io_pool` via a `futures::channel::oneshot` channel in `crates/rolldown/src/utils/load_source.rs`).
  - `IoCmd::ReadThenSpawn`: executes `read_and_make()` on the I/O thread, checks `rx.try_recv()`, and coalesces up to `MAX_SPAWN_BATCH = 8` ready continuations into a single `rt.spawn(...)` call onto the Tokio runtime.

### 2. `ShardedDirCache` & Stack First-Read (`crates/rolldown_fs/src/os.rs`)

- Enabled on `OsFileSystem` whenever `yarn_pnp` is false.
- **Structure:** 256 `RwLock` shards keyed by FNV-1a path hash (`NUM_SHARDS = 256`), storing `Arc<OnceLock<CachedDir>>` per directory path so concurrent misses for the same directory coalesce onto a single `OnceLock::get_or_init`.
- **Bounded `read_dir` concurrency:** Uncached `std::fs::read_dir` calls acquire one of `READDIR_STRIPES = 2` striped `Mutex<()>` gates before entering the kernel.
- **Case-insensitivity safety:** Each `DirEntries` stores both sorted exact `(Box<OsStr>, DirEntryKind)` pairs and sorted deduplicated lowercase ASCII hashes (`ascii_lower_hashes`). Exact hits on `File` or `Dir` return immediately; exact misses return `NotFound` **only** if the filename is ASCII and absent from `ascii_lower_hashes`. Potential case-only mismatches, non-ASCII misses, `Symlink`, and `Unknown` entries delegate to `FileSystemOs` (`inner.metadata` / `inner.symlink_metadata`).
- **Negative ancestor short-circuit:** `ancestor_proves_missing_dir` walks up to 4 parent levels in `ShardedDirCache`; if a cached ancestor is `NotFound`, a regular `File`, or definitively lacks the child directory segment, the descendant directory is recorded as `NotFound` without syscalls.
- **Invalidation & lifetime:**
  - `OsFileSystem::write` and `remove_file` invalidate both the path and its parent shard entry; `create_dir_all` and `remove_dir_all` clear all shards.
  - `ModuleLoader` clears `dir_cache` at the start of a scan (`crates/rolldown/src/module_loader/module_loader.rs`), and `Bundle` extracts and drops `dir_cache` on `rolldown-deferred-drop` after `buildEnd` in non-incremental builds (`crates/rolldown/src/bundle/bundle.rs`).
- File contents are read through Oxc’s filesystem implementation, which reads to EOF and handles Yarn PnP paths.

### 3. Package exports index (`crates/rolldown_resolver/src/resolver.rs`)

- `FastExportsTable` indexes exact subpaths in large package exports maps, separately for imports and requires. Reuse depends on the actual importer directory, the nearest package scope, and the absence of a closer installation.
- Oxc resolves requests affected by the importing file’s tsconfig, browser mappings in the importing or target package, and custom alias fields. Package imports beginning with `#` also go through Oxc.
- A partial scan clears the tables and their directory associations so a changed manifest or a newly installed package can take effect.

## Related

- [design.md](./design.md) — principles, OS-specific caveats, and verification matrix
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md) — deferred cache teardown lifecycle
