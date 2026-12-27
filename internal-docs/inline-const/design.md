# Inline Const — Design & Principles

## Summary

`optimization.inlineConst` replaces reads of an exported binding with the binding's value when the exporting module gives it a primitive value once and never writes it again. Reads in importers and in the exporting module both change, so a condition such as `if (DEBUG)` folds and its dead branch can be removed. Constants that are never exported are left to the minifier ([#5719](https://github.com/rolldown/rolldown/issues/5719)).

Inlining assumes that a read runs after the declaration. [Reads before the declaration runs](#reads-before-the-declaration-runs) describes where Rolldown checks this.

## Side effects of the declaring module

A read of an inlined constant still evaluates the module that declares it. Tree-shaking keeps that module when it, or one of its dependencies, has side effects, including when `sideEffects` marks the module itself as free of them. The kept module runs its body, and a wrapped module is initialized by the reader.

`inlineConst.pass` greater than 1 folds a constant that is itself built from other modules' constants, such as `export const composed = x + y` where `x` and `y` are imported. The declaration is not included, so the modules that declare `x` and `y` are not reached through that statement. Inclusion follows those constants and keeps each declaring module under the same rule. It visits each constant once, because several folded constants can name the same constant, and the number of paths through such a graph can grow exponentially. Inclusion records the kept modules for the inlined constant, not for the binding that was read: `ns.composed` resolves to the symbol of the module that declares `composed`, and tree-shaking can remove that module. Each module whose included code reads the constant, by name or as a namespace member, loads the kept modules. So the side effect still runs when the constants come from one module further than the value that was inlined.

## Reads before the declaration runs

In ESM, reading a `let`, a `const` or an `export default` binding before its declaration runs throws a `ReferenceError`. Rolldown generally assumes these reads happen after initialization. One exception is a top-level lexical declaration with multiple declarators. In `const early = later, later = 42`, dropping the unused `early` or substituting `42` would both remove the error. The scanner checks eager reads of the current and later bindings, marks the referenced binding `ReadBeforeAssigned`, and keeps the reader effectful through link-time reanalysis. The check skips stored function bodies, so `const a = () => b(), b = () => a()` can still be removed. It uses the same conservative walk as top-level import reads and does not follow arbitrary calls.

For destructuring, the scanner visits the initializer first, then the bindings in source order. It visits each default before its target and advances the start of the uninitialized range after each binding. In `const [a, b = a] = [7], c = 0`, the default can safely read `a`. Treating that read as uninitialized would suppress compression for the whole chunk.

Oxc can discard such reads twice. Before scanning, Rolldown temporarily adds a named export for local bindings whose initialization may read an uninitialized sibling. Oxc retains these bindings during module DCE, while unrelated dead declarations and their imports can still disappear before resolution. Rolldown removes the temporary export before rebuilding scopes and scanning.

After linking, a chunk containing a flagged module skips Oxc compression, while still applying requested mangling and whitespace minification. A separate pass applies `dropLabels`, `dropDebugger` and `dropConsole` to the rendered chunk, including banners and plugin output. Only `dropConsole` needs scope analysis to distinguish the global console from local bindings. Keeping unused declarations alone at this stage is insufficient because folding an empty call like `noop(later)` also erases the read. This conservative exception can retain extra code if the read is conditional.

Reading a `var` before its declarator runs is legal and gives `undefined`. The scanner finds such reads in the declaring module (`ast_scanner/early_var_reads.rs`), and Rolldown does not inline that `var`:

- Module-level code reads it before its declarator ends, including code in blocks and `catch` clauses.
- The body of a root function (`function f() {}` or `const f = () => {}`) reads it, and module-level code references `f` before the declarator ends, directly or from another such function. Any reference counts as a call, since `f` can be passed on and called right away.
- Other nested code reads it, such as a callback, an IIFE, or an object or class member, in a module-level statement that starts before the declarator ends.

Such a `var` gets `SymbolRefFlags::ReadBeforeAssigned`. `SymbolRef::is_not_reassigned` then returns `false`, so the `var` is not inlined and a call to it is not dropped as side-effect-free. CommonJS export rendering ignores `ReadBeforeAssigned` and exports the `var` as a plain value, since a read before the declaration does not change the value the `var` ends up with. This keeps plain exports for downleveled ES5 classes that an earlier class's constructor reads. Export rendering keeps a getter when direct `eval` in the module can assign the binding, because `IsNotReassigned` does not see such an assignment.

The checks are conservative: an object or class member declared before the `var` keeps the `var` from being inlined even if the member only runs later.

At link time, exported `var` bindings in a static-import cycle also get `ReadBeforeAssigned` and are removed from the constant map. The same import-cycle components used by link-time constant lookups identify these modules. This keeps named imports, namespace reads, and re-exports from assuming the initializer ran, and the flag prevents later optimization passes from adding the binding back to the constant map. The check is conservative even when a cyclic importer only reads the binding after initialization.

With tree-shaking on, the dead-code removal that runs on each module when it is parsed still folds a condition such as `if (flag)` in the declaring module when nothing in that module reads the `var` early, even with `optimization.inlineConst: false`.

## CommonJS exports

A CommonJS `exports.prop = <literal>` assignment is a property on a mutable object, not an immutable ESM binding. Besides local writes and tracked static ESM member writes (`cjs.prop = …`, `cjs[key] = …`, `ns.default.prop = …`), Rolldown drops a CommonJS module's exports from the constant map whenever its exports object is exposed outside static ESM imports: through a non-`DirectCjsReexport` `require()` whose return value is not discarded (`!ImportRecordMeta::IsRequireUnused`), through `import()`, through an entry point, or under `preserveModules` or dev mode. Exposure follows `DirectCjsReexport` chains (`module.exports = require(…)`), which forward the same object unchanged without exposing it on their own.

Top-level code, an [exported method](../linking/commonjs-import-calls/implementation.md), or an accessor can change `exports.x` through `this.x`. A write, update or deletion of `this.x` excludes `x` from the constant map. A computed write such as `exports[key] = value` can change any export. Bulk writes and prototype changes can also install a setter for `x` that changes another property. These operations invalidate all constants in the module.

A write through a local alias such as `const alias = lib`, `const alias = barrel.lib`, or `var self = exports` can change any export. The scanner classifies each alias's references—including chained aliases, property writes, `Object.assign`/`Reflect` mutations, specific static method calls, coercion/escape sites (including scopes with direct `eval`), and escaping `exports`/`module.exports` references—while ignoring primitive-only uses on own literal properties after an unconditional rebind to a recursively fresh plain literal (falling back to tracking if a post-rebind use can store an object, leak a container, or read/write a non-own or noncanonical property). The linker resolves member-chain origins (`barrel.lib`, `ns.default`) and specific static alias method calls to the underlying CommonJS module while leaving read-only aliases eligible for constant inlining; immutable namespaces (`export * as lib`, `import * as ns`) ignore direct writes to their own bindings while propagating nested writes through `.default`, named exports, or computed lookups, and writing an ESM `export *` barrel's own `export default` only spares non-escaped CommonJS star targets when the barrel has no `default`, re-exports another CommonJS default directly, or exports a fresh flat literal default. A deferred namespace rejects direct writes, but its default value can still be mutable.

Passing the object to `install(lib)` can replace a method that another importer calls with `lib.hook()` or `lib[key]()`. Conversely, `run(lib)` can call a method that an importer replaced. The linker matches these uses across importers and re-exports before tree shaking. A computed call alone leaves constants intact if there are no replacements or unknown receiver writes. See the [receiver update cases](../../crates/rolldown/tests/rolldown/tree_shaking/commonjs_receiver_updates/).

With only named imports and no local access that exposes the receiver, an unknown value such as `exports.x = make()` cannot use the exports object as its call receiver. This allows the [branch pass](../constant-branches/implementation.md) to remove `if (DEBUG)` when `exports.DEBUG = false`.

## Related

- `docs/guide/troubleshooting.md` — "Avoid relying on Temporal Dead Zone (TDZ) errors", the user-facing description of inlined `let` and `const` reads
- [../linking/module-execution-order/implementation.md](../linking/module-execution-order/implementation.md) — execution order and the import-cycle rule for link-time constant lookups
- [../linking/commonjs-import-calls/implementation.md](../linking/commonjs-import-calls/implementation.md) — `DirectCjsReexport` forwarding and CommonJS exports exposure
