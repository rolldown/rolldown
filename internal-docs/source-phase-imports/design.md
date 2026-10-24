# Source Phase Imports — Design & Principles

## Summary

[Source phase imports](https://github.com/tc39/proposal-source-phase-imports) (`import source x from 'mod'` and `import.source('mod')`) give the _source_ of a module and do not evaluate it. For a `.wasm` file, the source is a `WebAssembly.Module`. A JavaScript module has no source: the spec throws a `SyntaxError`. Rolldown keeps source imports of external modules, bundles source imports of `.wasm` files, and reports source imports of JavaScript modules. Before this work, Rolldown read `import source x from 'm'` as `import x from 'm'` and silently bound the `default` export. For the machinery, see [implementation.md](./implementation.md).

## Design principles / Goals

1. **Never bind the evaluation phase by mistake.** A source import must give a source or fail. The old silent miscompilation is the bug this feature fixes.

2. **A source is a different module from the evaluation of the same file.** A bundled `.wasm` source import goes to a derived module, `<id>?rolldown-source`, whose `default` export is the `WebAssembly.Module`. This is the model of webpack and of the [Rollup discussion](https://github.com/rollup/rollup/issues/6011) ("the source phase … is effectively a new module"). The derived id keeps the source and the evaluation of one file apart in the module graph, in `this.getModuleInfo`, and in the plugin hooks. Lukas Taegert suggested the same for Rollup 5: put the phase into the internal module identifier, as for import attributes.

3. **The output gets the source in the way that its runtime supports.** The `experimental.wasmSourcePhase` option selects the strategy:

   | Strategy         | Output                                           | For                                                           |
   | ---------------- | ------------------------------------------------ | ------------------------------------------------------------- |
   | `preserve`       | `import source x from './assets/a-[hash].wasm'`  | runtimes with native support (tested on Node.js 24.12 and 26) |
   | `default-import` | `import x from './assets/a-[hash].wasm'`         | Cloudflare Workers without `new_module_registry`              |
   | `fetch`          | `await WebAssembly.compileStreaming(fetch(url))` | browsers                                                      |
   | `fs`             | `new WebAssembly.Module(readFileSync(url))`      | Node.js versions without native support                       |

   The default comes from `platform`: `browser` → `fetch`, `node` → `fs`, `neutral` → `preserve`. Not all supported Node.js versions have source phase imports (`engines` allows Node.js 20), so `node` does not default to `preserve`. Outside the `esm` format, only `fs` works, and only in `cjs` with `platform: 'node'`: it needs `import.meta.url`, which Rolldown polyfills only there. `fetch` needs top-level await, and the other two need an `import` declaration. These limits apply to the builtin loader only (see principle 7).

4. **An external keeps its phase.** `import source x from 'ext'` and `import.source('ext')` stay as they are. The static form needs the `esm` format: other formats have no syntax for it, so Rolldown reports `SOURCE_PHASE_FORMAT_UNSUPPORTED` (the Rollup code). `import.source()` is an expression, so it stays in every format. A source import and an evaluation import of the same external are separate bindings, and a source import never adds `import 'ext'` for side effects. With import attributes, the `with` clause of `import source` and the options of `import.source()` carry the attributes of the external, as for `import()`. The ECMA-262 text of the proposal allows both forms. That text is not merged yet, and Node.js 24 and 26 do not parse them.

5. **Report errors at build time when the program can never run, and keep runtime errors at runtime.**
   - A static `import source` of a JavaScript module is a link error, so the graph that contains it never runs. Rolldown reports `NON_EXTERNAL_SOURCE_PHASE_IMPORT` as an error. Rolldown reports other link errors (`MISSING_EXPORT`) in the same way.
   - `import.source('./a.js')` rejects only when it runs, and code can catch that (feature detection). Rolldown warns with the same code and renders `Promise.reject(new SyntaxError(...))`, so the runtime behavior stays the same. The rejection uses the global `SyntaxError`: a local binding with that name gets a new name. **Rollup is different here:** Rollup 4 reports an error for every non-external source import, because it supports externals only.

6. **A source import of a bundled module has no side effects. A source import of an external follows the side effects of the external, as in Rollup.** Rollup 4.69.0 keeps an unused source import of an external as `import 'ext'`, also when the importer is reached only through an unused binding, and removes it when the external is side-effect free. Rolldown keeps and removes it in the same cases, but it keeps the import as `import source x from 'ext'`, so the external is not evaluated. The minifier keeps the imports of a chunk with such an import (`dce-only` and `minify: true`), because oxc removes an unused `import source`. Tree shaking removes an unused source import of a bundled module. The spec fetches and compiles the importee at link time, but a bundler cannot keep that without loading code that nobody reads. The `.wasm` asset of an unused bundled source import is still emitted, as for the `asset` module type. The rule also applies to a derived module that a user `load` hook loads without `moduleSideEffects: false`, for `import source` and for `import.source()`, and for ESM and CommonJS output of the hook: the code of a derived module runs only when code reads the source. With `treeshake: false`, every unused source import stays, also a bare `import.source()` call and an import of a side-effect-free external: the output keeps `import source x from 'ext'`, and the code of a derived module. Then the output fails for an invalid `.wasm` file, as the spec does.

7. **Plugins see the phase only through the derived id.** The `resolveId` and `resolveDynamicImport` hooks get no phase, as in Rollup 4: a source import and an evaluation import of one specifier resolve once, to the same id. The `load` and `transform` hooks see the derived id `<id>?rolldown-source`. With import attributes, the attributes come after the marker, and the raw id ends with it. The builtin loader runs after user plugins (`order: 'post'`), so a plugin can load a source in its own way, also in an output format that no builtin strategy supports.

## Rejected alternatives

- **`phase: 'evaluation' | 'source'` in the options of `resolveId` and `resolveDynamicImport`.** The Rollup maintainers suggested to expose the phase "everywhere we currently expose import attributes" ([rollup#6011](https://github.com/rollup/rollup/issues/6011)), and an earlier version of this work did that. Rollup 4.69.0 sends no phase, so Rolldown does the same until Rollup adds it. The cost: a plugin cannot make only the source imports of a specifier external, and it cannot resolve the two phases to different ids.
- **Rollup's output for an unused source import of an external, `import 'ext'`.** It evaluates the external, which a source import never does. For a `.wasm` file, it instantiates the module. Rolldown keeps the import in the same cases, but in the source phase.
- **Externals only, like Rollup 4 and esbuild.** This does not convert `import source` for runtimes without native support, which is a goal.
- **The phase as a module id query that the resolver adds (`foo.wasm?source`).** A user plugin can produce such an id itself. The `rolldown-source` marker is Rolldown's and is added after resolution, so the resolver and `resolveId` hooks see the specifier as written. A specifier can still contain the marker itself: `import x from './a.wasm?rolldown-source'` resolves to the id of the derived module, so `x` is the `WebAssembly.Module`. This gives the real `default` export of that module, not a wrong binding, and the long name makes it unlikely by accident. So Rolldown does not reserve the marker.
- **Treat any module that a plugin resolves for a source import as "the module whose default export is the source".** A plugin that does not know about phases resolves `./a.js` as usual. Rolldown would then bind the `default` export, which is the old miscompilation. So only `.wasm` files get a derived source module.
- **Check the strategy and the output format in the module loader, before the `load` hooks.** The module loader has the span of the import, so the error is easy to report there. But the check would also stop a user plugin that loads the derived module itself in such a format (principle 7). So the builtin `load` hook checks it, and the module loader only reports its error at the import.
- **Emit the asset at generate time and change the external path there.** The builtin plugin emits the asset in `load` and gives an external placeholder id. `render_chunk` replaces it with the relative path, as the copy module plugin does. This needs no change to the generate stage.

## Target items

This section records how the items of the P0 target "Support Source Phase Imports" map to this work.

- "Source Phase Imports support in Rolldown, including WebAssembly modules": done.
- "Source Phase Imports support in Vite's dev and build modes, verified on Node.js, browsers and Cloudflare Workers (with the Cloudflare Vite plugin)": not in this repository. Vite can select a strategy for each environment with `experimental.wasmSourcePhase`. Vite dev mode does not bundle, so Vite needs its own transform for `import source` in dev.
- "Built-in conversion of `import source` for runtimes without native support": the `default-import`, `fetch` and `fs` strategies. The `default-import` output is not tested on Workers in this repository: the snapshot `wasm_default_import` shows the output only.
- "Plugin API support for import phases, designed with Rollup maintainers": the derived id `<id>?rolldown-source` in `load` and `transform`, see principle 7. The resolve hooks get no phase, the same as in Rollup 4.69.0. The design is not agreed with the Rollup maintainers yet.
- "test262 conformance tests": the `test262_source_phase_imports` suite and the source phase tests in `test262_module_code`. 221 of 245 tests pass. The 24 other tests:
  - 23 tests need script code (`with`, or `var smoosh; function smoosh() {}`). Rolldown parses every input as module code, so these tests are not applicable to a bundler.
  - 1 test, `staging/source-phase-imports/import-source-source-text-module.js`, is marked below.

### **Unreasonable**: pass `staging/source-phase-imports/import-source-source-text-module.js`

- **Quote:** "pass all applicable test262 source phase tests"
- **Reason:** The test does `import('./modules-import-source_FIXTURE.js')`, and that fixture has `import source x from './modules-simple_FIXTURE.js'`, a static source import of a JavaScript module. The test expects the dynamic import to reject with a `SyntaxError` at runtime. A bundler links the whole graph at build time. To pass, Rolldown must defer a certain link error to runtime, but only when the module is in a dynamically imported part of the graph. Rolldown does not do this for any link error: the test262 tests with a `MISSING_EXPORT` in a dynamically imported module are known failures for the same reason.
- **What the code does:** `check_source_phase_importee` in `crates/rolldown/src/module_loader/source_phase.rs` reports `NON_EXTERNAL_SOURCE_PHASE_IMPORT` as an error for a static source import of a JavaScript module.
- **Test:** the `js_module` fixture in `crates/rolldown/tests/rolldown/topics/source_phase_imports/`, and the known failure entry in `crates/rolldown/tests/test262_failures.json`.

## Unresolved Questions

- **The option name and values.** `experimental.wasmSourcePhase` is experimental. Vite may want a strategy for each environment, or a function.
- **`import.source()` of a bundled `.wasm` file with `preserve`.** It becomes a dynamic import of a small chunk, `import('./a.js').then((m) => m.default)`. `import.source('./assets/a-[hash].wasm')` is shorter, but the import path of an asset is known only at render time.
- **The dynamic import of a source module in the same chunk** renders `Promise.resolve().then(() => ns).then((m) => m.default)` and keeps a namespace object. A direct `Promise.resolve(source)` needs the link stage to know that only `default` is read.
- **`INEFFECTIVE_DYNAMIC_IMPORT`** shows the derived id (`a.wasm?rolldown-source`) when a file has a static and a dynamic source import.
- **JavaScript module sources** ([proposal-esm-phase-imports](https://github.com/tc39/proposal-esm-phase-imports)) will give JavaScript modules a `ModuleSource`. Then `NON_EXTERNAL_SOURCE_PHASE_IMPORT` for JavaScript modules must change.
- **The phase in the plugin API.** Rollup may add the phase to `resolveId`, `load` and `this.load()` ([rollup#6011](https://github.com/rollup/rollup/issues/6011)). Then Rolldown can add it in the same shape. Now Rolldown plugins see only the derived id.

## Related

- [implementation.md](./implementation.md) — the machinery that realizes this
- [module-id](../module-id/implementation.md) — the derived `?rolldown-source` id
- [plugin-asset-module](../plugin-asset-module/implementation.md) — the same pattern of an emitted asset with a placeholder
- `docs/in-depth/source-phase-imports.md` — the user documentation
