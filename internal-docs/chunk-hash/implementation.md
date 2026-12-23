# Chunk Hash

## Summary

Each emitted chunk's file name can contain a `[hash]` token that callers expect to be a **content-addressable** identifier: same content (across builds, machines, configurations) → same hash → same file name. This enables HTTP caching, immutable deploys, and CDN cache pinning.

The mechanism has to satisfy three invariants at once:

1. **Stability across builds.** Adding or removing an unrelated chunk must not change the hash of any chunk whose own bytes are unchanged.
2. **Sensitivity to real content.** Any change to a chunk's bytes — or to a chunk it transitively depends on — must change its hash.
3. **Uniqueness within a build.** Two distinct chunks that would resolve to the same file name must end up with different hashes.

These three pull in opposite directions, and the design described here is essentially the same as Rollup's. The non-obvious bits are: how to satisfy #1 when chunk contents quote each other by name, and how to resolve the rare conflict between #2 and #3.

## The Pipeline

Hash computation lives in `crates/rolldown/src/utils/chunk/finalize_chunks.rs::finalize_assets`. By the time it runs, every chunk has already been rendered into a string, and every chunk has been assigned a **preliminary filename** like `entries/main-!~{001}~.js` — the `!~{001}~` is a hash placeholder, see below.

```
[evaluate addons → renderChunk hooks → renderBundle hooks → minification → augmentChunkHash → insert post addons]
  ↓ chunk.content (string) + chunk.preliminary_filename (with placeholder)
[finalize_assets]
  ├─ prepare sourcemaps with preliminary chunk names
  ├─ Phase 1 (parallel):  per-chunk standalone content hash
  ├─ Phase 2 (parallel):  per-chunk final hash from standalone hashes and repeated references
  ├─ Phase 3 (sequential): deconflict file names by rehashing on collision
  ├─ replace placeholders in content + filename with final hashes
  └─ resolve sourcemap chunk names, hash their final content, then emit them
```

Each chunk starts with a source type derived from `output.format`. `renderChunk` results and `renderBundle` edits can override it. Later render hooks and `augmentChunkHash` see the latest explicit value, and the minifier uses it to interpret the code. Chunk metadata and filenames are derived from the original render.

Addon callbacks receive the original chunk metadata during chunk assembly. Resolving `postBanner` and `postFooter` with the other addons lets asynchronous addon calls overlap across chunks. Their strings are inserted after minification.

## Hash Placeholders

A hash placeholder is a fixed-shape string `!~{<index>}~` injected by `HashPlaceholderGenerator` (`crates/rolldown_utils/src/hash_placeholder.rs`) whenever rolldown needs to emit a reference to a chunk before the chunk's final hash is known. It appears in two places:

- **Inside `preliminary_filename`.** A template like `entries/[name]-[hash].js` becomes `entries/main-!~{001}~.js` once the placeholder is allocated.
- **Inside chunk content.** Anywhere an emitter writes a cross-chunk import path — `import_path_for(importee_chunk)` in `crates/rolldown_common/src/chunk/mod.rs` — the importee's `absolute_preliminary_filename` (which contains its own placeholder) is concatenated into the emitted code:
  ```js
  import { x } from './chunk-shared-!~{002}~.js';
  ```

Placeholder **shape is stable** (same length, same `!~{` / `}~` delimiters, ASCII-only). Placeholder **index is not** — it depends on the order chunks are rendered, which depends on the chunk graph, which changes when entries are added/removed.

The index is replaced with the real hash at the very end of `finalize_assets`, after all final hashes have been computed.

## Phase 1: Standalone Content Hash

```rust
let mut hasher = Xxh3::default();
visit_with_placeholders_defaulted(
  content,
  &HASH_PLACEHOLDER_LEFT_FINDER,
  |placeholder| ins_chunk_idx_by_placeholder.contains_key(placeholder),
  |bytes| hasher.update(bytes),
);
let standalone = to_url_safe_base64(hasher.digest128().to_le_bytes());
```

`visit_with_placeholders_defaulted` (in `rolldown_utils::hash_placeholder`) walks `content` and feeds bytes through `hasher.update` in order. Each `!~{xxx}~` that rolldown itself generated (the predicate looks it up in `ins_chunk_idx_by_placeholder`) is normalized to `!~{000...}~` (same shape, all-zero index) before being fed in; literals in user source code that just happen to match the placeholder shape are hashed verbatim so changes to their bytes still flow into the hash. This matches Rollup's `replacePlaceholdersWithDefaultAndGetContainedPlaceholders`, which performs the same `placeholders.has(placeholder)` check.

This is invariant #1 (stability): the chunk's own hash now depends only on its real bytes and the _shape_ of its cross-chunk references, not the transient index values.

**Streaming, not materializing.** Chunks can be megabytes. Materializing a normalized `String` per chunk would allocate roughly the bundle size's worth of throwaway buffers per build. `visit_with_placeholders_defaulted` is a visitor over `&[u8]` slices; the hasher consumes them directly. Rollup's equivalent (`replacePlaceholdersWithDefaultAndGetContainedPlaceholders`) materializes the string before hashing — rolldown deliberately doesn't.

**augmentChunkHash.** If the user's plugin supplied a hash augmentation, it gets appended to the standalone hash string and the whole thing is re-hashed (`xxhash_base64_url(hash.as_bytes())`). This matches Rollup.

**Sourcemap comments.** `hash_sourcemap_comment` includes the comment emitted after the rendered code. External map filenames are normalized before URL encoding, using the same URL construction as emission. Inline maps contribute their prepared JSON before Base64 encoding. Normalizing after encoding would miss placeholders and make the hash depend on unrelated chunks' indices. Hidden maps contribute nothing unless debug IDs add a comment.

For an external map filename containing `[hash]`, the comment's hash input uses a hash of the prepared map with chunk placeholders normalized. The emitted map's hash still uses its final JSON, including the final chunk name. This breaks the circular dependency (chunk hash → map's `file` → map hash → chunk comment) while making changes to referenced map content invalidate the chunk and its importers. Map content does not affect the chunk hash when the comment uses a fixed map filename.

## Phase 2: Final Hash

```rust
let mut hasher = Xxh3::default();
standalone_content_hashes[chunk_idx].hash(&mut hasher);
let repeated_references = visit_transitive_dependencies(chunk_idx, &direct_dependencies, |dep_idx| {
  standalone_content_hashes[dep_idx].hash(&mut hasher);
});
if let Some(digest) = repeated_references {
  hasher.update(&digest.to_le_bytes());
}
let final_hash = encode_hash_with_base(&hasher.digest128().to_le_bytes(), hash_base);
```

Each chunk's direct dependencies follow the order of known placeholders in its rendered code, including repeated occurrences. Sourcemap placeholders are excluded from this list. The depth-first walk starts with the root numbered 0 and assigns successive numbers in first-visit order, hashing each dependency's standalone hash on its first visit. These numbers depend only on the walk from the current root. Hashing every transitive dep's _standalone_ hash means:

- If chunk `B` changes, every chunk transitively depending on `B` gets a new final hash — invariant #2.
- If only an unrelated chunk's index shifts, no transitively reached chunk sees a different input — invariant #1 still holds.

On a repeat visit, the walk records the referrer's number, the zero-based position of that occurrence among its direct references, and the target's number. The record distinguishes references that otherwise have identical normalized placeholders. Each field is a little-endian `u32` so native and WASI builds hash the same bytes. A separate hasher consumes the records in fixed-sized batches, limiting the bytes retained between walks on each thread. The final hash includes that digest only when the walk records a repeat.

The chunk's `preliminary_filename` is **deliberately not mixed into this hash**. An earlier design did (`#1141`) to guarantee uniqueness within a build, but the placeholder index inside the preliminary filename is exactly the unstable input we want to keep out. Uniqueness is enforced separately in Phase 3.

## Phase 3: Deconflict File Names

After Phase 2, two chunks with byte-identical content, identical transitive deps, and identical repeated references produce the same final hash. If their preliminary filename templates also resolve to the same string (e.g. both `entry-!~{XXX}~.js` with no `[name]` token), they would collide on disk.

`deconflict_filenames` walks chunks in deterministic order, resolves each candidate file name, and on collision **rehashes the colliding chunk** (`Xxh3(prev_hash_string)`) and tries again. Comparison is case-insensitive (HFS+/NTFS).

```rust
for chunk in chunks_in_order {
  loop {
    let candidate = resolve_filename(chunk.preliminary_filename, chunk_hash);
    if taken.insert(candidate.to_lowercase()) { break; }
    chunk_hash = rehash(chunk_hash);  // hash-of-hash
  }
}
```

This is the only sequential pass in the pipeline. It mirrors Rollup's `generateFinalHashes` (in `src/utils/renderChunks.ts`) almost line-for-line, including the case-insensitive collision set.

A regression test for this exact case lives in Rollup as `test/chunking-form/samples/hashing/deconflict-hashes`: two byte-identical entries + `entryFileNames: 'entry-[hash].js'` → two distinct file names.

In practice the collision case is rare because `experimental.attachDebugInfo` (defaulting to `Simple`) injects a `// <module.debug_id>` marker into rendered chunks, which differentiates content based on module path. Users who disable debug info via `experimental.attachDebugInfo: 'none'` are the ones who can trigger the collision and rely on this loop.

The marker of a file in a `node_modules` outside the cwd starts from the last `node_modules` (`ResolvedId::output_debug_id`). A package manager can install packages in a store outside the project, like the global virtual store of pnpm, and the path from the cwd to that store differs between machines and checkouts, so the full path would give the same code a different hash on each of them. A `node_modules` in a parent directory of the cwd, like the root of a monorepo, keeps the full path: that path is the same on every machine, and it still tells two installed versions apart. Diagnostics keep the full path (`ResolvedId::debug_id`).

## Sourcemap File Hashes

`render_chunks` composes render hook maps in hook order before minification. When the renderer has no map for a chunk, the first hook map supplies its original sources. Hook maps are collected when output sourcemaps are enabled.

`output.sourcemapFileNames` has its own `[hash]` placeholder. It is resolved after chunk hashes because the final sourcemap contains the final chunk file name in its `file` field.

The sourcemap sequence is:

1. Prepare each sourcemap using preliminary chunk names: set `file`, apply `sourcemapExcludeSources`, `sourcemapIgnoreList`, and `sourcemapPathTransform`, and make source paths relative to the chunk directory.
2. Resolve chunk hashes and final chunk file names, then update the map's `file` and substitute chunk placeholders in source paths.
3. If the sourcemap file-name pattern contains `[hash]`, hash the prepared map's serialized JSON.
4. Resolve the sourcemap file name, then add debug IDs and emit the inline comment or separate asset.

Static path and ignore-list options let each chunk prepare its map on Rayon. When a path transform or ignore list uses a callback, the caller passes the futures to `try_join_all` in chunk order. After hashes are resolved, each worker serializes its chunk's map and updates that chunk's comment. The collector appends the resulting map assets in the original chunk order.

Preparation and emission are separate so user callbacks run only once while every content-changing map option contributes to `[hash]`. Debug IDs are deliberately added after the sourcemap hash, matching Rollup. The path passed to sourcemap callbacks is the default `<preliminary-chunk-file>.map` path (possibly containing hash placeholders), which avoids circular dependencies through either a chunk hash or a custom sourcemap hash. A callback that incorporates this path into a source path has its chunk placeholders resolved before emission.

Null source slots retain their indices through preparation and placeholder substitution. Path transforms and ignore-list callbacks receive only named sources; their results are mapped back to the original source indices.

## Chunk Import Map

`experimental.chunkImportMap` gives a chunk a **stable name**. It is the preliminary file name with the hash placeholder filled by a hash of the chunk's identity (facade module id or chunk name), not its content. `builtin:chunk-import-map` (`crates/rolldown_plugin_chunk_import_map`) computes the stable names in its `renderBundle` hook, which is pinned last, and writes them over the placeholders of mapped chunks in every chunk's code. After that a reference to a mapped chunk is plain bytes, so it is not a hash dependency and a content change in the mapped chunk does not rename its importers. The emitted import map points each stable name at the final file name.

The identity leaves out the place where a package is installed (`StableModuleId::without_install_path`). pnpm puts the versions of a package and of its peers there, so a stable name with that path would change on every upgrade. Several installed versions of a package then have the same identity, so all but the first one fall back to the full id.

The import map iterates the actual chunks, including chunks that share an explicit file name. It replaces placeholders in place with aliases of the same length, which preserves sourcemap positions without cloning the chunk code. The JavaScript binding uses the same chunk as the `renderChunk` graph for each filename key.

The plugin instance can outlive the build. `renderBundle` stores the stable names in the output's plugin context so `generateBundle` reads the map for the current output.

`chunkImportMap.include` limits the mapped chunks by chunk name. A chunk outside the map keeps its placeholder, so it stays a normal hash dependency.

Vite lists the files a dynamic import loads by writing their preliminary file names into the importer during `renderBundle`. This hook runs after every chunk finishes `renderChunk`, so the plugin can inspect every chunk's code. The import map and hash calculation then process those placeholders like the ones in import statements. A file name written in `generateBundle` is not covered by the hash. `include` makes this visible, because a mapped chunk on the import path cuts the chain of hash dependencies.

### Stable Export Names

An importer also holds the names of the exports it imports. `minifyInternalExports` normally hands out `t`, `n`, `r`, ... in order, so one export more or less can rename the others, which changes their importers. With `chunkImportMap` (`ExperimentalOptions::uses_stable_export_names`), `assign_stable_export_names` (`compute_cross_chunk_links.rs`) hashes the export itself:

- The key is the module id without the install path, plus the public name of the export. The local name behind `export { local as api }` is not part of it. An export with several public names uses the first one in string order. Wrappers (`init_x`, `require_x`) and namespace objects have no public name and use their symbol name.
- The hash picks one of about 221,000 names of up to three characters. When the name is taken, only that export hashes again, into a larger set of names. The length does not depend on the number of exports, because a chunk that crosses a limit would rename all of them.
- The exports are named in the order of their keys. With the execution order, a reordered import could swap the names of two exports that hash to the same one.

Chunks outside `include` get these names too. They gain nothing from them, but `include` matches the final chunk name, which does not exist yet when the exports are named.

## Why Not Hash the Preliminary Filename Directly

Tempting alternative: mix the preliminary filename into the final hash _after normalizing its placeholder_ — this would satisfy uniqueness for chunks with different chunk names without any rehash loop.

It almost works, but fails the `deconflict-hashes` case: when two chunks have the **same chunk name** and the template is `[hash].js` (no `[name]`), their normalized preliminary filenames are byte-identical (`!~{000}~.js`), and the hash collides anyway. The rehash loop is the proper fix because it acts on the resolved file name, not on the template.

## debug_id

`ecma_meta.debug_id` (used to emit `//# debugId=...` in source maps for Sentry/etc.) is set to the same `u128` digest produced in Phase 2. This means debug IDs share the hash's stability properties — same content → same debug ID across builds, useful for sourcemap correlation. Collision-rehashed chunks naturally get a distinct debug ID too.

## Known Limitations

**Phase 3 rehashes are not propagated back into importers.** Phase 2 accumulates each transitive dep's _standalone_ hash (pre-deconflict) into an importer's final hash. If Phase 3 rehashes a dep `B` to avoid a file-name collision, an importer `A` of `B` will end up emitting `B`'s post-rehash file name in its import specifier — but `A`'s own final hash was computed against `B`'s pre-rehash standalone hash, so `A`'s `[hash]` does not reflect the change. Same input + same config produces the same deconflict ordering and therefore the same emitted bytes (deterministic within a config), but two builds that differ only in something which shifts `InsChunkIdx` ordering of byte-identical chunks (e.g. user reorders entries in `input`) can produce different emitted bytes for `A` while keeping `A`'s `[hash]` unchanged. Rollup's `generateFinalHashes` exhibits the same behavior (its `contentToHash` accumulates the pre-deconflict `contentHash`, not the deconflicted final hash), so fixing this would require diverging from the reference implementation and processing chunks in topological order with importers depending on importees' post-deconflict hashes. Triggering it requires byte-identical chunks importable by something (rare) with a `[hash]`-only template (also rare).

## Files

- `crates/rolldown/src/utils/chunk/finalize_chunks.rs` — `finalize_assets`, `deconflict_filenames`, `resolve_filename`, `rehash`
- `crates/rolldown_utils/src/hash_placeholder.rs` — `HashPlaceholderGenerator`, `find_hash_placeholders`, `visit_with_placeholders_defaulted`, `replace_placeholder_with_hash`
- `crates/rolldown_common/src/chunk/types/preliminary_filename.rs` — `PreliminaryFilename` (string + owned placeholder list)
- `crates/rolldown_utils/src/xxhash.rs` — `encode_hash_with_base`, `xxhash_base64_url`

## Related

- Rollup reference implementation: [`src/utils/renderChunks.ts`](https://github.com/rollup/rollup/blob/master/src/utils/renderChunks.ts) (`transformChunksAndGenerateContentHashes`, `generateFinalHashes`)
- Issue [#9339](https://github.com/rolldown/rolldown/issues/9339) — the bug that motivated normalizing placeholders out of the standalone content hash
