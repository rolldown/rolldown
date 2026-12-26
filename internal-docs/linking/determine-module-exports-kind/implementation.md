# determine_module_exports_kind

## Summary

`determine_module_exports_kind` runs early in `LinkStage` and decides two things that gate everything downstream: each module's final `ExportsKind` (with one carefully-noted exception, see §"Invariants") and which modules need a `WrapKind::Esm` / `WrapKind::Cjs` wrapper at finalization. It is the place where the bundler stops _observing_ what the source said and starts _deciding_ how each module will be emitted. Wrap decisions depend only on the _syntax_ of the `(importer, importee, ImportKind)` triple, not on usage, so they're settled before symbol-binding and tree-shaking — both of which need to know whether an importee is wrapped CJS or raw ESM to compute re-export visibility correctly.

Source: `crates/rolldown/src/stages/link_stage/determine_module_exports_kind.rs`.

Related code:

- `crates/rolldown/src/stages/link_stage/generate_lazy_export.rs` — the one stage allowed to revise `exports_kind` after this pass (see §"Invariants").
- `crates/rolldown/src/stages/link_stage/wrapping.rs` — consumes the `WrapKind` decisions made here.
- `LinkingMetadata::set_wrap_kind` — the writer used for wrap state.

## Pipeline placement

The relevant prefix of `LinkStage::link()` (in `mod.rs`) runs roughly:

```
sort_modules
determine_module_exports_kind   <- this file
determine_safely_merge_cjs_ns
wrap_modules
generate_lazy_export
determine_side_effects
bind_imports_and_exports
create_exports_for_ecma_modules
reference_needed_symbols
include_statements
compute_tla
```

Position is load-bearing: `wrap_modules` propagates wrap requirements transitively through the graph using the `WrapKind`s set here as roots, and `bind_imports_and_exports` reads the `exports_kind` set here to decide how to thread re-exports through CJS namespace bindings.

## State this pass touches

`determine_module_exports_kind` writes:

- `module.exports_kind` for some normal modules, through `as_normal_mut()`.
- `this_expr_replace_map`, `ast_usage` (`ExportsRef`) and `cjs_this_ref` of a module with a top-level `this` that it promotes from `None` to `CommonJs`.
- `self.metas[idx].wrap_kind` via `LinkingMetadata::set_wrap_kind`. **Not idempotent** — the last writer wins, so call order is part of the contract.

It does not touch tree-shaking flags or the chunk graph. The only symbol it creates is the facade `this` of such a promoted module.

## Promotion + wrap rules

For each `(importer, importee, rec.kind)`:

| `rec.kind`                 | `importee.exports_kind` | Effect                                                                                                                                                                                                                           |
| -------------------------- | ----------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Import`                   | `None` (non-lazy)       | Promote to `Esm`, unless a `Require` or no-split `DynamicImport` also loads it.                                                                                                                                                  |
| `Import`                   | `Esm` / `CommonJs`      | No-op. (CJS-imported-by-ESM is wrapping work handled in `wrap_modules`.)                                                                                                                                                         |
| `Require`                  | `Esm`                   | Mark importee `WrapKind::Esm` (to satisfy `require()` of an ESM module).                                                                                                                                                         |
| `Require`                  | `CommonJs`              | Mark importee `WrapKind::Cjs`.                                                                                                                                                                                                   |
| `Require`                  | `None`                  | Mark `WrapKind::Cjs` and promote `exports_kind` to `CommonJs`.                                                                                                                                                                   |
| `DynamicImport` (split)    | any                     | No-op. Code-splitting handles dynamic imports natively.                                                                                                                                                                          |
| `DynamicImport` (no split) | `Esm`                   | Mark `WrapKind::Esm`. `import()` lowers to `require + Promise.resolve(__toESM(...))`.                                                                                                                                            |
| `DynamicImport` (no split) | `CommonJs`              | Mark `WrapKind::Cjs`.                                                                                                                                                                                                            |
| `DynamicImport` (no split) | `None`                  | Mark `WrapKind::Cjs` and promote to `CommonJs`, except default-only JSON modules (`with { type: 'json' }`), which get `WrapKind::Esm` so `__toESM` does not expose top-level keys and the JSON payload stays lazily initialized. |
| `AtImport` / `UrlImport`   | —                       | `unreachable!` — see §"Why CSS import kinds are `unreachable!`".                                                                                                                                                                 |
| `NewUrl` / `HotAccept`     | —                       | No-op (asset reference / HMR metadata, not a module-shape signal).                                                                                                                                                               |

The `Require` and no-split `DynamicImport` rows run in a pre-pass, before the walk over importers handles the `Import` rows. So a module with `ExportsKind::None` that is loaded both by `Import` and by `Require` (or no-split `DynamicImport`) becomes `CommonJs`, as in esbuild, and the `Import` arm then sees `CommonJs` and does nothing. Without the pre-pass, the result would depend on which importer the walk visits first. The walk follows module-table order, which follows load completion and differs between builds.

After processing all import records, the importer is itself wrapped as CJS when:

- `importer.exports_kind == CommonJs`, **and**
- it is _not_ an entry, **or** the output format is `Esm`, **or** the output is `Iife`/`Umd` and the importer touches `module`/`exports`.

The "is entry + Esm output" branch is what allows `module.exports = ...` to keep working in a CJS-emit-as-ESM scenario; the `Iife`/`Umd` branch prevents leaking `module`/`exports` into the IIFE wrapper's outer scope.

The top-level `this` of a CommonJS module creates an implicit reference to `exports`. The same rule applies to `this` in arrow functions and blocks. The scanner first decides the kind of the module. Then it sets `ExportsRef` when it records the `this`.

`ModuleOrExports` includes this reference. The linker uses `ModuleOrExports` to add a CommonJS wrapper to IIFE and UMD entries. The finalizer prints the `this` as the third parameter of the wrapper. The renamer gives this parameter its name (`EcmaView::cjs_this_ref`), and the runtime passes the initial exports object of the module to it. See [renaming/design.md](../../renaming/design.md), principles 6 and 7.

The scanner gives `ExportsKind::Esm` to a module with `export` or a top-level `await`, even when the module also uses `module` or `exports`. CommonJS has no top-level `await`, and a CommonJS wrapper would not wait for it. If such a module assigns to `module.exports` or `exports.x`, the scanner warns with `COMMONJS_VARIABLE_IN_ESM`.

A module without module syntax gets `ExportsKind::None` from the scanner, which maps its top-level `this` to `ThisExprReplaceKind::Context`. When the pre-pass promotes such a module to `CommonJs`, `promote_to_commonjs` switches those entries to `ThisExprReplaceKind::Exports`, sets `ExportsRef` and creates `cjs_this_ref`, as the scanner does for a module with CommonJS syntax. Node runs the module as CommonJS, so its top-level `this` is `module.exports` (#11269).

> **Why "lazy export" is excluded from the `Import` + `None` arm:**
> Lazy-export modules are deferred ESM facades; promoting them here would short-circuit the dedicated lazy-export pass that runs later (`generate_lazy_export`), which performs additional restructuring that a naive `None → Esm` promotion would skip.

## Invariants (the contract for downstream stages)

After this pass completes:

1. **Non-lazy modules have their final `exports_kind`.** Every `Module::Normal` whose meta does **not** have `has_lazy_export()` has been classified — a residual `ExportsKind::None` means "no `import` or `require` touched it": a side-effect-only script, or a module that only `import()` reads while code splitting is on. The second kind still gets a namespace statement, because the `import()` reads its namespace.
2. **Lazy-export modules are intentionally not finalized here.** `generate_lazy_export` runs later and may flip a lazy module's `exports_kind` to `Esm` and even revise its `wrap_kind` to `WrapKind::None` for the JSON-lazy path (`unwrap_json_module`). Don't widen invariant (1) without auditing that pass.
3. **For every non-lazy `(importer, importee)` pair where wrapping is required, `metas[importee.idx].wrap_kind` is set.** `wrap_modules` may transitively propagate wrappers from there, but it will never _introduce_ a wrap that this pass missed.

Anything that breaks (1) or (3) is a bug _here_, not in the consumer.

## Why CSS import kinds are `unreachable!`

Import records only come from the AST scanner, and the scanner never creates `ImportKind::AtImport` / `UrlImport`. Those kinds only reach the resolver through `this.resolve(.., { kind })`. Therefore they cannot appear in a module's `import_records`, and the panic is a guard against a misclassification upstream. `NewUrl` and `HotAccept` _do_ appear on JS modules but carry no exports/wrap implication, so they're explicit no-ops.

## Editing checklist

Things that are easy to break and worth re-checking when changing this file:

- **Required modules are handled before the walk.** The pre-pass sets the wrap kind of every module that a `Require` or no-split `DynamicImport` loads, and promotes the ones with `ExportsKind::None`. Moving this back into the walk makes the `Import` + `None` result depend on visit order again.
- **The CJS-importer wrap rule** (after the per-record loop). The conjunction of conditions encodes three different output-format contracts; flattening it into a `match self.options.format` rewrite has tripped more than one reviewer. Add a regression test rather than refactoring blindly.
- **Don't promote lazy-export modules here.** Leave `has_lazy_export()` modules to `generate_lazy_export`; promoting them prematurely will break the JSON-lazy and ESM-default code paths in that file.

## Related

- [module-execution-order](../module-execution-order/implementation.md)
