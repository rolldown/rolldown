# CommonJS hoisting — Design & Principles

## Summary

CommonJS hoisting is a second lowering for a CommonJS module. Each export becomes a plain top-level binding. The module gets no `__commonJSMin` wrapper and no exports object. The option `experimental.onDemandWrapping: { commonjs: true }` turns it on. The default is off. The RFC is tracked in [rolldown#10483](https://github.com/rolldown/rolldown/issues/10483).

The contract: for every importer, a hoisted module behaves like the same module with its wrapper. The exceptions are in [Known divergences](#known-divergences). Where this design departs from the RFC, [RFC parts marked unreasonable](#rfc-parts-marked-unreasonable) gives the reason. [implementation.md](./implementation.md) describes the machinery.

A wrapper has two purposes. It gives the module an exports object, and it defers the body until the first `require_<name>()` call. A module needs neither when all of these are true:

- each export write is static, so the bundler can name each export;
- neither the module nor its importers use the exports as an object, so no object must exist;
- no `require()` reaches the module, so lazy evaluation gives nothing.

Rolldown already places the `require_<name>()` call of a statically imported module at the position of the module in the chunk. So a hoisted body runs at the same position, and the evaluation order does not change.

## Design principles

1. **Hoisting refuses to add a wrapper. It never removes a wrapper.** The link stage reads the candidates at the two default wrapper rules only: rule 1 in `determine_module_exports_kind` and rule 2 in `wrap_modules`. Every override still runs and still wins:
   - a `require()` edge;
   - `import()` when code splitting is off;
   - `wrap_module_recursively` from a wrapped importer (condition 4 of the RFC);
   - the forced wrapper under strict execution order with manual groups ([#10405](https://github.com/rolldown/rolldown/pull/10405)).

   `hoist_commonjs_modules` skips a candidate that a wrapper reached. A wrong predicate can keep a wrapper or hoist a module that needs a wrapper. It cannot undo an existing correctness fix.

2. **A hoisted module is an ESM module for every later pass.** After `hoist_commonjs_modules`, the module has `ExportsKind::Esm` and `WrapKind::None`. Its `named_exports` hold the bindings and `default`. Binding, tree shaking, chunk linking, renaming and the order analysis need no new branch for it. Only the finalizer reads `HoistedCommonjs`, because the module body still contains CommonJS syntax. This is why hoisting adds no new output construct: rolldown already emits this shape for every ESM module.

3. **The scanner and the link stage share the predicate.** The scanner sees the body. It accepts a module when each use of `exports`, `module` and `require` is a use that plain bindings can model. The link stage sees the module graph. It accepts a candidate when only static `import` reaches it, when it is not an entry, and when each import site can use plain bindings. `SafelyTreeshakeCommonjs` is not the predicate. Any `module` reference and any read of `exports.<name>` clear it, but a binding models `module.exports.<name> = ...` and a static read.

4. **An importer must not see that a module hoisted.** A hoisted module has no exports object and no namespace object. So each import must be a use that a binding can serve:
   - a named import (`import { a }`);
   - a static member read of an export through the namespace or the default import (`ns.a`, `m.a`, `m.obj.x`);
   - a call of an export through the namespace or the default import (`ns.f()`, `m.f()`), when the export cannot read `this`.

   The output contains no object for these uses. A method call is the subtle case. `m.f()` on a wrapped module passes the `__toESM` object as `this`, but the hoisted call `f()` passes `undefined`. So the scanner records each export whose value can read `this` (`may_read_this`), and a method call of such an export keeps the wrapper.

5. **An import site that needs a real object rejects the module.** The link stage keeps the wrapper when an importer does one of these:
   - uses the default import or the namespace as a value (`send(m)`, `Object.keys(ns)`, `m[key]`, `typeof ns`). Code can then see the keys, their order and their presence, and it can write the object;
   - reads `m.default` or `ns.default`, which is the exports object;
   - imports a name that the module never writes, or reads such a member through the default import or the namespace. The exports object gives `undefined`, but a missing binding is an error;
   - writes or deletes a member through the default import or the namespace (`m.a = 1`, `delete ns.a`). This also rejects `m.obj.x = 1`, which is conservative;
   - calls an export that can read `this` as a method (`m.read()`, `ns.read()`);
   - re-exports the default export or the namespace, because an importer of the re-exporter can use it as a value, and the pass cannot see that importer;
   - re-exports by name an export that can read `this`. An importer of the re-exporter can call it as a method of the re-exporter's namespace (`barrel.read()`), and the wrapped build then passes the `__toESM` object as `this`;
   - uses `export *`, because it copies the keys of the exports object at run time;
   - has a direct `eval`, because the `eval` code can use each import as a value.

6. **A constant follows the ESM rule, unless the module reads the export itself.** The scanner keeps a constant for one module-level `exports.<name> = <constant>;` statement only. A second write, a write in a branch or a write in a function stops it, because the binding is `undefined` until its write runs. When no statement of the module reads the export, the constant is an ordinary ESM constant: `inlineConst` decides the inlining, and tree shaking can remove the declaration. When the module reads the export, the read can run before the write, so the finalizer prints the binding, and the declaration stays.

7. **A name that the exports object inherits allows only module-level writes.** The exports object inherits `toString`, `valueOf`, `constructor` and the other properties of `Object.prototype`. Until the first own write, `exports.toString` reads the inherited function, but the binding is `undefined`. So the scanner bails when the module accesses such a name in any other way than a module-level `exports.<name> = <value>;` statement:
   - a read, for example `typeof exports.toString` before the write;
   - a write with an operator that reads the old value, for example `exports.constructor ||= f`;
   - a write in a branch or in a function. The write can be skipped, and an importer then reads the inherited value from the `__toESM` object of the wrapped module.

   A module-level write always runs before the body ends. No importer can read an export before then. A hoisted module has no static imports, and `wrap_module_recursively` wraps each module that a `require()` call of the module reaches, so no importer runs inside the body. After the body ends, the property is an own property of the wrapped module, and the binding has the same value. Test: `object_prototype_names`.

8. **Strictness does not gate hoisting.** Webpack bails on sloppy-mode modules, because it merges module bodies into one strict scope. Rolldown moves a body out of an arrow function to the top level of the same scope, so the strictness does not change. Corpus case: `bail/sloppy_mode`.

9. **The `commonjs` field has no `strictExecutionOrder` gate.** The benefits are a smaller output, exports that tree shaking can remove, and no interop helpers. None of them relates to strict execution order. The boolean form keeps its gate. The object form has the same meaning as `true`, like the object forms of `inlineConst` and `chunkImportMap`, so it also turns on the on-demand order analysis under `strictExecutionOrder`.

10. **Dev mode never hoists.** HMR keeps each module behind its own registration code.

## RFC parts marked unreasonable

The implementation follows the RFC, except in the parts below. Each part is marked **Unreasonable**, with a quote from the RFC, the reason, what the implementation does, and the test. A review against the RFC can start here.

1. **Unreasonable: an exports object of getters for an escaped import.** RFC §"Namespaces and default interop" gives a module whose namespace or default import escapes the object `__exportAll({ <name>: () => <binding>, ... }, 1)` and the namespace `__toESM(<exports object>, 1)`. It says: "The keys are the same, in the same order." Code can see that such a module hoisted:
   - a write through the default import (`m.b = 3`) throws `TypeError`, because the object has only getters, and ESM code is strict. The exports object of a wrapped module accepts the write;
   - the object has a key for each export that the module can write, also for a conditional write that never runs;
   - the keys are in the source order of the writes, not in the order in which the writes run.

   A snapshot object (values, not getters) has the same problems, and it does not show a write that runs after evaluation. The RFC also says that a hoisted module has no exports object (§"Summary", §"What's a hoisted module?"), and that a module whose namespace escapes gains the least from hoisting. Instead, an escaped import keeps the wrapper (principle 5). So the RFC's synthesized namespace for an escaped import is not implemented, on purpose. Tests: `rejected/escaped_default`, `rejected/escaped_namespace`. The same applies to "An escaping namespace reuses `__exportAll`" in §"Why this shape", and to the corpus row "`hoist/namespace-import` | `import * as ns` gets a synthesized namespace". That case reads only `ns.a` and `ns.b`, so it hoists with no object.

2. **Unreasonable: a method call through the namespace or the default import is treated as a read.** RFC §"Namespaces and default interop": "Rolldown already resolves a static member read on an ESM namespace directly to the binding." For a call, this changes `this`. The wrapped build calls `import_src.a()`, as RFC §"What the wrapper costs" shows, so `this` is the `__toESM` object. The binding call `a()` passes `undefined`. The RFC sees this problem inside a module (corpus `wrap/exports-call-context`: "the call passes the exports object as `this`"), but not at an import site. Its definition of an escaping namespace (§"Naming things") also leaves out method calls. Instead, a method call of an export that can read `this` keeps the wrapper (principle 4). Tests: `rejected/method_call`, `rejected/reexported_method`.

3. **Unreasonable: `SafelyTreeshakeCommonjs` as conditions 1 and 2.** RFC §"How modules are selected": "Conditions 1 and 2 together are the meaning of `SafelyTreeshakeCommonjs` today." Any `module` reference and any read of `exports.<name>` clear the flag. So the flag rejects the RFC's own acceptance case `hoist/module-exports-prop`. §"The hoistable predicate" and §"Why this shape" make the same claim. Instead, `CommonjsHoistAnalyzer` decides conditions 1 and 2 (principle 3). Test: `corpus/hoist/module_exports_prop`.

4. **Unreasonable: a predicate that never reads how importers use the module.** The four conditions of RFC §"How modules are selected" check only the module, its `require()` edges, its entry status and its wrapped importers. RFC §"Unresolved questions" adds: "No other wrapper rule reads usage today, and the wrapper decision avoids that on purpose." But an importer can need the exports object (a value use, a write, `delete`, `m.default`, `export *`, `import()`) or the `this` of a method call. Without a check of the import sites, the only remaining option is the object of entry 1, which code can see. Instead, the link stage reads the import sites that the scanner recorded (principle 5). The scanner records them before the link stage, so the decision still comes before symbol binding, as RFC §"How rolldown wraps" requires. Tests: each case in `rejected/`.

5. **Unreasonable: "`if (exports.a) …`" keeps the wrapper.** RFC §"What keeps its wrapper" gives the reason "the module reads its own exports object". A static read does not need the object. For a name that the exports object does not inherit, the binding gives the same value at each point: `undefined` before the write, and the written value after it. Instead, such a module hoists, and the read becomes the binding (principle 3). The RFC row is correct for a name that the exports object inherits from `Object.prototype`, for example `exports.toString`. Before the first own write, that read gives the inherited function, so it keeps the wrapper (principle 7). A read of `exports` as a value, for example `Object.keys(exports)` in corpus `wrap/exports-read`, also keeps the wrapper. Tests: `own_exports`, `object_prototype_names`.

6. **Unreasonable: two RFC rules conflict for an anonymous function.** RFC §"Render: declare once, assign in place" says: "Rewrite every `exports.x = v` in place to `<facade> = v`." This assignment gives an anonymous function or class the name of the binding, so `fn.name` changes. RFC §"Namespaces and default interop" says that hoisting must never be observable. Instead, the implementation follows the lowering and accepts divergence 1. No fix is implemented.

7. **Unreasonable: two RFC rules conflict for a late export.** RFC §"Preserved semantics": "An importer sees a later write to an export, through the binding directly or through a namespace getter." For an export that the module writes first after its body ends, the wrapped build shows the write only to some import forms (divergence 5). So a hoisted module cannot keep every import live and also act like the wrapped module. Instead, the implementation keeps every import live and accepts divergence 5.

## Rejected alternatives

- **Transform CommonJS to ESM in a plugin.** A transform sees one module at a time. It cannot know if a `require()` reaches a module, so it must keep a wrapper wherever that is possible. `@rollup/plugin-commonjs` is such a transform, and its output has the structure of `__commonJSMin`.
- **Three states like webpack** (hoisted, wrapped, bailed). "Bailed" means "left in the module registry". Rolldown has no registry, so the wrapper is the bailout.
- **`SafelyTreeshakeCommonjs` as the predicate.** See principle 3 and [RFC parts marked unreasonable](#rfc-parts-marked-unreasonable), entry 3.
- **An exports object for an escaped import.** This is the RFC sketch. See [RFC parts marked unreasonable](#rfc-parts-marked-unreasonable), entry 1.
- **`<module>_<export>` binding names.** The RFC sketch used `mod_a`. A hoisted export uses the facade symbol of its first write, which has the name of the export. So hoisting adds no new kind of symbol. The renamer then adds `$N` where a name conflicts.
- **Authored binding kind for the export bindings.** The finalizer prints a reference to a binding wherever the module reads `exports.<name>`, also in nested functions, and these references have no source reference. So the bindings are synthesized, and invariant S of [renaming/design.md](../renaming/design.md) keeps them off every inner name of the chunk. The cost is more `$N` suffixes. The renaming design rejects one shadowing pass for each kind of generated reference.

## Known divergences

These differences from the wrapped module are accepted:

1. `exports.a = function () {}` becomes `var a = function () {}`, so the function gets the name of the binding, for example `a` or `a$1`. A property assignment does not give a name. The RFC lowering `a = function () {}` gives the same name, and webpack has the same difference. See [RFC parts marked unreasonable](#rfc-parts-marked-unreasonable), entry 6.
2. A `sideEffects: false` package is removed when each export that the importers use is an inlined constant, like an ESM module.
3. The `// <module id>` comment disappears when the minifier removes or inlines the first statement of the module.
4. In the `inlineConst` smart mode, which is the default, a long string constant that an importer reads through `ns.a` is not inlined. The read is now a namespace member read of an ESM module, so the ESM rule applies. The wrapped path always inlines a CommonJS constant read.
5. An export that the module writes first after its body ends, for example in a function that an importer calls later, is a binding like each other export. So each import form reads the new value. The wrapped build gives the new value only to a named import that reads the exports object directly. A read through the `__toESM` object gives `undefined`, because that object has only the keys that exist when the body ends. The results after the write, for one importer, checked on 2026-10-24 with a value that is not a constant:

   | The importer uses           | node                   | wrapped                  | hoisted   |
   | --------------------------- | ---------------------- | ------------------------ | --------- |
   | only named imports (`late`) | `undefined`            | new value                | new value |
   | `ns.late`                   | `undefined`            | `undefined`              | new value |
   | named imports and `ns.late` | `undefined`            | `undefined`              | new value |
   | named imports and `m.late`  | `undefined`, new value | `undefined`, `undefined` | new value |

   The `m.late` row is an old difference between the wrapped build and node, and hoisting removes it. For a constant value, see the second old bug below. Test: `own_exports`. See [RFC parts marked unreasonable](#rfc-parts-marked-unreasonable), entry 7.

6. Code that adds a property to `Object.prototype`, for example a polyfill, can see that a module hoisted. Until the first own write of that name, the exports object of the wrapped module gives the added property, but the binding gives `undefined`. Principle 7 knows only the standard properties of `Object.prototype`.

For an export that exists when the body ends, an import is live, like the import of a wrapped module in rolldown. Node takes a snapshot of the named exports of a CommonJS module. This difference is older than hoisting.

## Old bugs that the corpus found

These bugs are not related to hoisting. They also occur when the option is off:

- CommonJS tree shaking removes `exports.b = 5` when another exported function reads it through `this`. With `treeshake.commonjs: false`, the bundle prints `5`. Corpus case: `wrap/this_in_exported_fn` (the `bug` field).
- A conditional `exports.x = <constant>` is inlined through `ns.x`, also when the condition is false. When the option is on, the hoisting analysis stops this for the names that it sees.

## Unresolved Questions

- **Escaped imports.** A module whose namespace or default import escapes keeps its wrapper (principle 5). No known object shape keeps the bindings and acts like the exports object of a wrapped module for writes, `delete`, key presence and key order. See [RFC parts marked unreasonable](#rfc-parts-marked-unreasonable), entry 1. One possible approach gives up the bindings of such a module, but still removes the closure: a real exports object at the top level (`var mod_exports = {}`), each `exports.<name>` printed as `mod_exports.<name>`, and `__toESM(mod_exports, 1)` for the importers. No `require()` reaches the module, so the body would write the object at the same position and in the same order as the wrapped module. Tree shaking could not remove the exports of such a module. This approach is not implemented or tested.
- **Hoisting inside a wrapped subtree.** Condition 4 is conservative. A module with no side effects other than its export writes could hoist below a wrapped importer, because nothing would move. That needs a side-effect judgement, which the predicate avoids on purpose.
- **`module.exports = { … }` with an object literal.** This shape is common, and it always keeps the wrapper. When each importer reads named properties, each property could become a binding.
- **`this` through a value that the scanner cannot classify.** `exports.f = obj.method` and `exports.f = cond ? g : h` can read `this`, so a method call `m.f()` keeps the wrapper, also when the function never reads `this`. A finer classification would need the value of `obj.method`.
- **The default value of `commonjs`.** The RFC expects it to be on by default after real builds use it for some time.
- **Inline common chunks.** `experimentalInlineCommonChunks` rejects `onDemandWrapping`, and the object form turns on on-demand wrapping. So a build cannot use inline common chunks and hoisting together.
- **Plugins that match the wrapper as text.** A hoisted module reaches `renderChunk` with no `require_<name>` symbol and no `__commonJSMin` call.

## Related

- [implementation.md](./implementation.md) — the machinery that realizes this
- [../linking/determine-module-exports-kind/implementation.md](../linking/determine-module-exports-kind/implementation.md) — the wrapper rules that skip a candidate
- [../renaming/design.md](../renaming/design.md) — invariant S, which names the export bindings
- [../code-splitting/design.md](../code-splitting/design.md) — the order analysis, which admits a hoisted module
