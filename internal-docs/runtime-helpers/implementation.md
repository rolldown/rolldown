# Runtime Helpers

## `__commonJS` and `__commonJSMin`: release `cb` after initialization

After the first call in either helper, `mod` is set and `cb` is never accessed again. Without an explicit `cb = null`, the factory is permanently retained in the closure — a memory leak in long-lived processes (e.g. SSR servers loading bundles via `vm.createContext`).

Reference: https://github.com/rolldown/rolldown/issues/9063

## `__requireESM`: shared wrappers for bundled ESM requires

Used require results for bundled ES modules with a fixed export set go through this helper unless the module exports `module.exports`. Linking records the decision with the helper dependency before chunking can rewrite dynamic export flags. A runtime WeakMap uses the namespace object as its key.

## `__exportAll`: namespace objects with the native shape

`__exportAll(all, flags)` creates the namespace object of a module. `all` maps each export name to a getter, so code that reads an export sees the live binding. The object has the shape of a native module namespace:

- It has a null prototype. So `'constructor' in ns` is `false`, unless the module exports `constructor`.
- It has `Symbol.toStringTag` with the value `'Module'`, unless the flag `1` is set (`generatedCode.symbols: false`).
- It accepts no new properties (`Object.preventExtensions`). In the specification, [[IsExtensible]] of a module namespace object returns `false`.

The flag `2` keeps the object open: the object accepts new properties. A later `__reExport` adds properties to the namespace object of a module with dynamic exports or with an external `export *`. On an object that is not extensible, `Object.defineProperty` throws a `TypeError` for a new property. `namespace_object_is_open` in `module_finalizers/mod.rs` decides which namespace objects stay open. The HMR finalizer passes the flag `2` for a module with `export * from`. An open object also has a null prototype.

A writer is a place in the module finalizer that emits a `__reExport` call into a namespace object. Each writer checks `namespace_object_is_open` with a debug assertion. `namespace_object_is_open` has one condition for each kind of writer:

- The writer for an ESM importee with dynamic exports and the writer for a CommonJS importee read the current flags. They emit `__reExport` only for an `export *` of a module with dynamic exports. Each pass that gives a module dynamic exports also gives dynamic exports to each module that has an `export *` of that module. These passes are `determine_has_dynamic_exports` in `link_stage/wrapping.rs` and `find_entry_level_external_module` in `generate_stage/code_splitting.rs`.
- The writer for an external `export *` reads `star_exports_from_external_modules`, not `has_dynamic_exports`. `find_entry_level_external_module` ignores the records in `ChunkGraph::entry_level_star_records`. So a module can lose its dynamic exports while this writer still emits `__reExport(ns, <external>)`. The fixture `misc/namespace_object_shape_open_flattened_external_star` shows this case.
- The overlay writer of strict execution order reads `reexports_dynamic_exports`, a copy that `apply_order_wraps` makes of the `has_dynamic_exports` flag of the importee. `namespace_object_is_open` also returns `true` when an overlay of the module has `reexports_dynamic_exports`. So the object stays open when the overlay writer emits `__reExport`. Today two facts make this condition not necessary:
  - When tree shaking keeps a module, it keeps each `export *` of a module with dynamic exports. `reference_needed_symbols` gives such a statement a side effect, and `is_gated_side_effect_stmt` is always `false` for a statement with an import record. The overlay writer runs only for an `export *` that tree shaking removes, so it never emits `__reExport`.
  - `finalize_chunk_plan` runs `find_entry_level_external_module` again after `apply_order_wraps`, and the live entry chunks with external star chains stay live (neither order-wrap facade collapse nor strict-entry-signature preservation removes them), and no pass removes an `Unknown` namespace reason or adds an entry module after the first call. So `has_dynamic_exports` also covers the overlay writer.

No build runs the overlay writer. So the unit tests in `module_finalizers/mod.rs` call `is_namespace_object_open` with an `OrderWrapState` that they make. In this state, the flags of the module say that the object is closed, and an overlay of the module has `reexports_dynamic_exports`.

An empty namespace with `generatedCode.symbols: false` does not call `__exportAll`, because the link stage does not always include the helper in this case. Its value is `Object.freeze({ __proto__: null })`. When the object is open, its value is `Object.setPrototypeOf({}, null)`.

`__exportAll` creates the object with `Object.setPrototypeOf({}, null)`, not with `{ __proto__: null }` or `__create(null)`. V8 keeps the properties of an object from `{ __proto__: null }` or `Object.create(null)` in a hash table (dictionary mode). So code that reads an export from such a namespace object runs slowly. V8 does not put an object from `Object.setPrototypeOf({}, null)` in dictionary mode, also after `__reExport` adds getters. The frozen empty object still uses `{ __proto__: null }`, because it has no properties.

In Node 26, a loop of 5e7 iterations that reads two exports took about 700 ms with `{ __proto__: null }`. The same loop took about 50 ms with `Object.setPrototypeOf({}, null)` or with an ordinary object. JavaScriptCore gives the same speed for all three forms.

These differences from a native namespace object stay:

- Each export is a getter, not a data property with `writable: true`. So `Object.getOwnPropertyDescriptor(ns, name)` returns a getter. `Object.isFrozen(ns)` returns `true`, but it returns `false` for a native namespace object with exports.
- An open object accepts new properties.

These fixtures check the shape: `misc/namespace_object_shape`, `misc/namespace_object_shape_empty`, `misc/namespace_object_shape_open` and `misc/namespace_object_shape_open_flattened_external_star`. The Rust test `test262_module_code` runs the test262 tests of `language/module-code`, and the tests in `namespace/internals` also check the shape. `crates/rolldown/tests/test262_failures.json` lists each namespace test that still fails, with its reason.

## `__copyProps`: getters without `Function.prototype.bind`

`__copyProps(to, from)` defines a getter on `to` for each own property of `from`, so a read sees the live value. `__toESM`, `__reExport`, and `__toCommonJS` use it. So code reads through these getters for `import * as ns` of a CommonJS module, for `default` when the module sets `__esModule` and has its own `default`, for `export *` of a CommonJS module, and for `require()` of an ES module. A named import of a CommonJS module reads `module.exports` directly and does not use these getters.

Each getter is a closure `() => from[key]`, or the getter of `from` itself. It is not a bound function such as `((k) => from[k]).bind(null, key)`:

- V8 and SpiderMonkey do not cache a property read that calls a bound function as a getter. The load inline cache of V8 handles only a getter that is a `JSFunction` or a `FunctionTemplateInfo`, and `IsCacheableGetPropCall` in SpiderMonkey handles only a `JSFunction`. In a microbenchmark, a read through a bound getter took 75 to 90 ns in V8 and SpiderMonkey, and 4 to 5 ns in Safari 26, Safari 27, and Bun 1.4. A read through a closure took less than 1 ns. JavaScriptCore inlines a bound getter since 325006@main (WebKit bug 329028).
- When the property of `from` is a non-configurable accessor, the copy uses the same getter. A non-configurable accessor cannot change, so the copy still sees the live value. Without this rule, a read calls two getters in these cases: `__toCommonJS` copies the getters of an `__exportAll` namespace, `__reExport` copies the getters of a `__toESM` namespace, and the CommonJS output of TypeScript defines non-configurable getters for re-exports. When one read site reads many modules, `from[key]` in the closure misses the inline cache: in JavaScriptCore trunk, a read through two closures took about 44 ns, a read through two bound functions about 1 ns, and a read through one getter 0.2 ns.
- The loop is `for (let key of ...)`, so each closure has its own `key`. (esbuild uses `.bind(null, key)` only in the runtime for ES5, where `var key` is shared by all iterations.) The runtime already uses arrow functions and `let`, so this form needs nothing newer.

A reused getter runs with `this` set to `to`, not to `from`. A getter that reads another property through `this` gets the same value when `__copyProps` copied that property to `to`. It reads a different value for a name that `to` already has, such as an export that an ES module declares next to `export * from` a CommonJS module, for `default` when it is not copied, for a symbol key, and for an inherited property unless `__toESM` created `to` with the prototype of `from`. A getter that compares `this` with `from` also sees a different object.

These costs stay:

- In JavaScriptCore, many getters share the code of one closure. So the inlined getter keeps the `GetClosureVar` loads of `from` and `key`. In bundle benchmarks, a read took 0.6 to 2.2 ns more than through a bound getter in JavaScriptCore trunk. Safari 26, Safari 27, and Bun 1.4 do not inline bound getters, so the closure is faster there.
- V8 gives an object dictionary-mode properties when the object gets an accessor that has the name of an existing map transition but a different getter (`TransitionToDifferentAccessor` in `Map::TransitionToAccessorProperty`). TypeScript and Babel output defines `__esModule` first, so the namespace objects of the second and later such modules are in dictionary mode. A read from them takes about 12 to 18 ns.

The fixture `misc/copy_props_getters` checks the getters.

## `__share`, `__share_require`, `__share_export`: the inline common chunk registry

`inlineChunks` (see `internal-docs/inline-common-chunks/`) prints a common chunk's modules into the files that read them, wrapped in a factory. The registry makes those copies one module instance:

- `__share(id, factory)` — records `factory` under `id` unless an id is already registered. The first registration wins; a page that loads two carriers keeps the first factory it saw and ignores the second. Registration never runs the factory.
- `__share_require(id)` — the five states. _Unregistered_: throws `Error("Shared chunk \"<id>\" was not registered before it was required.")`; along supported loading paths, the bundler places a registration before every require, earlier in the same file, in a static dependency outside the file's import cycle, or on every known prior entry loading path. Loading through paths outside the build graph can reach this state (see `inline-common-chunks/design.md`, Supported loading paths). _Registered_: creates the record `{ exports: {}, failed: false, error }`, stores it before calling the factory, and calls `factory(exports)`. _Executing_: a nested require of the same id (a cycle between records) returns the same, partially filled `exports` object. _Completed_: returns the same `exports` object every time. _Failed_: a factory that threw is never re-run; the same thrown value is rethrown, including `undefined` and `null` (`failed` is a separate flag so `throw undefined` is not mistaken for success).
- `__share_export(target, all)` — installs `all`'s entries as enumerable getters on `target`, like `__exportAll`, so readers see live bindings.

The factories only define wrappers (`init_*`, `require_*`) and the getter table; user code still runs inside the wrappers, so a failure while a shared module executes is reported by `__esmMin`/`__commonJS` as for any wrapped module. The registry is a binding of the runtime module rather than a `globalThis` property: files share it exactly when they import the same runtime chunk URL, which two builds that emit an identical runtime file into one directory do (see `internal-docs/inline-common-chunks/design.md`, Unresolved questions), and it takes part in tree shaking, naming and hashing like every other helper.

## `__toESM`: deciding interop for external modules

`require("external")` returns the raw CommonJS exports, so non-ESM formats must run it through `__toESM` whenever a chunk reads it _as an ES module_ — `import * as ns`, or `ns.default`. A named-only read (`import { x }`) reads the CommonJS object directly and must not be wrapped: `__toESM` allocates a fresh object (`__create(__getProtoOf(mod))`) and eagerly walks `__getOwnPropertyNames`/`__getOwnPropertyDescriptor`, changing namespace identity and descriptor shape and firing extra `ownKeys` traps on Proxy-based exports.

The static `named_imports` of a chunk's own modules cannot answer this on their own:

- A re-export shim (`import d from 'external'; export { d }`) is dropped when the external is side-effect free while the `<external_ns>.default` reference survives in another chunk (issue #10069).
- Conversely, a module hosted in a grouped chunk may write `export * as ns from 'external'` (or a dead `import d`) while only reading a named export `x` in its own chunk, with `ns` rendered exclusively on a kept entry facade. Wrapping the host chunk would call `__toESM` twice for one entry load.

Instead, interop is derived directly from **live external default and whole-namespace references**:

- **Keeping `__toESM` alive.** The inclusion pass (`include_statements.rs::note_external_interop_use`) marks `used_external_symbols.has_interop_use()` whenever any included statement, `eval`-bearing module, or entry export observes an external as an ES module, keeping `RuntimeHelper::ToEsm` alive in the runtime module.
- **Per-module and per-entry runtime edges.** `patch_module_dependencies` checks each module's live references (included statements, `eval` imports, and `referenced_symbols_by_entry_point_chunk`) for external default aliases and whole-namespace refs to add the runtime dependency before chunking. `chunk_optimizer::entry_chunk_needs_external_interop_runtime` (`entry_has_external_interop`) marks entry chunks whose public exports require `__toESM`, including kept facades whose entry module lives in another chunk.
- **Per-chunk wrap and mode (`Chunk::external_interop`).** During `compute_cross_chunk_links`, each chunk records `(ExternalInteropUse, reads_node_esm)` via `record_external_ref_interop` from its own live references: included statements, `eval` imports, order-wrap overlays/synthetics, and live `EntryPoint` exports. Origin mode comes from `alias_holder.owner` (for `default` aliases) or `external_namespace_import_origin` (for whole namespaces); reader mode matches the finalizer (`module.should_consider_node_esm_spec_for_static_import()`) for body reads and the import origin for entry exports. `compute_chunk_imports`, `deconflict_chunk_symbols`, `cjs.rs`, and `format/utils/mod.rs` all read `chunk.external_interop` directly, keeping the wrap, mixed-mode binding planning, and `__toESM` cross-chunk import in lockstep.

## Shared CommonJS namespace helpers

With `experimental.importDefer`, CommonJS output loads an external module lazily in two places: the deferred namespace of `import defer * as ns from 'ext'` or `import.defer('ext')` (with `output.dynamicImportInCjs: false`), and the import statements of a module in a deferred closure, which stay at their position in the init of the module. Each load calls `require("ext")`, and `__toESM` returns a new object for each call, so an eager namespace and a lazy namespace of the same external would be different objects.

`__toESMCached(key, mod, isNodeMode)` keeps one `__toESM` result for each key and interop mode, in one `Map` for each mode. The key is the file name of the external module (`ExternalModule::get_file_name`), which is the same in all chunks. The `require()` path is not a correct key, because it is relative to the folder of the chunk. The exports object is not a correct key either: a primitive cannot be a key, and two externals can export one object (fixture `external_cjs_cache_key`). The cache is global to the runtime, so loads in different chunks also give one object. When an included module of a deferred closure loads the external lazily with interop, `mark_lazy_namespace_externals` sets `has_lazy_namespace_load` on the external. Then the hoisted binding of each chunk uses `__toESMCached` too (`render_cjs_chunk_imports` in `crates/rolldown/src/ecmascript/format/cjs.rs`). Else the bindings keep `__toESM`.

`__deferNsCached(key, init, isNodeMode)` does the same for the deferred namespace object, with the same key. Each deferred import of the external (`import defer * as ns from 'ext'`, and `import.defer('ext')` with `dynamicImportInCjs: false`) gets one `__deferNs` result for each key and interop mode, also in another chunk or in a wrapper (fixture `external_cjs_shared_namespace`). `init` returns the result of `__toESMCached`, so all accesses read one namespace object.

Bundled CommonJS modules expose partial `module.exports` to recursive loads. Repeated deferred imports share a reader keyed by execution order and interop mode. The factory marks successful completion, so a recursive load can return a temporary interop namespace without publishing it to other readers or fixing the keys of their shared deferred object. See [CommonJS targets](../import-defer/implementation.md#commonjs-targets).

## The helpers of `import defer`: only with the option

The helpers of `import defer` (`__esmState` and the other `__esm*` state helpers, `__deferNs`, `__toESMCached`, `__deferNsCached`) are in `crates/rolldown/src/runtime/runtime-defer.js`, not in `runtime-base.js`. `RuntimeModuleTask` adds the file to the runtime source only when `experimental.importDefer` is on. Each build parses and scans the full runtime source, also the helpers that tree shaking removes later, and the `transform` hook of a plugin gets that source. With the helpers in `runtime-base.js`, a build without the option would pay for them and give a different runtime source to plugins.

The generator (`tasks/generator/src/generators/runtime_helper.rs`) reads the file last, so the other helpers keep their bits in `RuntimeHelper`. It also writes the names of the file to `RUNTIME_IMPORT_DEFER_HELPER_NAMES`. With these helpers, `RuntimeHelper` needs more than 32 bits, so it is a `u64`. When the option is off, the module loader leaves these names out of the runtime symbol check, and no code path may resolve them: `RuntimeModuleBrief::resolve_symbol` panics on a missing name.
