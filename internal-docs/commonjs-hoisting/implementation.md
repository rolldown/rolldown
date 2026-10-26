# CommonJS hoisting — Implementation

> The rationale and principles behind this live in [design.md](./design.md).

## Summary

The scanner runs the module-local half of the predicate and stores the result in `EcmaView::commonjs_hoist_info`. The link stage runs the graph half, skips the default wrapper for each candidate, and then makes each unwrapped candidate an ESM module. `LinkingMetadata::hoisted_commonjs` records the bindings for the finalizer, which prints `exports.<name>` as a binding. A hoisted module has no exports object and no namespace object.

## Options

| Layer       | Where                                                                                                             | What                                                                                                                                                                                         |
| ----------- | ----------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| TypeScript  | `packages/rolldown/src/options/input-options.ts`, `packages/rolldown/src/utils/validator.ts`                      | `experimental.onDemandWrapping?: boolean \| { commonjs?: boolean }`.                                                                                                                         |
| Binding     | `crates/rolldown_binding/src/options/binding_input_options/binding_experimental_options.rs`                       | `Either<bool, BindingOnDemandWrappingOptions>`.                                                                                                                                              |
| Common      | `crates/rolldown_common/src/inner_bundler_options/types/experimental_options.rs`                                  | `OnDemandWrappingOption::{Bool, Options}`. `is_on_demand_wrapping_enabled()` is true for `true` and for each object. `is_commonjs_hoisting_enabled()` is true only for `{ commonjs: true }`. |
| Test config | `crates/rolldown_testing_config/src/config_variant.rs`, `crates/rolldown_testing/_config.schema.json` (generated) | A `configVariants` entry can set `onDemandWrapping`.                                                                                                                                         |

`strictExecutionOrder` does not gate `is_commonjs_hoisting_enabled()`. Each consumer of `is_on_demand_wrapping_enabled()` in the generate stage runs only under `strictExecutionOrder`.

## Pipeline position

```
scan    AstScanner + CommonjsHoistAnalyzer      -> EcmaView::commonjs_hoist_info
link    sort_modules
        mark_tla_before_tree_shaking             (with import defer)
        compute_commonjs_hoisting_candidates    <- the graph half of the predicate
        determine_module_exports_kind           rule 1 skips a candidate
        determine_safely_merge_cjs_ns
        wrap_modules                            rule 2 skips a candidate; the overrides still win
        hoist_commonjs_modules                  <- an unwrapped candidate becomes an ESM module
        generate_lazy_export
        determine_side_effects
        bind_imports_and_exports                a default-import member read resolves to a binding
        create_exports_for_ecma_modules         no reference includes the namespace statement
        ...
generate order analysis                         admits a hoisted module with no change
finalize module_finalizers/commonjs_hoisting.rs
```

## Scanner: the module-local half

`crates/rolldown/src/ast_scanner/commonjs_hoist.rs` holds `CommonjsHoistAnalyzer`. `AstScanner::new` makes it only when the option is on and dev mode is off. Otherwise `commonjs_hoist` is `None`, and the option costs nothing.

The hooks are in `impl_visit.rs`:

- each global `exports`, `module` and `require` reference (`analyze_hoist_exports_ref`, `analyze_hoist_module_ref`, `analyze_hoist_require_ref`);
- each `module.exports.<name>`, which gets a facade symbol like `exports.<name>` (`add_module_exports_facade`). A wrapped module never reads these facades;
- each nested `this` that is not the `this` of a class (`on_function_this`). `is_nested_this_inside_class` is true in a class element, but not in a computed key, in a decorator, or in a function that is not a class method (`walk_function_with_own_this`). Those have the `this` of their own scope;
- the end of each top-level statement (`on_stmt_end`).

The analyzer accepts only these uses:

| Use                                       | Rule                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| ----------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `exports.<name>`, `module.exports.<name>` | The name is static and a valid identifier, and it is not `__esModule`, `default` or `__proto__`. No optional chain. A write of any form counts, and it records if its value can read `this`. `exports.v = require('./v').v` bails. A call, a tagged template or `delete` bails. A read is recorded. For a property of `Object.prototype` (`is_object_prototype_property`), each access other than a module-level `exports.<name> = <value>;` statement bails (design principle 7). |
| `require(...)`                            | A direct call only. `require.cache`, `require.resolve` and `require` as a value bail.                                                                                                                                                                                                                                                                                                                                                                                              |
| an export write and a function `this`     | Bail when one top-level statement has both (`on_stmt_end`).                                                                                                                                                                                                                                                                                                                                                                                                                        |

`finish_commonjs_hoist_analysis` then rejects a module that is not CommonJS, or that has any of these: `import` or `export` syntax, direct `eval`, top-level `this`, top-level `return`, the `__esModule` flag (`EsModuleFlag`), `module.exports = require(...)` (`IsCjsReexport`), or an HMR `acceptExports` call. `CommonjsHoistAnalyzer::finish` also rejects a module that reads a name that it never writes.

The result is `CommonjsHoistInfo`:

- `exports`: each name with the facades of its writes, in source order;
- `reads`: each top-level statement that reads `exports.<name>`, with the name;
- `may_read_this`: each name with a write whose value can read `this` when an importer calls it as `m.f()`.

**`this` in a method call.** `classify_export_value` sorts the value of each `exports.<name> = <value>` write:

- A function expression or an arrow function cannot read `this`. `on_stmt_end` bails when the statement of the write reads a function `this`, also in a class element, and an arrow function reads the `this` of the scope that makes it.
- A literal, a template literal, a regexp, an object, an array, a class expression, a unary, binary or update expression, and the globals `undefined`, `NaN` and `Infinity` cannot read `this`. A call of such a value throws, with or without hoisting.
- A local binding can read `this`, unless it has `SymbolRefFlags::NeverReadsThis`, it is a constant, or it is a class that nothing reassigns. The scanner sets `NeverReadsThis` after the statement of the declaration, so `finish` checks the binding at the end of the scan.
- Each other value, and each write that is not a plain `=` assignment, can read `this`.

The analysis of an importer gives the other half. `MemberExprRef::is_callee` (`is_callee_at`) tells that the recorded expression is the callee of a call or the tag of a tagged template. Parentheses and an optional chain around the callee keep the object as `this`. So `m.f()`, `m.f?.()`, `(m?.f)()`, ``m.f`x` `` and ``(ns?.f)`x` `` set it. `(0, m.f)()`, `new m.f()` and `m.f[k]()` do not set it.

**Constants.** `names_with_unsafe_constants()` returns each name with more than one write, and each name with a write that is not a module-level `exports.<name> = <value>;` statement. `AstScanner::scan` adds their facades to `bailout_inlined_cjs_exports_symbol_ids`, so the constant map drops them. The usage counter does not know if a write can be skipped.

## Link stage: the graph half

All of this is in `crates/rolldown/src/stages/link_stage/commonjs_hoisting.rs`.

**`compute_commonjs_hoisting_candidates`** starts from each module with `commonjs_hoist_info` that is not an entry. A hoisted module has no exports object and no namespace object, so the pass removes a candidate when an importer does one of these:

1. reaches it with an import record of a kind other than `ImportKind::Import` (`require()`, `import()` and the other kinds), with `import defer`, or with `export *`;
2. has a direct `eval`;
3. asks in a named import for a name that the module never writes (`default` is always available);
4. re-exports its default export or its namespace, or re-exports by name an export in `may_read_this`;
5. uses the default import or the namespace as a value. The scanner records such a use as a `SymbolOrMemberExprRef::Symbol`. A computed member (`m[key]`) or a namespace membership check (`key in ns`) also needs the object;
6. uses a member of the default import or the namespace that writes or deletes (`MemberExprRef::is_write`), or whose first property is not an export, for example `default`. A write below the member also rejects, for example `m.obj.x = 1`, which is conservative;
7. calls an export in `may_read_this` as a method: `is_callee` is set, and the expression has one property. In `m.obj.f()`, `this` is `m.obj`, which is the same value in both builds.

`LinkStage::commonjs_hoisting_candidates` holds the result.

**The wrapper rules.** Rule 1 in `determine_module_exports_kind` and rule 2 in the `else` branch of `wrap_modules` skip a candidate. The other rules do not read the candidates. A `require()` edge, `import()` with code splitting off, `wrap_module_recursively` from a wrapped importer, and the forced wrapper under strict execution order with manual groups can still wrap a candidate.

**`hoist_commonjs_modules`** skips each candidate whose `wrap_kind()` is not `WrapKind::None`. For each other candidate, it does these steps:

1. For each export, the facade of the first write becomes the binding. The pass links each other facade to it. Each statement that declares a facade also declares the binding.
2. When no statement of the module reads the export, the pass sets `ConstExportMeta::commonjs_export` to false. The constant is then an ESM constant: an inlined read needs no declaration.
3. Each statement that reads an export references the binding.
4. `named_exports` gets the bindings. `default` maps to `default_export_ref`, so `import m` resolves. No statement declares `default_export_ref`, because the candidate rules reject each use that needs it.
5. The module gets `ExportsKind::Esm` and `EcmaViewMeta::SafelyTreeshakeCommonjs`, so tree shaking can remove an export write that nothing reads. The pass sets `hoisted_commonjs` and removes the module from `safely_merge_cjs_ns_map`.

**`bind_imports_and_exports`.** `is_hoisted_commonjs_default` makes a static member read through the default import (`m.a`) resolve like a namespace member read, when the first property is an export and the expression is not a write. The candidate rules reject each other member, for example `m.default`. This follows the precedent of `is_json_import_ns`.

**`create_exports_for_ecma_modules`** has no hoisting branch. It makes the namespace statement of a hoisted module like the namespace statement of each ESM module, but no reference includes it. `generate_declaration_of_module_namespace_object` asserts this in debug builds.

## Generate stage: order analysis

A hoisted module is `ExportsKind::Esm` with `WrapKind::None`, so the code in `crates/rolldown/src/stages/generate_stage/order_analysis.rs` needs no change:

- `is_order_wrap_eligible` admits the module, so on-demand wrapping is no longer ESM-only;
- `eagerly_triggers_interop_module` does not mark an importer of the module, so one CommonJS leaf does not pull its importers into wrappers.

Under `strictExecutionOrder`, a hoisted module can get an `__esm` order wrapper. Its `var` declarations then move out of the closure, like those of an ESM module. Test: `strict_execution_order`.

## Finalizer

`crates/rolldown/src/module_finalizers/commonjs_hoisting.rs`:

- `try_rewrite_hoisted_commonjs_export_read` prints a read of `exports.<name>` or `module.exports.<name>` as the binding. It never inlines a constant here (see design principle 6).
- `try_rewrite_hoisted_commonjs_export_write` prints the assignment target as the binding. `visit_simple_assignment_target` calls it first.
- `generate_hoisted_commonjs_declarations` runs before the namespace declaration in `visit_program`. It changes the first top-level `exports.<name> = <value>;` of each export to `var <binding> = <value>;`. Then it returns `var a, b;` for each other included binding.

A `var` declaration moves to the top of the chunk scope. So a write in a branch or in a function needs no special case, and a second write is a reassignment.

The source of `mod.cjs` in the `own_exports` test, without its comment, and its output. The output of `main.js` is left out:

```js
'use strict';
exports.count = 0;
exports.increment = function (count) {
  exports.count += count;
  return exports.count;
};
module.exports.label = 'n';
exports.describe = () => module.exports.label + exports.count;
if (exports.count === 0) {
  exports.ready = true;
}
if (globalThis.NEVER) {
  exports.never = 1;
}
exports.init = () => {
  exports.late = 'late';
};
```

```js
// mod.cjs
var ready, never, late;
var count$1 = 0;
var increment = function (count) {
  count$1 += count;
  return count$1;
};
var label = 'n';
var describe = () => label + count$1;
if (count$1 === 0) ready = true;
if (globalThis.NEVER) never = 1;
var init = () => {
  late = 'late';
};
```

## Renaming

Each binding is a facade symbol. `root_binding_kind` in `crates/rolldown/src/utils/chunk/deconflict_chunk_symbols.rs` therefore gives it `RootBindingKind::Synthesized`, and invariant S of [renaming/design.md](../renaming/design.md) keeps it off each inner name of the chunk. That is why `count` becomes `count$1` above.

## Tests

All fixtures are in `crates/rolldown/tests/rolldown/function/commonjs_hoisting/`, with `experimental.onDemandWrapping.commonjs: true`. So the `extended-*` builds that the harness adds also hoist.

A config variant adds a build to each test run, so a fixture gets a variant only when the variant changes the output. The 13 corpus cases where the option changes the output have the variant `default` with `onDemandWrapping: false`. Their snapshots show the output with and without hoisting. In the other 31 corpus cases and in the 10 `rejected/` cases, the option does not change the output. The other fixtures test hoisting itself, and their assertions apply only to hoisted output, so they have no `default` variant.

`assertCorpusCase` writes `{ "type": "module" }` to `dist/package.json` before it runs a bundle. Without this file, node runs a bundle with no `import` or `export` as a CommonJS script in sloppy mode, and `this` in a plain call is then `globalThis`, not `undefined`.

- `corpus/{hoist,wrap,bail}/`: the 44 cases of [`IWANABETHATGUY-reproduction/cjs-concat-spec`](https://github.com/IWANABETHATGUY-reproduction/cjs-concat-spec), which cover each hoist, wrap and bail condition of webpack 5.109. The `_comment` of each `_config.json` gives the case name, the reason and the target verdict. Each `_test.mjs` calls `assertCorpusCase` from `crates/rolldown/tests/rolldown/_test_helpers/commonjs-hoisting.mjs` with these fields:
  - `wrappers`: the number of `__commonJSMin(` calls in the output, which is the verdict. A case with the `default` variant gives `{ hoisting, default }`;
  - `stdout` and `error`: what node prints for the source with no bundler;
  - `crossCheck`: the reason why the case does not run the bundle, for example a bundler-specific API;
  - `bug`: a known rolldown bug. The test fails when the bundle starts to print the expected output, so the fix also removes the field.
- `rejected/`: one case for each rejection rule of `compute_commonjs_hoisting_candidates`. `escaped_default` passes the default import to a function that writes it, and prints `Object.keys`, which shows the presence and the run order of the keys. `method_call` has one module for each way to call a function that reads `this`: `m.read()`, `(m?.read)()`, ``(ns?.read)`x` ``, a normal function in a class static block or in a class method, and a `this` in a decorator. Node cannot parse decorators, so the decorator case is a second entry: the test counts its wrapper but runs only `main.js`. `reexported_method` calls such a function through a barrel.
- `default_member_read`: `m.a`, `m.f()`, `m.g()` and `m.obj.x` read bindings, with no exports object. `g` is a function declaration that never reads `this`. A class method and an arrow function in a static block read the `this` of the class, and the module still hoists.
- `own_exports`: reads of the module's own exports, live bindings, conditional writes and late writes (divergence 5).
- `object_prototype_names`: names that the exports object inherits from `Object.prototype`. Each module has one access: a read through `exports`, a read through `module.exports`, `||=`, or a write in a branch. Each of these modules keeps the wrapper, and the bundle prints what node prints. `own_write.cjs` writes such names only in module-level statements, so it hoists.
- `output_formats`: `cjs` output, `preserveModules`, the two together, and minify, as config variants. The entry calls a binding through the default import and the namespace, and it exports a hoisted binding and a named re-export. `treeshake: false`, `codeSplitting: false` and `strictExecutionOrder` do not change the output of this fixture, so they have no variant. `strict_execution_order` covers `strictExecutionOrder`.
- `strict_execution_order`: two entries that import a side-effect module and a hoisted module in opposite order.
- `code_splitting`: two entries that share a hoisted module and write one of its exports.

To check the whole suite with hoisting on, change `is_commonjs_hoisting_enabled()` to return true for a short time, and run `cargo test -p rolldown --test integration`. Then restore the snapshots that the run changed. The 13 corpus cases with the `default` variant fail by design, because the change also hoists in that build. On 2026-10-24, 2207 fixtures passed, and no other fixture failed.

## Related

- [design.md](./design.md) — the principles and trade-offs behind this
- [../linking/determine-module-exports-kind/implementation.md](../linking/determine-module-exports-kind/implementation.md) — the wrapper rules that skip a candidate
- [../renaming/implementation.md](../renaming/implementation.md) — how the renamer names the bindings
