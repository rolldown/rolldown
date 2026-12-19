# JSON modules

## Parsing and JavaScript strings

`rolldown_common::parse_json_to_ecma_ast` normally parses with `serde_json::Value` and constructs the AST directly. This path does not run the JavaScript parser.

JSON strings can contain escaped lone UTF-16 surrogates, which a Rust `String` cannot represent. When the normal parser fails, a validation copy replaces surrogate escapes with same-length Unicode scalar escapes, then passes through the same `serde_json::Value` parser. This preserves JSON grammar and parser limits, including the nesting limit. Escaped backslashes are skipped and invalid escapes remain invalid. The copy is used only for validation; OXC reads the original source into its `JSStr` representation. If the copy fails validation, the original JSON diagnostic is kept. JavaScript-only syntax never reaches OXC.

Before semantic analysis, the fallback normalizes object properties to JSON semantics:

- Duplicate decoded keys keep the first insertion position and the last value.
- A decoded `__proto__` key is computed, preserving its own data property instead of setting the object's prototype. This also covers escaped spellings and duplicate keys.
- Node spans use the synthetic `SPAN`, matching the directly constructed JSON AST.

The core JSON lazy-export pass handles the resulting expression as usual. Keys containing lone surrogates remain on the default export, since such keys cannot be ECMAScript export names.

### Spec JSON modules (`with { type: 'json' }`) vs. legacy `.json` imports

Per the TC39 JSON modules specification, a `ModuleType::Json` module imported with `{ type: 'json' }` (`NormalModule::is_default_only_json_module`, active under `experimental.importAttributes`) exposes only a `default` export — no named exports for top-level keys. Bare `.json` imports without `{ type: 'json' }` keep legacy named exports.

To preserve tree-shaking of `import data from './x.json' with { type: 'json' }; data.foo` without leaking named exports:

- `json_object_expr_to_esm` still splits top-level object properties into internal `var` bindings for default-only JSON modules, but skips emitting `export { ... }`, does not add keys to `module.named_exports`, and instead stores the key-to-symbol map in `LinkingMetadata::json_property_symbols`.
- `resolve_member_expr_refs` resolves default-import property reads (`data.foo`) against `json_property_symbols` only when the canonical target is the JSON module's `default_export_ref` (not its namespace re-exported as `default` via `export * as default`), while named imports (`import { foo }`), namespace reads (`ns.foo`), `export *`, and `__exportAll` consult only `resolved_exports` (which contains only `"default"`). Property splitting is skipped when `preserveModules` is enabled or the JSON module is an entry (including dynamic entries), so private per-key bindings never become cross-chunk exports on a preserved or entry namespace.
- `LinkingMetadata::inlines_json_keys` stays enabled for unwrapped default-only JSON modules even when `namespace_included` is `true`, because `__exportAll` only references `default`, allowing unreferenced keys to fold back into the default object literal.
- When `codeSplitting` is disabled, `determine_module_exports_kind` marks a dynamically imported default-only JSON module as `WrapKind::Esm` (instead of promoting it to CommonJS, whose `__toESM` interop would copy top-level keys), and `generate_lazy_export` keeps that lazy ESM wrapper so the JSON payload allocates on the first `import()` call rather than at bundle startup.

The builtin Vite JSON plugin uses the same fallback for its ESM conversion. It emits named bindings only when `namedExports` is enabled and the module has no `type: 'json'` attribute and reuses each binding on the default object, keeping object identity intact. In stringify mode it validates the exceptional input and keeps its raw JSON text for the runtime `JSON.parse`, including when minification was requested.

## JSON loaded with `require()`

With `treeshake.commonjs.requireUsage`, the linker collects the top-level keys read by included calls to `require('./data.json')`. It waits for dynamic entries to join before pruning the object literal in the lazy `module.exports` assignment. This preserves allocation on first use, shared object identity, property order and the computed `["__proto__"]` data property. A read of a nested object keeps its entire value.

The object stays intact if a consumer can observe other keys. Examples include a static or dynamic import, an untracked call, a method call that uses the object as its receiver, and a missing key that could invoke an inherited getter. Entry exports, effectful expressions and non-object roots also stay intact. See [CommonJS require tracking](../commonjs-require-tracking/implementation.md).

## Files

- `crates/rolldown_common/src/ecmascript/json_to_program.rs` — parsing and AST construction
- `crates/rolldown/src/utils/parse_to_ecma_ast.rs` — JSON diagnostics at the module boundary
- `crates/rolldown/src/stages/link_stage/generate_lazy_export.rs` — default and named exports
- `crates/rolldown_plugin_utils/src/data_to_esm.rs` — Vite plugin ESM conversion
- `crates/rolldown_plugin_vite_json/src/lib.rs` — Vite plugin stringify mode

See [AST construction](../ast-construction/implementation.md) for synthetic node conventions.
