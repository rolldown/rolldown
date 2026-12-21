# Plugin Asset Module

## Summary

Asset modules (`ModuleType::Asset`) are handled by a built-in Rust plugin (`rolldown_plugin_asset_module`) instead of hardcoded logic in the core. The plugin uses existing plugin APIs (`load`, `renderChunk`, `emitFile`) following the same pattern as `CopyModulePlugin`.

**`load` hook (Post order):** Reads the file as binary, emits it via `ctx.emit_file_async()`, associates the module with the emitted file, and returns `module.exports = "__ROLLDOWN_ASSET__#<ref_id>"` as `ModuleType::Js`. The parser auto-detects `module.exports` as CJS.

**`renderChunk` hook (Pre order):** Scans for `__ROLLDOWN_ASSET__#` placeholders using `memchr::memmem`, resolves each ref_id to an asset filename via `ctx.get_file_name()`, and replaces placeholders with relative paths.

**`new URL()`:** handled in core, not by this plugin. See [`new URL()`](#new-url).

## `has_lazy_export` and CJS Interop

### Background

The old built-in `ModuleType::Asset` was in the `has_lazy_export` list. `has_lazy_export` is a linker-stage mechanism that **defers the wrapping decision** until the linker knows how the module is consumed:

- Module source is a raw expression with no `export`/`module.exports`
- `determine_module_exports_kind` keeps it as `ExportsKind::None` when `import`'d (guarded by `!has_lazy_export()`)
- `require()` can still set it to `ExportsKind::CommonJs`
- `generate_lazy_export` then wraps accordingly:
  - Only `import`'d → `export default expr` (ESM, zero interop overhead)
  - Only `require()`'d → `module.exports = expr` (CJS, returns string directly)
  - Both → CJS wins; ESM consumers pay `__toESM` interop

This is optimal for both CJS and ESM consumers. Plugins cannot replicate this — the plugin must commit to an export style at load time, before the linker knows how the module will be consumed.

### Options Considered

**Option 1: `export default "..."` (ESM) — Rejected**

- ESM imports: optimal, zero wrapping overhead
- `new URL()` only: works (valid ESM syntax when inlined as dead code)
- CJS `require()`: **runtime behavior change** — returns `{ __esModule: true, default: "..." }` instead of the string directly, because `__toCommonJS` wraps the ESM namespace
- Rejected: CJS correctness is important and this breaks `require()` consumers

**Option 2: `module.exports = "..."` (CJS) — Chosen**

- CJS `require()`: correct, `__commonJSMin` returns `module.exports` directly (the string)
- ESM imports: works via `__toESM` interop, adds small wrapping overhead
- The load hook's `side_effects: false` allows unused imports to be tree-shaken.
- Chosen: CJS correctness preserved, ESM works with minor overhead

**Option 3: `has_lazy_export` via plugin API (future)**

- Would need a new plugin architecture feature — e.g. `LoadOutput::LazyDefaultExportExpr`, a special return type in the Rust load hook that lets the plugin return a raw expression without committing to `export default` or `module.exports`
- The linker would then defer the wrapping decision as before via `generate_lazy_export`
- This would restore optimal zero-overhead ESM imports while keeping CJS correct
- Future consideration to close the remaining ESM overhead gap

### Decision

**Use `module.exports = "..."` (Option 2).** This preserves CJS `require()` correctness — the returned value is the string directly, matching the old built-in behavior. ESM `import` works correctly via `__toESM` interop with a small overhead.

The remaining ESM overhead gap (compared to the old `has_lazy_export` approach) can be addressed in the future through Option 3 — a `LoadOutput::LazyDefaultExportExpr` plugin API that defers the wrapping decision to the linker.

## Snapshot Differences from Old Built-in Approach

1. **Hash values** — `FileEmitter` hashing vs old `HashPlaceholderGenerator` pipeline
2. **Chunk-relative paths (bug fix)** — `compute_relative_path()` computes paths relative to the chunk, not the output root. The old code used `preliminary.as_str()` directly (output-root-relative), which was wrong when chunks are in subdirectories (e.g. `entries/entry.js` → `png/image.png` was `"png/image.png"` instead of `"../png/image.png"`). New behavior matches esbuild.
3. **ESM-only imports** — for modules that only `import` an asset (never `require()`), the old `has_lazy_export` inlined directly (`var x = "path"`). The plugin approach uses `__toESM(require_asset())` since `module.exports` makes the module CJS. Functionally identical, small code size overhead.

## `new URL()`

`new URL('./file', import.meta.url)` is rewritten to the URL of a copy of the file.

**Rollup:** No core support. The community plugin `@web/rollup-plugin-import-meta-assets` finds `new URL()` in `transform`, reads the file, emits it with `this.emitFile()` and rewrites the URL to `import.meta.ROLLUP_FILE_URL_<ref>`. Vite's `assetImportMetaUrl` plugin works the same way and watches the file with `addWatchFile`.

**Rolldown:** The scanner finds `new URL()` during the initial parse, so no extra parse is needed, and adds an `ImportKind::NewUrl` record that resolves like an import. After the module task resolves the records, it reads each target file, emits it through the `FileEmitter` (`emit_new_url_asset` in `crates/rolldown/src/utils/load_source.rs`) and keeps the reference id in `NewUrlReference::file_ref`. The finalizer rewrites the URL from that reference. An external or ignored target has no file, so its `new URL()` is left as written. Any other target must be a file. A relative id is read from the working directory of the process, as a module is. A target with no file, such as a virtual module, fails the build with `UNLOADABLE_DEPENDENCY`, because its `load` hook does not run.

### The target is not a module

The module loader starts no task for a `new URL()` record. As with Rollup and Vite, the target's `load`, `transform` and `moduleParsed` hooks do not run for the URL, and a JS file is copied as it is. Issue #7258 discusses bundling such a file instead.

A module would make the content depend on which record reaches the file first, because one id is one module. A `new URL()` used to load its target as an asset. If it reached the file first, an `import` of the same file got the asset's placeholder code. If an `import` or an entry reached it first, the `new URL()` was left unrewritten. Entries resolve while other modules load, so the order was not even fixed (`topics/new_url/entry_target` was flaky, #12072). `topics/new_url/imported_target` covers both orders.

The importer adds the file as a transform dependency, so a change to the file rebuilds the importer, which emits the file again. A file that is also imported as an asset module is emitted once, because the `FileEmitter` dedupes assets with the same content.

## Related

- `crates/rolldown_plugin_asset_module/` — plugin implementation
- `crates/rolldown_plugin_copy_module/` — similar plugin pattern for `ModuleType::Copy`
