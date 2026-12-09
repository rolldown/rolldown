# Source Phase Imports — Implementation

> The rationale and principles behind this live in [design.md](./design.md).

## Summary

A source phase import is an import record with the `ImportRecordMeta::SourcePhase` flag. The module loader decides what the record imports: an external, or nothing (any other module). The linker binds a static source import of an external apart from its evaluation imports. The ESM renderer prints `import source`. The finalizer rewrites `import.source()`.

## Data flow

1. **Scan** (`crates/rolldown/src/ast_scanner/`)
   - `scan_import_decl` (`mod.rs`) sets `SourcePhase` when `ImportDeclaration.phase` is `Source`. The binding is a named import of `"default"`, so the linker sees it as one binding.
   - `visit_import_expression` (`impl_visit.rs`) sets `SourcePhase` for `import.source('mod')`.

2. **Resolve** (`crates/rolldown/src/module_loader/resolve_utils.rs`)
   - Resolution does not depend on the phase. `resolve_dependencies` dedupes resolve calls by `(specifier, kind, attributes)`, so in one module, a source import and an evaluation import of one specifier share one `resolveId` call when they have the same `kind`. The resolve hooks get no phase of the import, as in Rollup (principle 7 of [design.md](./design.md)).

3. **Check the importee** (`crates/rolldown/src/module_loader/source_phase.rs`, called from the `NormalModuleDone` loop in `module_loader.rs`)
   - An external: OK, but a static import in a non-ESM format is `SOURCE_PHASE_FORMAT_UNSUPPORTED` (error).
   - Any other module: `NON_EXTERNAL_SOURCE_PHASE_IMPORT`. It is an error for a static import and a warning for `import.source()`. The record keeps no module (`into_resolved(None)`), so the loader does not load the module.

4. **Link** (`crates/rolldown/src/stages/link_stage/bind_imports_and_exports.rs`)
   - For an ESM external, a source import goes to `external_import_source_merger`, not to `external_import_binding_merger`. So `import source x from 'ext'` and `import x from 'ext'` get two facade symbols. The facade takes the local name with the smallest `(exec_order, name)`.
   - A re-exported source import (`import source x from 'ext'; export { x }`) is not merged. It keeps its own symbol, as a re-exported named import does.
   - Tree shaking: a source record of an external gives the importer the effects of the external, as an evaluation import does. `handle_include_module` marks a source import binding as used when tree shaking is off, or when the importee is an external with side effects, so `render_named_imports` (`esm.rs`) keeps `import source x from 'ext'`. oxc `remove_unused_import_specifiers` removes an unused source import unless `invalid_import_side_effects` is set, so `render_chunks.rs` sets this flag for the minification of each chunk that imports an external in the source phase (`has_external_source_import`, in `dce-only` and `minify: true`). Then the minifier keeps every import of that chunk as written.

5. **Render** (`crates/rolldown/src/ecmascript/format/esm.rs`)
   - `render_named_imports` prints one `import source <alias> from "<path>"` for each source alias, with the `with` clause of the external module (`ExternalModule::attributes`), as the other imports of that external. A bare `import "ext"` is printed only when the chunk also imports the external in the evaluation phase (`has_evaluation_phase_import`).
   - `collect_external_import` (`compute_cross_chunk_links.rs`) skips source records, so a source import does not keep an external for its side effects.

6. **Finalize `import.source()`** (`crates/rolldown/src/module_finalizers/source_phase.rs`)
   - No record (a computed specifier): stays as written. It is never lowered to `require()`. A legacy `assert` key in the options becomes `with` (`rename_import_options_assert_key`).
   - An external: stays, with the rendered import path. `rewrite_external_import_options` gives the options the final attributes of the external, as for `import()`.
   - No module (step 3): `Promise.reject(new SyntaxError("\"<request>\" has no source representation"))`. `fixed_names_in_module_body` (`renamer.rs`) reserves `SyntaxError` for a module with such a record, so a local binding cannot capture the constructor.

## Diagnostics

`NON_EXTERNAL_SOURCE_PHASE_IMPORT` and `SOURCE_PHASE_FORMAT_UNSUPPORTED` have the codes of Rollup. Both use `SourcePhaseImport` in `crates/rolldown_error/src/build_diagnostic/events/source_phase_import.rs`. The `EventKind` names end with `Error`, so the `checks` generator does not make them options. Unlike Rollup, the logs have an `id`.

## Tests

- `crates/rolldown/tests/rolldown/topics/source_phase_imports/`: externals and JavaScript modules. The `_test.mjs` files run on Node.js with native source phase support (the CI version in `.node-version`).
- `packages/rolldown/tests/fixtures/topics/source-phase-imports/external-attributes-from-hook`: attributes that `resolveId` gives an external.
- `packages/rollup-tests`: the 5 Rollup source phase tests are in the ignore lists, each with its reason.

## Related

- [design.md](./design.md) — the principles and trade-offs behind this
