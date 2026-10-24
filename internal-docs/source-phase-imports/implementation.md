# Source Phase Imports — Implementation

> The rationale and principles behind this live in [design.md](./design.md).

## Summary

A source phase import is an import record with the `ImportRecordMeta::SourcePhase` flag. The module loader decides what the record imports: an external, a derived source module of a `.wasm` file, or nothing (a JavaScript module, which has no source). The linker binds a static source import of an external apart from its evaluation imports. The ESM renderer prints `import source`. The finalizer rewrites `import.source()`. The builtin plugin `builtin:source-phase-wasm` loads the derived source modules.

## Data flow

1. **Scan** (`crates/rolldown/src/ast_scanner/`)
   - `scan_import_decl` (`mod.rs`) sets `SourcePhase` when `ImportDeclaration.phase` is `Source`. The binding is a named import of `"default"`, so the linker sees it as one binding.
   - `visit_import_expression` (`impl_visit.rs`) sets `SourcePhase` for `import.source('mod')`. `init_source_phase_dynamic_import_usage_info` (`dynamic_import.rs`) records that the import reads `default` only, or nothing when the result is unused and tree shaking is on.

2. **Resolve** (`crates/rolldown/src/module_loader/resolve_utils.rs`)
   - Resolution does not depend on the phase. `resolve_dependencies` dedupes resolve calls by `(specifier, kind, attributes)`, so a source import and an evaluation import of one specifier share one `resolveId` call. The resolve hooks get no phase of the import, as in Rollup (principle 7 of [design.md](./design.md)).
   - The hooks get the phase of the importer: `HookResolveIdArgs::importer_source_phase` is `importer.id.is_source_phase()`, and `importer_raw_id` has no marker. `this.resolve` and the callable builtin plugins get both from the importer string with `split_module_id`.

3. **Derive the source module** (`crates/rolldown/src/module_loader/module_task.rs`)
   - After `resolve_dependencies`, a source record that resolves to a non-external raw id whose `clean_url` ends with `.wasm` (`source_phase::has_bundled_source`) gets the id `ModuleId::new_source_phase(id, attributes)`: `<raw id>?rolldown-source`, or `<raw id>&rolldown-source` when the raw id has a query. With `experimental.importAttributes`, the attributes come after the marker (`<raw id>?rolldown-source&attributes=...`). `ModuleId::raw_id()` strips the marker and the attributes, and `ModuleId::is_source_phase()` gives the phase. See [module-id](../module-id/implementation.md).
   - The rewrite runs before `imported_ids` is filled, so `ModuleInfo` lists the derived id.
   - The persistent scan cache saves the resolves of `resolve_dependencies`, which come before this rewrite, so a saved id never has the marker. A module that reuses a saved result runs the rewrite again.

4. **Check the importee** (`crates/rolldown/src/module_loader/source_phase.rs`, called from the `NormalModuleDone` loop in `module_loader.rs`)
   - An external: OK, but a static import in a non-ESM format is `SOURCE_PHASE_FORMAT_UNSUPPORTED` (error). Externals are checked first, so an external id with the marker gets this check too.
   - A derived source module (`is_source_phase()`): OK. The raw id must be a `.wasm` file. A marker in a specifier is a normal query: `import source x from './a.js?rolldown-source'` resolves to the normal id `a.js?rolldown-source`, which is not a `.wasm` file, so it gets no source module (the fixture `js_module_source_marker`). For `./a.wasm?rolldown-source`, the derived id is `a.wasm?rolldown-source&rolldown-source`, and the plugin reads `a.wasm` (the fixture `written_marker`).
   - Any other module: `NON_EXTERNAL_SOURCE_PHASE_IMPORT`. It is an error for a static import and a warning for `import.source()`. The record keeps no module (`into_resolved(None)`), so the loader does not load the JavaScript module.

5. **Load the source module** (`crates/rolldown_plugin_source_phase_wasm/src/lib.rs`)
   - `load` (`order: 'post'`) handles the modules with `HookLoadArgs::source_phase`, and reads the file from `HookLoadArgs::raw_id`. `this.load({ id: { rawId, sourcePhase: true } })` sends the phase as `BindingPluginContextLoadOptions.sourcePhase`, and `NativePluginContextImpl::load` applies `ModuleId::new_source_phase` after `finalize_attributes`. Hooks get the phase from `ModuleId::is_source_phase()`: `source_phase` in `HookLoadArgs` and `HookTransformArgs`, and `sourcePhase` in JS. The binding sends the load extra args and the transform `rawId` for a source module also when it has no attributes. A load result for a source module without a module type is JavaScript: `load_source` skips the guess from the extension of the raw id, because the code comes from a plugin and is not the file (the Node fixture `plugin-load-module-types`). It emits the `.wasm` file with `emit_asset`, so `output.assetFileNames` applies. It calls `associate_module_with_file_ref` and `add_watch_file`, and it returns JavaScript with `moduleSideEffects: false`. The code depends on `experimental.wasmSourcePhase` (`WasmSourcePhase` in `crates/rolldown_common/src/inner_bundler_options/types/wasm_source_phase.rs`):
     - `preserve`: `import source wasm from "__ROLLDOWN_SOURCE_PHASE_WASM__#<ref>"; export { wasm as default };`
     - `default-import`: `import wasm from "__ROLLDOWN_SOURCE_PHASE_WASM__#<ref>"; export default wasm;`
     - `fetch`: `export default await WebAssembly.compileStreaming(fetch(import.meta.ROLLDOWN_FILE_URL_<ref>));`
     - `fs`: `export default new WebAssembly.Module(readFileSync(new URL(import.meta.ROLLDOWN_FILE_URL_<ref>)));`
   - `WasmSourcePhase::check_output` rejects a strategy that cannot work in the output: `preserve`, `default-import` and `fetch` need the `esm` format. `fs` needs `import.meta.url`, so it needs `esm`, or `cjs` with `platform: 'node'` (`OutputFormat::can_polyfill_import_meta_url`, the rule of the finalizer's `import.meta.url` polyfill). `load` returns the error as `UnsupportedWasmSourcePhase`. The module task finds that type under the `CausedPlugin` context and reports `SOURCE_PHASE_FORMAT_UNSUPPORTED` with the message and the span of the user's import. Other plugin errors become `UNLOADABLE_DEPENDENCY` as before.
   - The check is in `load` and not in `check_source_phase_importee`: a user plugin that loads the derived id runs before the builtin hook, and it can support any format (the Node fixture `plugin-load-iife`).
   - `resolve_id` (`order: 'pre'`) marks the placeholder ids as external. `render_chunk` (`order: 'pre'`) replaces them with the path of the asset, relative to the chunk (`rewrite_emitted_asset_references`).
   - The plugin registers `ResolveId` and `RenderChunk` only for `preserve` and `default-import`.
   - `resolve_id` and `load` have `cache: true`. The persistent cache records the emitted asset and `associate_module_with_file_ref`, and replays them on a reuse, as for `builtin:asset-module`. The `load` code depends on `experimental.wasmSourcePhase`, which is in the options hash (`cache_hash.rs`). The module key hashes the whole id, so the derived module and the `.wasm` file have different saved results.
   - `apply_inner_plugins` adds the plugin before `AssetModulePlugin`: with `moduleTypes: { '.wasm': 'asset' }`, both `post` load hooks match, and hooks with the same order run in registration order.

6. **Link** (`crates/rolldown/src/stages/link_stage/bind_imports_and_exports.rs`)
   - For an ESM external, a source import goes to `external_import_source_merger`, not to `external_import_binding_merger`. So `import source x from 'ext'` and `import x from 'ext'` get two facade symbols. The facade takes the local name with the smallest `(exec_order, name)`.
   - A re-exported source import (`import source x from 'ext'; export { x }`) is not merged. It keeps its own symbol, as a re-exported named import does.
   - A source import of a derived source module is a normal import of `default`.
   - Tree shaking: `determine_side_effects` skips the source records of bundled modules, so the effects of a derived module are not effects of the importer. A source record of an external is not skipped, so the importer gets the effects of the external, as for an evaluation import. `LinkingMetadata::dependencies` leaves out the source imports of bundled modules when tree shaking is on, so `has_side_effectful_dependency` (with `inlineConst`) and `include_side_effectful_dependencies` do not keep a source module that nobody reads. With `treeshake: false`, the edge stays, so `include_side_effectful_dependencies` includes the derived module. `handle_include_module` marks a source import binding as used when tree shaking is off, or when the importee is an external with side effects, so `render_named_imports` (`esm.rs`) keeps `import source x from 'ext'`. oxc `remove_unused_import_specifiers` removes an unused source import unless `invalid_import_side_effects` is set, so `render_chunks.rs` sets this flag for the minification of each chunk that imports an external in the source phase (`has_external_source_import`, in `dce-only` and `minify: true`). Then the minifier keeps every import of that chunk as written. When code reads the source, `patch_module_dependencies` adds the derived module as the owner of the `default` symbol, so it is included and runs first. With tree shaking, a user `load` hook that gives the derived module side effects does not change this. Four places ignore the side effects of the importee of a source record: `reference_needed_symbols` (the import statement of a wrapped CommonJS or ESM source module), `is_dynamic_entry_alive` (an unused `import.source()`), the CommonJS bailout in `include_statements.rs`, and `create_exports_for_ecma_modules` (a CommonJS source module has dynamic exports, which would keep an unused `import.source()`). A call that drops the result of `import.source()` is dead whatever else happens (`is_dropped_source_phase_call` in `dynamic_entries.rs`: tree shaking on and `TopLevelPureDynamicImport`). The rule reads the call's own usage, not `dynamic_import_exports_usage_map`: that map merges the usage of all importers before statement inclusion, so a removed export that reads the same source would keep the call. The side effects of the importee and a cycle through it do not keep the call either. Without the cycle rule, a `load` hook that makes the source module import its importer back kept the loader (code splitting on) or panicked in `code_splitting.rs` (code splitting off). Such a call never keeps a dynamic entry (`is_dynamic_entry_alive`). After inclusion, `include_statements` marks each such call of a bundled module `DeadDynamicImport`, so the call renders an empty namespace. This one pass over all import records also covers a call whose importee stays for another reason: other calls keep the entry, or the importee is a user-defined or emitted entry, which `include_dynamic_entries` does not visit. `reference_needed_symbols` relies on the flag: it adds no reference and no `__toESM` for such a call, so such a call without the flag stays live, and with a CommonJS source module it fails with `ReferenceError: __toESM is not defined`. With `codeSplitting: false`, `reference_needed_symbols` makes an `import()` statement reference the wrapper and the namespace of the importee, because the call becomes `(init_x(), x_exports)`. For a dropped source call it references nothing, so the source module is not included. Without this rule, an inlined `preserve` loader stays with its static `import source` of the asset, and the asset compiles before the importer runs.

7. **Render** (`crates/rolldown/src/ecmascript/format/esm.rs`)
   - `render_named_imports` prints one `import source <alias> from "<path>"` for each source alias, with the `with` clause of the external module (`ExternalModule::attributes`), as the other imports of that external. A bare `import "ext"` is printed only when the chunk also imports the external in the evaluation phase (`has_evaluation_phase_import`).
   - `collect_external_import` (`compute_cross_chunk_links.rs`) skips source records, so a source import does not keep an external for its side effects.

8. **Finalize `import.source()`** (`crates/rolldown/src/module_finalizers/source_phase.rs`)
   - No record (a computed specifier): stays as written. It is never lowered to `require()`. A legacy `assert` key in the options becomes `with` (`rename_import_options_assert_key`).
   - An external: stays, with the rendered import path. `rewrite_external_import_options` gives the options the final attributes of the external, as for `import()`.
   - No module (step 4): `Promise.reject(new SyntaxError("\"<request>\" has no source representation"))`. `fixed_names_in_module_body` (`renamer.rs`) reserves `SyntaxError` for a module with such a record, so a local binding cannot capture the constructor.
   - A derived source module: an evaluation `import()` of it, inlined or not, followed by `.then((m) => m.default)`.

## Diagnostics

`NON_EXTERNAL_SOURCE_PHASE_IMPORT` and `SOURCE_PHASE_FORMAT_UNSUPPORTED` have the codes of Rollup. Both use `SourcePhaseImport` in `crates/rolldown_error/src/build_diagnostic/events/source_phase_import.rs`. The `EventKind` names end with `Error`, so the `checks` generator does not make them options. Unlike Rollup, the logs have an `id`. `SOURCE_PHASE_FORMAT_UNSUPPORTED` also reports a `.wasm` strategy that cannot work in the output format (step 5).

## Tests

- `crates/rolldown/tests/rolldown/topics/source_phase_imports/`: externals, JavaScript modules, and each `.wasm` strategy. The `_test.mjs` files run on Node.js with native source phase support (the CI version in `.node-version`) for `preserve`, `fs` and the externals. `fetch` and `default-import` are snapshot only: Node.js cannot `fetch` a `file:` URL, and its default import of a `.wasm` file is not the module.
- test262 (`crates/rolldown/tests/integration/test262.rs`):
  - `test262_source_phase_imports` runs the tests with the `source-phase-imports` feature in `language/expressions/dynamic-import`, `language/expressions/assignmenttargettype` and `staging`. `built-ins/AbstractModuleSource` is not included: it tests the engine.
  - `test262_module_code` has 4 source phase tests.
  - The runner resolves `<module source>` to an empty `.wasm` file (`resolve.alias`), defines `$262.AbstractModuleSource` as `Object.getPrototypeOf(WebAssembly.Module)`, writes the emitted assets, and copies the `_FIXTURE` files of a test next to the output for computed specifiers.
- `packages/rolldown/tests/fixtures/topics/source-phase-imports/`: `wasm-source-phase-option` (the option through the JS API), `plugin-load-iife` (a user `load` hook for the derived id in the `iife` format) and `external-attributes-from-hook` (attributes that `resolveId` gives an external).
- `packages/rollup-tests`: the 5 Rollup source phase tests are in the ignore lists, each with its reason.

## Related

- [design.md](./design.md) — the principles and trade-offs behind this
- [module-id](../module-id/implementation.md) — `ModuleId::new_source_phase`
- [plugin-asset-module](../plugin-asset-module/implementation.md) — the asset emission that the plugin reuses
