# Source Phase Imports — Design & Principles

## Summary

[Source phase imports](https://github.com/tc39/proposal-source-phase-imports) (`import source x from 'mod'` and `import.source('mod')`) give the _source_ of a module and do not evaluate it. For a `.wasm` file, the source is a `WebAssembly.Module`. A JavaScript module has no source: the spec throws a `SyntaxError`. Rolldown keeps source imports of external modules, bundles source imports of `.wasm` files, and reports source imports of JavaScript modules. Before this work, Rolldown read `import source x from 'm'` as `import x from 'm'` and silently bound the `default` export. For the machinery, see [implementation.md](./implementation.md).

## Design principles / Goals

1. **Never bind the evaluation phase by mistake.** A source import must give a source or fail. The old silent miscompilation is the bug this feature fixes.

2. **A source is a different module from the evaluation of the same file.** A bundled `.wasm` source import goes to a derived module, `<id>?phase=source`, whose `default` export is the `WebAssembly.Module`. This is the model of webpack and of the [Rollup discussion](https://github.com/rollup/rollup/issues/6011): Guy Bedford describes a hook that "provides the source phase representation, allowing it to be effectively a new module". The derived id keeps the source and the evaluation of one file apart in the module graph, in `this.getModuleInfo`, and in the plugin hooks. Lukas Taegert suggested the same for Rollup 5: put the phase into the internal module identifier, as for import attributes.

3. **The output gets the source in the way that its runtime supports.** The `experimental.wasmSourcePhase` option selects the strategy:

   | Strategy         | Output                                           | For                                                                             |
   | ---------------- | ------------------------------------------------ | ------------------------------------------------------------------------------- |
   | `preserve`       | `import source x from './assets/a-[hash].wasm'`  | runtimes with native support: Node.js 24.12 and 26 (tested), Cloudflare Workers |
   | `default-import` | `import x from './assets/a-[hash].wasm'`         | runtimes and tools that support only a default import of a `.wasm` file         |
   | `fetch`          | `await WebAssembly.compileStreaming(fetch(url))` | browsers                                                                        |
   | `fs`             | `new WebAssembly.Module(readFileSync(url))`      | Node.js versions without native support                                         |

   The default comes from `platform`: `browser` → `fetch`, `node` → `fs`, `neutral` → `preserve`. Not all supported Node.js versions have source phase imports (`engines` allows Node.js 20), so `node` does not default to `preserve`. Outside the `esm` format, only `fs` works, and only in `cjs` with `platform: 'node'`: it needs `import.meta.url`, which Rolldown polyfills only there. `fetch` needs top-level await, and the other two need an `import` declaration. These limits apply to the builtin loader only (see principle 7).

   The conversion is in Rolldown, not in a plugin outside it. The reasons are in [Rejected alternatives](#rejected-alternatives).

   Cloudflare Workers run a static `import source` of a Wasm module natively since [cloudflare/workerd#5075](https://github.com/cloudflare/workerd/pull/5075), with both module registries. Only `import.source()` needs the new module registry, which is the default for compatibility dates from 2026-11-17. The `preserve` output has no `import.source()` of a bundled file, so it works on all Workers.

4. **An external keeps its phase.** `import source x from 'ext'` and `import.source('ext')` stay as they are. The static form needs the `esm` format: other formats have no syntax for it, so Rolldown reports `SOURCE_PHASE_FORMAT_UNSUPPORTED` (the Rollup code). `import.source()` is an expression, so it stays in every format. A source import and an evaluation import of the same external are separate bindings, and a source import never adds `import 'ext'` for side effects. With import attributes, the `with` clause of `import source` and the options of `import.source()` carry the attributes of the external, as for `import()`. The ECMA-262 text of the proposal allows both forms. That text is not merged yet, and Node.js 24 and 26 do not parse them.

5. **Report errors at build time when the program can never run, and keep runtime errors at runtime.**
   - A static `import source` of a JavaScript module is a link error, so the graph that contains it never runs. Rolldown reports `NON_EXTERNAL_SOURCE_PHASE_IMPORT` as an error. Rolldown reports other link errors (`MISSING_EXPORT`) in the same way.
   - `import.source('./a.js')` rejects only when it runs, and code can catch that (feature detection). Rolldown warns with the same code and renders `Promise.reject(new SyntaxError(...))`, so the runtime behavior stays the same. The rejection uses the global `SyntaxError`: a local binding with that name gets a new name. **Rollup is different here:** Rollup 4 reports an error for every non-external source import, because it supports externals only.

6. **A source import of a bundled module has no side effects. A source import of an external follows the side effects of the external, as in Rollup.** Rollup 4.69.0 keeps an unused source import of an external as `import 'ext'`, also when the importer is reached only through an unused binding, and removes it when the external is side-effect free. Rolldown keeps and removes it in the same cases, but it keeps the import as `import source x from 'ext'`, so the external is not evaluated. The minifier keeps the imports of a chunk with such an import (`dce-only` and `minify: true`), because oxc removes an unused `import source`. Tree shaking removes an unused source import of a bundled module. The spec fetches and compiles the importee at link time, but a bundler cannot keep that without loading code that nobody reads. The `.wasm` asset of an unused bundled source import is still emitted, as for the `asset` module type. The rule also applies to a derived module that a user `load` hook loads without `moduleSideEffects: false`, for `import source` and for `import.source()`, and for ESM and CommonJS output of the hook: the code of a derived module runs only when code reads the source. With `treeshake: false`, every unused source import stays, also a bare `import.source()` call and an import of a side-effect-free external: the output keeps `import source x from 'ext'`, and the code of a derived module. Then the output fails for an invalid `.wasm` file, as the spec does.

7. **Plugins see the phase as they see import attributes: after resolution.**
   - The `resolveId` and `resolveDynamicImport` hooks get no phase of the import being resolved, as in Rollup 4: the hooks cannot tell a source import from an evaluation import of the same specifier. In one module, the two imports share one resolve call when they have the same import kind: `import source x` and `import x` share it, but `import source x` and `import()` do not. They get the phase of the importer as `importerPhase`, as `importerAttributes` gives its attributes.
   - The `load` and `transform` hooks get the derived id `<id>?phase=source`, a `rawId` without the marker, and `phase: 'source'`. This is the model of import attributes: `rawId` has no attributes, and `attributes` holds them. So a plugin reads the file from `rawId` for every module.
   - Only the import sets the phase: the flag of `ModuleId`, not the id string, is the source of truth. A `?phase=source` that a specifier or a `resolveId` hook writes is a normal query, as a written `?attributes=` string is for import attributes. Plugins can set the phase only through `this.load` and the importer of `this.resolve`.
   - The id string keeps the marker, so the two modules of one file keep different ids in `this.getModuleInfo`, `ModuleInfo.importedIds` and the hook filters.
   - `this.load`, `this.resolve`, `stringifyModuleId` and `parseModuleId` take and give `phase` in the same way as `attributes`.
   - The phase is a string, `'evaluation'` or `'source'`, with the names of the spec, so a future phase is a new value and not a new field. The binding sends a boolean, and the TS layer maps it to a string literal, so the string costs no allocation for each hook call. In `resolveId`, `resolveDynamicImport` and `transform`, the binding leaves out a `false` value. `load` gets a `bool`, because Rolldown sends the extra arguments of `load` only for a module with import attributes or a source module.
   - The builtin loader runs after user plugins (`order: 'post'`), so a plugin can load a source in its own way, also in an output format that no builtin strategy supports.

## Rejected alternatives

- **`phase: 'evaluation' | 'source'` in the options of `resolveId` and `resolveDynamicImport`.** The Rollup maintainers suggested to expose the phase "everywhere we currently expose import attributes" ([rollup#6011](https://github.com/rollup/rollup/issues/6011)), and an earlier version of this work did that. Rollup 4.69.0 sends no phase, so Rolldown does the same until Rollup adds it. The cost: a plugin cannot make only the source imports of a specifier external, and it cannot resolve the two phases to different ids.
- **A boolean, or a number and an enum object for the phase.** A boolean has no room for a future phase. A number also costs no allocation, but each plugin must import the enum to read it, a plugin for both Rollup and Rolldown cannot do that, and a log shows a number. Rolldown maps its other binding enums to strings too, for example `order: 'pre' | 'post'`.
- **Rollup's output for an unused source import of an external, `import 'ext'`.** It evaluates the external, which a source import never does. For a `.wasm` file, it instantiates the module. Rolldown keeps the import in the same cases, but in the source phase.
- **Externals only, like Rollup 4 and esbuild.** This does not convert `import source` for runtimes without native support, which is a goal.
- **The conversion in a plugin outside Rolldown, for example a TypeScript plugin.** The plugin API of this work is enough for such a plugin: a `load` hook that gets `phase: 'source'` can return the code of a strategy (principle 7). Rolldown does the conversion in its builtin loader for these reasons:
  - `import source` is standard syntax, so a build with no plugins must give a working output for it. Rolldown does the same for other standard code, for example a JSON import. Without the builtin loader, Rolldown cannot load the `.wasm` file of a source module, and the build fails.
  - Each tool on top of Rolldown, for example Vite in build mode, gets the same conversion and does not need its own plugin.
  - The builtin loader is Rust code, so a source module costs no call into JavaScript. `builtin:asset-module` and `builtin:copy-module` load their module types in the same way.
  - The P0 target asks for a built-in conversion (see [Target items](#target-items)).

  A user plugin can still load the source module in its own way, because the builtin `load` hook has `order: 'post'` (principle 7).

- **The phase as a module id query that the resolver adds (`foo.wasm?source`).** A user plugin can produce such an id itself. Rolldown adds its marker after resolution, and the flag of `ModuleId` is the source of truth (principle 7). So the resolver and `resolveId` hooks see the specifier as written. A specifier can still contain `?phase=source`, but the query then has no meaning: `import x from './a.wasm?phase=source'` is a normal module whose file `a.wasm?phase=source` does not exist, so the build fails with `UNLOADABLE_DEPENDENCY`. An external keeps the query as written. An earlier version read the marker from any id string, so this import gave the `WebAssembly.Module`, and an external lost the query in the output.
- **`?source` as the marker.** It is shorter, and plugins get the phase from `phase`, not from the query. But the module loader compares id strings, so each marker is a query that Rolldown reserves. A later phase with its own module would reserve one more query, and each one can have the same text as a query that a user or a tool writes. Vite already writes `./a.wasm?source` for `import source x from './a.wasm'` ([vitejs/vite#22675](https://github.com/vitejs/vite/pull/22675)), so that module and a Rolldown source module of one file could get the same id. `phase=source` reserves only the key `phase` for all phases, and it has the same `key=value` form as `attributes=`.
- **Treat any module that a plugin resolves for a source import as "the module whose default export is the source".** A plugin that does not know about phases resolves `./a.js` as usual. Rolldown would then bind the `default` export, which is the old miscompilation. So only `.wasm` files get a derived source module.
- **Check the strategy and the output format in the module loader, before the `load` hooks.** The module loader has the span of the import, so the error is easy to report there. But the check would also stop a user plugin that loads the derived module itself in such a format (principle 7). So the builtin `load` hook checks it, and the module loader only reports its error at the import.
- **Emit the asset at generate time and change the external path there.** The builtin plugin emits the asset in `load` and gives an external placeholder id. `render_chunk` replaces it with the relative path, as the copy module plugin does. This needs no change to the generate stage.

## Target items

This section records how the items of the P0 target "Support Source Phase Imports" map to this work.

- "Source Phase Imports support in Rolldown, including WebAssembly modules": done.
- "Source Phase Imports support in Vite's dev and build modes, verified on Node.js, browsers and Cloudflare Workers (with the Cloudflare Vite plugin)": not in this repository. Vite can select a strategy for each environment with `experimental.wasmSourcePhase`. Vite dev mode does not bundle, so Vite needs its own transform for `import source` in dev.
- "Built-in conversion of `import source` for runtimes without native support": the `fetch` and `fs` strategies, and `default-import` for runtimes and tools that support only a default import of a `.wasm` file. The `default-import` output does not run in this repository: the snapshot `wasm_default_import` shows the output only.
- "Plugin API support for import phases, designed with Rollup maintainers": `phase` in `load` and `transform`, and `importerPhase` in the resolve hooks, see principle 7. The resolve hooks get no phase of the import being resolved, the same as in Rollup 4.69.0. The design follows the suggestion of Lukas Taegert in [rollup#6011](https://github.com/rollup/rollup/issues/6011), but it is not agreed with the Rollup maintainers yet.
- "test262 conformance tests": the `test262_source_phase_imports` suite and the source phase tests in `test262_module_code`. test262 has 253 tests with the `source-phase-imports` feature. The runner skips the 8 tests in `built-ins/AbstractModuleSource`, because they check an engine intrinsic. 221 of the other 245 tests pass. The 24 other tests:
  - 23 tests need script code (`with`, or `var smoosh; function smoosh() {}`). Rolldown parses every input as module code, so these tests are not applicable to a bundler.
  - 1 test, `staging/source-phase-imports/import-source-source-text-module.js`, is marked below.

### **Unreasonable**: pass `staging/source-phase-imports/import-source-source-text-module.js`

- **Quote:** "pass all applicable test262 source phase tests"
- **Reason:** The test does `import('./modules-import-source_FIXTURE.js')`, and that fixture has `import source x from './modules-simple_FIXTURE.js'`, a static source import of a JavaScript module. The test expects the dynamic import to reject with a `SyntaxError` at runtime. A bundler links the whole graph at build time. To pass, Rolldown must defer a certain link error to runtime, but only when the module is in a dynamically imported part of the graph. Rolldown does not do this for any link error: the test262 tests with a `MISSING_EXPORT` in a dynamically imported module are known failures for the same reason.
- **What the code does:** `check_source_phase_importee` in `crates/rolldown/src/module_loader/source_phase.rs` reports `NON_EXTERNAL_SOURCE_PHASE_IMPORT` as an error for a static source import of a JavaScript module.
- **Test:** the `js_module` fixture in `crates/rolldown/tests/rolldown/topics/source_phase_imports/`, and the known failure entry in `crates/rolldown/tests/test262_failures.json`.

## Unresolved Questions

- **The option name and values.** `experimental.wasmSourcePhase` is experimental. Vite may want a strategy for each environment, or a function. The name says `wasm` because only WebAssembly modules have a source today: JavaScript module sources are still a proposal (see below). After stabilization, the plan is a flat `output.wasmSourcePhase`: the strategy decides how the output code gets the `WebAssembly.Module`, and the built-in plugin already reads `output.format`.
- **Is `default-import` still necessary?** Cloudflare Workers run the `preserve` output natively ([cloudflare/workerd#5075](https://github.com/cloudflare/workerd/pull/5075), merged 2025-09-18). No known current runtime needs the default import. A toolchain that bundles a workerd release without that change may need it. Rolldown can keep the value, or remove it while the option is experimental.
- **`import.source()` of a bundled `.wasm` file with `preserve`.** It becomes a dynamic import of a small chunk, `import('./a.js').then((m) => m.default)`. `import.source('./assets/a-[hash].wasm')` is shorter, but the import path of an asset is known only at render time.
- **The dynamic import of a source module in the same chunk** renders `Promise.resolve().then(() => ns).then((m) => m.default)` and keeps a namespace object. A direct `Promise.resolve(source)` needs the link stage to know that only `default` is read.
- **Merge the source imports of one external.** A re-exported source import keeps its own symbol, so `import source wasm from 'ext'` in one module and `import source wasm from 'ext'; export { wasm }` in another render two `import source` declarations (the fixture `external`). Both bindings get the same `ModuleSource` object, so one declaration can serve both.
- **`INEFFECTIVE_DYNAMIC_IMPORT`** shows the derived id (`a.wasm?phase=source`) when a file has a static and a dynamic source import.
- **JavaScript module sources** ([proposal-esm-phase-imports](https://github.com/tc39/proposal-esm-phase-imports)) will give JavaScript modules a `ModuleSource`. Then `NON_EXTERNAL_SOURCE_PHASE_IMPORT` for JavaScript modules must change.
- **The phase in the plugin API.** Rollup may add the phase to `resolveId`, `load` and `this.load()` ([rollup#6011](https://github.com/rollup/rollup/issues/6011)) in a different shape, for example with other field names. Then Rolldown must change its fields to match. The value `'source'` is the same as in the Rollup AST.

## Related

- [implementation.md](./implementation.md) — the machinery that realizes this
- [module-id](../module-id/implementation.md) — the derived `?phase=source` id
- [plugin-asset-module](../plugin-asset-module/implementation.md) — the same pattern of an emitted asset with a placeholder
- `docs/in-depth/source-phase-imports.md` — the user documentation
