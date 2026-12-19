# determine_module_exports_kind

## Summary

`determine_module_exports_kind` runs early in `LinkStage` and decides two things that gate everything downstream: each module's final `ExportsKind` (with two carefully-noted exceptions, see §"Invariants") and which modules need a `WrapKind::Esm` / `WrapKind::Cjs` wrapper at finalization. It is the place where the bundler stops _observing_ what the source said and starts _deciding_ how each module will be emitted. Wrap decisions use the _syntax_ of the `(importer, importee, ImportKind)` triple and, when CommonJS hoisting is enabled, the import sites recorded by the scanner. They are settled before symbol-binding and tree-shaking — both of which need to know whether an importee is wrapped CJS or raw ESM to compute re-export visibility correctly.

Source: `crates/rolldown/src/stages/link_stage/determine_module_exports_kind.rs`.

Related code:

- `crates/rolldown/src/stages/link_stage/generate_lazy_export.rs` — one of the two stages allowed to revise `exports_kind` after this pass (see §"Invariants").
- `crates/rolldown/src/stages/link_stage/wrapping.rs` — consumes the `WrapKind` decisions made here.
- `crates/rolldown/src/stages/link_stage/commonjs_hoisting.rs` — computes the CommonJS hoisting candidates before this pass, and changes the `exports_kind` of each unwrapped candidate after `wrap_modules` (see §"Invariants" and [commonjs-hoisting/implementation.md](../../commonjs-hoisting/implementation.md)).
- `LinkingMetadata::set_wrap_kind` — the writer used for wrap state.

## Pipeline placement

The relevant prefix of `LinkStage::link()` (in `mod.rs`) runs roughly:

```
sort_modules
mark_tla_before_tree_shaking    (with import defer)
compute_commonjs_hoisting_candidates
determine_module_exports_kind   <- this file
determine_safely_merge_cjs_ns
wrap_modules
hoist_commonjs_modules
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

- `module.exports_kind` for some normal modules (in-place via `addr_of!` cast — see §"The unsafe block").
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
| `DynamicImport` (no split) | `Esm`                   | Mark `WrapKind::Esm` unless the [static walk](../module-execution-order/implementation.md#inline-dynamic-imports) guarantees early evaluation. An eager target only needs a namespace.                                           |
| `DynamicImport` (no split) | `CommonJs`              | Mark `WrapKind::Cjs`.                                                                                                                                                                                                            |
| `DynamicImport` (no split) | `None`                  | Mark `WrapKind::Cjs` and promote to `CommonJs`, except default-only JSON modules (`with { type: 'json' }`), which get `WrapKind::Esm` so `__toESM` does not expose top-level keys and the JSON payload stays lazily initialized. |
| `AtImport` / `UrlImport`   | —                       | `unreachable!` — see §"Why CSS import kinds are `unreachable!`".                                                                                                                                                                 |
| `NewUrl` / `HotAccept`     | —                       | No-op (asset reference / HMR metadata, not a module-shape signal).                                                                                                                                                               |

The `Require` and no-split `DynamicImport` rows run in a pre-pass, before the walk over importers handles the `Import` rows. So a module with `ExportsKind::None` that is loaded both by `Import` and by `Require` (or no-split `DynamicImport`) becomes `CommonJs`, as in esbuild, and the `Import` arm then sees `CommonJs` and does nothing. Without the pre-pass, the result would depend on which importer the walk visits first. The walk follows module-table order, which follows load completion and differs between builds.

After processing all import records, the importer is itself wrapped as CJS when:

- `importer.exports_kind == CommonJs`, **and**
- it is _not_ an entry, **or** the output format is `Esm`, **or** the output is `Iife`/`Umd` and the importer touches `module`/`exports`.

The "is entry + Esm output" branch is what allows `module.exports = ...` to keep working in a CJS-emit-as-ESM scenario; the `Iife`/`Umd` branch prevents leaking `module`/`exports` into the IIFE wrapper's outer scope.

This rule skips a CommonJS hoisting candidate (`commonjs_hoisting_candidates`), and so does the rule in `wrap_modules` that wraps a CommonJS importee of an unwrapped module. These are the only two rules that read the candidates. The `Require` and `DynamicImport` arms above, and `wrap_module_recursively`, still wrap a candidate. See [commonjs-hoisting/design.md](../../commonjs-hoisting/design.md), principle 1.

The top-level `this` of a CommonJS module creates an implicit reference to `exports`. The same rule applies to `this` in arrow functions and blocks. The scanner first decides the kind of the module. Then it sets `ExportsRef` when it records the `this`. The `this` can also read exports, for example `this.foo`. For how CommonJS tree shaking counts these reads, see [commonjs-require-tracking/implementation.md](../../commonjs-require-tracking/implementation.md#a-top-level-this-of-a-commonjs-module).

`ModuleOrExports` includes this reference. The linker uses `ModuleOrExports` to add a CommonJS wrapper to IIFE and UMD entries. The finalizer prints the `this` as the third parameter of the wrapper. The renamer gives this parameter its name (`EcmaView::cjs_this_ref`), and the runtime passes the initial exports object of the module to it. See [renaming/design.md](../../renaming/design.md), principles 6 and 7.

The scanner gives `ExportsKind::Esm` to a module with `export` or a top-level `await`, even when the module also uses `module` or `exports`. CommonJS has no top-level `await`, and a CommonJS wrapper would not wait for it. If such a module assigns to `module.exports` or `exports.x`, the scanner warns with `COMMONJS_VARIABLE_IN_ESM`.

A module without module syntax gets `ExportsKind::None` from the scanner, which maps its top-level `this` to `ThisExprReplaceKind::Context`. When the pre-pass promotes such a module to `CommonJs`, `promote_to_commonjs` switches those entries to `ThisExprReplaceKind::Exports`, sets `ExportsRef` and creates `cjs_this_ref`, as the scanner does for a module with CommonJS syntax. Node runs the module as CommonJS, so its top-level `this` is `module.exports` (#11269).

> **Why "lazy export" is excluded from the `Import` + `None` arm:**
> Lazy-export modules are deferred ESM facades; promoting them here would short-circuit the dedicated lazy-export pass that runs later (`generate_lazy_export`), which performs additional restructuring that a naive `None → Esm` promotion would skip.

## Invariants (the contract for downstream stages)

After this pass completes:

1. **Non-lazy modules have their final `exports_kind`.** Every `Module::Normal` whose meta does **not** have `has_lazy_export()` has been classified — a residual `ExportsKind::None` means "no `import` or `require` touched it": a side-effect-only script, or a module that only `import()` reads while code splitting is on. The second kind still gets a namespace statement, because the `import()` reads its namespace.
2. **A hoisted CommonJS module is an exception to (1).** `hoist_commonjs_modules` runs after `wrap_modules` and changes the `exports_kind` of each hoisted module from `CommonJs` to `Esm`. Between this pass and `hoist_commonjs_modules`, `CommonJs` does not mean that the module keeps its wrapper. `determine_safely_merge_cjs_ns` runs in that interval, so `hoist_commonjs_modules` removes each hoisted module from `safely_merge_cjs_ns_map`.
3. **Lazy-export modules are intentionally not finalized here.** `generate_lazy_export` runs later and may flip a lazy module's `exports_kind` to `Esm` (`generate_lazy_export.rs:88`, `:287`) and even revise its `wrap_kind` to `WrapKind::None` for the JSON-lazy path (`:296`). Don't widen invariant (1) without auditing that pass.
4. **For every non-lazy `(importer, importee)` pair where wrapping is required, `metas[importee.idx].wrap_kind` is set.** `wrap_modules` may transitively propagate wrappers from there, but it will never _introduce_ a wrap that this pass missed.

Anything that breaks (1) or (4) is a bug _here_, not in the consumer.

## The `addr_of!(*importee).cast_mut()` trick

The body of the loop holds a shared borrow of `self.module_table.modules` (via the iterator) while wanting to write `importee.exports_kind`. Because `importee` is one element of the same `Vec` we're iterating, asking the borrow checker for `&mut` here is futile; the cast through a raw pointer is the local escape hatch.

Safety argument (also annotated in-source):

- `importer` and `importee` are _different_ modules in every well-formed case (an import always resolves to a different module).
- In the self-import edge case (`importee == importer`), the only field written is `exports_kind`, which is independent of every field read in the surrounding match arms. The aliasing is therefore benign.
- No re-entrant traversal observes the half-written state; mutation happens after the read of `importee.exports_kind` and the write does not change the iterator.

This is _load-bearing unsafe_. The cleaner alternative is a two-pass form:

1. Walk modules, collect a `Vec<(ModuleIdx, ExportsKind)>` of intended promotions.
2. Apply each via `module_table.modules[idx].as_normal_mut()`.
3. Re-walk to set `wrap_kind` (or fold step 3 into step 1's collection).

That refactor was previously merged and then reverted (#9237) after a hard-to-reproduce regression. Until that regression has a minimal repro, the unsafe form stays. If you change this loop, preserve the property that **only `exports_kind` is mutated**, and only on a `&NormalModule` that is otherwise unaliased for the duration of the write.

## Why CSS import kinds are `unreachable!`

Import records only come from the AST scanner, and the scanner never creates `ImportKind::AtImport` / `UrlImport`. Those kinds only reach the resolver through `this.resolve(.., { kind })`. Therefore they cannot appear in a module's `import_records`, and the panic is a guard against a misclassification upstream. `NewUrl` and `HotAccept` _do_ appear on JS modules but carry no exports/wrap implication, so they're explicit no-ops.

## Editing checklist

Things that are easy to break and worth re-checking when changing this file:

- **Required modules are handled before the walk.** The pre-pass sets the wrap kind for each `Require` and each no-split `DynamicImport` that needs an initializer, and promotes the ones with `ExportsKind::None`. Moving this back into the walk makes the `Import` + `None` result depend on visit order again.
- **The CJS-importer wrap rule** (after the per-record loop). The conjunction of conditions encodes three different output-format contracts; flattening it into a `match self.options.format` rewrite has tripped more than one reviewer. Add a regression test rather than refactoring blindly.
- **Don't widen the unsafe block.** Anything that needs mutable access to other fields of `NormalModule` should go through a separate pass.
- **Don't promote lazy-export modules here.** Leave `has_lazy_export()` modules to `generate_lazy_export`; promoting them prematurely will break the JSON-lazy and ESM-default code paths in that file.

## Unresolved Questions

- The `addr_of!` cast is a known wart. The two-pass refactor that removes it has been tried twice; both attempts hit a regression that wouldn't reproduce reliably (#9237). Worth one more attempt with a fuzzer-driven test corpus before accepting the unsafe block as permanent.

## Related

- [module-execution-order](../module-execution-order/implementation.md)
