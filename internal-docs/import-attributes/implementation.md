# Import Attributes — Implementation

> The rationale and principles behind this live in [design.md](./design.md).

## Summary

Attributes are parsed per import record, travel through resolution as `ResolvedId.attributes`, and are folded into the `ModuleId` at a single point (`ResolvedId::finalize_attributes`) when `experimental.importAttributes` is on, and for externals in both modes. From then on the composed id is the identity everywhere, while `ModuleId::raw_id()` gives back the file the module is read from.

## Representation

- `ImportAttributes` (`crates/rolldown_common/src/types/import_attributes.rs`) — `Option<Arc<[(CompactStr, CompactStr)]>>`, empty allocates nothing. Entries are kept sorted in the order JS enumerates the object Rollup stringifies (array-index keys numerically first, then the rest by UTF-16 code units), so equal attributes compare, hash and compose the same whatever order they were written in. The derived `Eq` / `Hash` rely on this. `get` is a linear scan, which is fine for the one or two entries an import has.
  - `compose_module_id` — exact `JSON.stringify` + `encodeURIComponent`.
  - `parse_module_id` — last `?attributes=` / `&attributes=`, accepted only if composing again yields the same id (Rollup's `getRawIdAndAttributes`).
  - `from_with_clause` — the attributes of a static clause, read the same way for the legacy `assert` keyword.
  - `to_with_clause` — `with { type: "json" }` for rendering externals.
  - `module_type` — the built-in module type of `attributes.type`. `load_source`, `builtin:asset-module` and `builtin:copy-module` all use it, so a `type` attribute beats `moduleTypes` everywhere.
- `ModuleId` (`crates/rolldown_common/src/types/module_id.rs`) — `{ inner, kind, raw_len, source_phase }`. `raw_len` is the byte length of the raw id, or `NO_SUFFIX`. Built only by `ModuleId::with_attributes`; `ModuleId::new` never parses, so a composed string passed to `new` is an opaque id. The source phase follows the same model: only `ModuleId::new_source_phase` sets it, see [source-phase-imports](../source-phase-imports/implementation.md). `as_path`, `representative_name`, `relative_path` and `StableModuleId` use `raw_id()`, so path logic ignores the suffix.
- `split_module_id` (`module_id.rs`) splits an id string from JS into the raw id, the attributes and the phase.
- TS helpers `stringifyModuleId` / `parseModuleId` (`packages/rolldown/src/utils/module-id.ts`) are copies of Rollup's and are exported from `rolldown/utils` only. The RFC places them in `@rolldown/pluginutils`, which lives outside this repo.

## Data flow

1. **Scan** (`crates/rolldown/src/ast_scanner/`) — static imports, `export * from`, `export {} from` set `ImportRecord.attributes` via `add_with_clause`. `import(x, { with: {...} })` reads a literal object with string values (`import_attributes_from_import_options`). The last `with` option takes precedence over any `assert` option. When there is no `with`, the scanner reads the last `assert` option. Within the selected object, repeated string attributes keep their last value. Falling back to `assert` warns `DEPRECATED_IMPORT_ASSERTION` (behind `checks.deprecatedImportAssertion`). This lets authors supply both options for backward compatibility without a deprecation warning. With the option on, ignored `import()` options warn `INVALID_IMPORT_ATTRIBUTE` (behind `checks.invalidImportAttribute`), like Rollup does for the same cases. This covers a nonliteral options argument, a nonliteral value for the selected option, and entries without a static key and string value. An object literal with neither option produces no `INVALID_IMPORT_ATTRIBUTE` warning. The deprecation warning also applies to `import()` with a computed specifier, which has no import record.
2. **Resolve** (`crates/rolldown_plugin/src/utils/resolve_id_with_plugins.rs`) — `resolveId` gets `attributes`, `importerRawId`, `importerAttributes`. The plugin's `attributes` win over the requested ones. Without the option, `resolve_id_check_external` passes `{}` as both attribute sets to the hooks and puts the requested attributes back on the result, so hooks neither see nor change them. The built-in resolver resolves `importer_raw_id`, so relative imports from a module with attributes resolve next to the file.
3. **Finalize** (`resolve_id_check_external.rs`) — every return path calls `finalize_attributes(enabled)`. With the option on, or for an external, the id becomes `ModuleId::with_attributes(id.without_attributes(), attrs)`, so a source phase marker stays before the attributes. Otherwise the attributes are dropped and the id stays raw. External checks run on the raw id. Entries (`utils/load_entry_module.rs`) and `this.load` go through the same call.
4. **Dedup** (`crates/rolldown/src/module_loader/resolve_utils.rs`) — dependencies are deduplicated by `(specifier, kind, attributes)`, so the same specifier with different attributes resolves twice.
5. **Load / transform** (`utils/load_source.rs`, `plugin_driver/build_hooks.rs`) — hooks get `id` (composed), `rawId` and `attributes`. The file is read from `raw_id`. `ImportAttributes::module_type` applies when the load hook gave no module type and before the extension guess. The oxc transformer gets the stable id without attributes, so `_jsxFileName` and similar names stay plain. `treeshake.moduleSideEffects` and `package.json#sideEffects` are matched against `raw_id`, as in Rollup.
6. **Externals** (`module_loader/external_module_task.rs`, `ecmascript/format/esm.rs`) — `ExternalModule.attributes` are the final attributes. The output path, `output.paths` and `output.globals` use `raw_id`. Every import / re-export of that external renders `importee.attributes.to_with_clause(..)` (the `import * as` that `ScopeHoistingFinalizer` emits for a namespace re-export gets the same clause, and its CJS `require()` uses `raw_id`), and `import()` of it gets `{ with: ... }` options from them (`ScopeHoistingFinalizer::rewrite_external_import_options`). Options the attributes were not read from are only replaced when there is something to render. With or without the option, `import()` of an external gets the path of a static import, and stays an `import()` while it has options, since `require()` cannot carry them. An `assert` clause is rendered as `with`. In `import()` options, including for computed specifiers, all static `assert` keys are renamed to `with` when there is no static `with` key, preserving property order and accessor pairs (`rename_import_options_assert_key`). In a non-ESM format, the finalizer (`remove_unused_top_level_stmt` in `module_finalizers/mod.rs`) warns `DROPPED_IMPORT_ATTRIBUTE` (behind `checks.droppedImportAttribute`) for every static import or re-export with a `with` clause whose external has attributes, unless they are exactly `{ type: 'json' }`. It also checks statements that are not kept, because an `export *` from an external is not kept but its `require()` is still rendered. The warning underlines the clause, so attributes that only a `resolveId` hook set do not warn.

`ImportAttributes::from_entries` omits `__proto__` so module IDs match the attributes JS hooks receive. `stringifyModuleId` applies the same rule when it builds IDs in JS. Computed keys such as `["__proto__"]` are outside the supported syntax for dynamic import attributes. The scanner and `builtin:vite-dynamic-import-vars` report them through `checks.invalidImportAttribute`.

## Plugin context

- `builtin:vite-dynamic-import-vars` rewrites variable dynamic imports into `import.meta.glob` calls. It forwards the selected `with` or `assert` object to the glob plugin and reports deprecation and invalid-attribute warnings using spans from the original import. The glob plugin omits invalid entries and forwards valid attributes to resolution.
- `this.resolve(source, importer, { attributes })` — `importer` may be a composed id (parsed back for `importerRawId` / `importerAttributes`) or `{ rawId, attributes }`; the result is `{ id: rawId, attributes, ... }`.
- `this.load({ id })` — `id` may be composed or `{ rawId, attributes }`, and is the only source of the attributes, as in Rollup 5. A `this.resolve` result passed as is loads the module without attributes, so a plugin has to pass `{ rawId: resolved.id, attributes: resolved.attributes }`. The Rust side (`NativePluginContext::load`) finalizes a `ResolvedId` the same way resolution does and waits for that id. The JS side builds the same id with `PluginContextData.toModuleId`.
- `resolveDynamicImport` gets the same `attributes`, `importerRawId` and `importerAttributes` as `resolveId`, and the `attributes` it returns apply the same way.
- JS-side module options (`meta`, `moduleSideEffects`, …) are keyed by the module id when the option is on (`PluginContextData.toModuleId`). Without it, hooks see no attributes, so options are keyed by the raw id, and `moduleOptionKey` strips the attributes from the composed id of an external before a lookup. The variants of one external then share their options.
- A plugin that stores state under the id it returns from `resolveId` must look it up by `rawId` in `load` / `transform`: `id` has the attributes appended. `rolldown_plugin_data_url` does this; checks that only look at the extension or a `?query` (e.g. `vite_json`, `vite_transform` via `clean_url`) keep working.

## Binding

`BindingImportAttributes` is `IndexMap<String, String>` (a JS `Record<string, string>`), converted at the boundary in `crates/rolldown_binding/src/options/plugin/types/binding_import_attributes.rs`. Hooks run for every module, so a module without attributes must not pay for them. The binding leaves out empty attributes and a `rawId` equal to the id, and `bindingify-build-hooks.ts` fills in `{}` / the id. The load hook gets a third `BindingHookLoadExtraArgs { rawId, attributes, sourcePhase }` argument only for a module with attributes or a source phase module. Builtin plugins called from JS (`binding_callable_builtin_plugin.rs`) split a composed id with `split_module_id`. Their `resolveId` still gets `{}` as `attributes`, because `BindingHookJsResolveIdOptions` has no field for them yet.

## Invariants

- With the option off, only externals keep `ResolvedId.attributes` after finalization, and only externals and source phase modules have `raw_len != NO_SUFFIX`.
- `ModuleId` equality and hashing are on the composed string; `raw_len` and `source_phase` are set by the constructor and never part of identity.
- Composition happens only in `ResolvedId::finalize_attributes`; anything producing a module id from a resolution must go through it.

## Tests

- Rust: `crates/rolldown/tests/rolldown/topics/import_attributes/` (`module_identity`, `builtin_type`, `builtin_type_vs_module_types`, `external`, `external_globals`, `external_reexport`, `external_dropped_in_non_esm`, `dynamic_import`, `data_url`, `invalid_import_attribute`), `function/external/assert_clause_is_treated_as_with`, `function/external/import_attributes_kept_without_option`, plus unit tests in `import_attributes.rs`.
- Node: `packages/rolldown/tests/fixtures/topics/import-attributes/` (hook args, `resolveId` override for static and dynamic imports, `resolveDynamicImport`, `output.paths` of externals, `this.resolve` / `this.load`, option disabled) and `packages/rolldown/tests/utils/module-id.test.ts`.
- Rollup: the Rollup 5 versions of Rollup's attribute tests are ported to `packages/rolldown/tests/fixtures/topics/import-attributes/rollup-5/` until the `rollup` submodule moves to Rollup 5. The Rollup 4 originals are listed in `packages/rollup-tests/src/ignored-tests.js` (ported) and `ignored-by-unsupported-features.md` (the rest, grouped by the missing feature).

## Related

- [design.md](./design.md) — the principles and trade-offs behind this
- [module-id](../module-id/implementation.md) — `ModuleId` kinds and path identity
