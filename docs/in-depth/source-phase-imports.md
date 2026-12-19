# Source Phase Imports

[Source phase imports](https://github.com/tc39/proposal-source-phase-imports) import the _source_ of a module without evaluating it. For a WebAssembly file, the source is a compiled [`WebAssembly.Module`](https://developer.mozilla.org/en-US/docs/WebAssembly/Reference/JavaScript_interface/Module), which you can instantiate as many times as you like, with any imports:

```js
import source addModule from './add.wasm';

const { exports } = await WebAssembly.instantiate(addModule, {/* imports */});
console.log(exports.add(1, 2));

// The dynamic form returns a promise for the source.
const lazyModule = await import.source('./lazy.wasm');
```

This is the standard way to load WebAssembly across Node.js, browsers and Cloudflare Workers, replacing tool-specific imports such as `?init`.

Rolldown supports source phase imports of:

- **WebAssembly files** (`.wasm`) that are part of the bundle.
- **External modules**, which are kept as they are.

## WebAssembly Files

When you import a `.wasm` file in the source phase, Rolldown emits the file as an asset (named with [`output.assetFileNames`](/reference/OutputOptions.assetFileNames)) and generates code that gives you the `WebAssembly.Module`. How that code gets the module depends on what the target runtime supports, and is controlled by [`experimental.wasmSourcePhase`](/reference/InputOptions.experimental#wasmsourcephase):

| Value            | Output                                                                              | Use it for                                                                                                                                                                             |
| ---------------- | ----------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `preserve`       | `import source addModule from './assets/add-[hash].wasm'`                           | Runtimes that support source phase imports natively, such as recent Node.js versions and Cloudflare Workers (`import.source()` requires a compatibility date of `2026-11-17` or later) |
| `default-import` | `import addModule from './assets/add-[hash].wasm'`                                  | Runtimes and tools that support only a default import of a `.wasm` file                                                                                                                |
| `fetch`          | `fetch(url)` with `WebAssembly.compileStreaming` and `WebAssembly.compile` fallback | Browsers                                                                                                                                                                               |
| `fs`             | `new WebAssembly.Module(readFileSync(url), compileOptions)` with `node:fs`          | Node.js versions without native support                                                                                                                                                |

Both `fetch` and `fs` pass `{ builtins: ['js-string'], importedStringConstants: 'wasm:js/string-constants' }` as compile options to enable [JS string builtins](https://github.com/WebAssembly/js-string-builtins) and imported string constants, matching native `import source`. Runtimes that do not support compile options ignore the extra argument.

The default depends on [`platform`](/reference/InputOptions.platform): `fetch` for `browser`, `fs` for `node`, and `preserve` for `neutral`.

::: tip Building for Node.js
`platform` is `browser` by default for every output format except `cjs`. So an `esm` build gets the `fetch` strategy, and its output fails on Node.js, because Node.js cannot `fetch` a `file:` URL. For an `esm` build that runs on Node.js, set `platform: 'node'`, or set `experimental.wasmSourcePhase` yourself.
:::

```js
// rolldown.config.js
export default {
  input: 'src/index.js',
  platform: 'node',
  experimental: {
    // The target Node.js version can load `import source` natively.
    wasmSourcePhase: 'preserve',
  },
};
```

Some things to keep in mind:

- Outside the `esm` output format, `fetch` does not work, because it uses top-level await. `preserve` and `default-import` do not work either, because they need an `import` declaration. For these combinations, Rolldown reports a `SOURCE_PHASE_FORMAT_UNSUPPORTED` error. A [plugin](#plugins) that loads the source itself does not have these limits.
- `fs` works in every output format, but its default [file URL](/apis/plugin-api/file-urls) needs `import.meta.url`, which Rolldown can replace only in CommonJS output for Node.js. In other formats, give the URL with a [`resolveFileUrl`](/reference/Interface.Plugin#resolvefileurl) hook. Without such a hook, Rolldown warns with `EMPTY_IMPORT_META`, and the output fails at runtime.
- `fetch` uses `WebAssembly.compileStreaming` when the runtime supports it and the server sends the `application/wasm` MIME type. Otherwise, it falls back to `response.arrayBuffer()` and `WebAssembly.compile`. Serving `.wasm` files with `Content-Type: application/wasm` is still recommended so browsers can compile while downloading.
- A source phase import of a bundled file has no side effects. If nothing reads the imported source, Rolldown removes the generated code, also when a [plugin](#plugins) loads the source without `moduleSideEffects: false`. The `.wasm` asset is still emitted. With `treeshake: false`, an unused source phase import stays, also a bare `import.source()` call.
- Rolldown checks that each bundled `.wasm` file starts with the header of a WebAssembly module: the magic number `\0asm` and the version 1. A wrong header is a build error, also when tree shaking removes the import, because a native source phase import compiles the file before any module runs. Rolldown does not validate the rest of the file, so an unused file with a correct header and a broken body gives no error. A [plugin](#plugins) that loads the source itself skips this check.
- A source phase import and a regular import of the same file are different modules. Internally, the module that holds the source has the id `<path>?phase=source`. With [`experimental.importAttributes`](/reference/InputOptions.experimental#importattributes), the attributes come after it (`<path>?phase=source&attributes=...`). See [Plugins](#plugins) for what plugins see.

## External Modules

A source phase import of an [external module](./external-modules.md) stays in the output:

```js
// input, with `external: ['wasm-pkg/add.wasm']`
import source addModule from 'wasm-pkg/add.wasm';
const load = () => import.source('wasm-pkg/add.wasm');

// output
import source addModule from 'wasm-pkg/add.wasm';
const load = () => import.source('wasm-pkg/add.wasm');
```

The static form needs the `esm` output format, because other formats cannot express it. Rolldown reports a `SOURCE_PHASE_FORMAT_UNSUPPORTED` error otherwise. `import.source()` is an expression, so it is kept in every format.

A source phase import never evaluates the external. Rolldown does not add an `import 'wasm-pkg/add.wasm'` statement for it, even if the source is unused. An unused source phase import of an external stays as `import source`, as Rollup keeps `import 'ext'` for it. It is removed only when the external has no side effects (for example with [`treeshake.moduleSideEffects: false`](/reference/InputOptions.treeshake#modulesideeffects)) and tree shaking is on.

The import attributes of the external are kept as for its other imports, also without [`experimental.importAttributes`](/reference/InputOptions.experimental#importattributes): in the `with` clause of `import source`, and in the options of `import.source()` (`import.source('ext', { with: { type: 'wasm' } })`). The ECMA-262 text of the proposal allows both forms, but that text is not merged yet, and Node.js 24 and 26 cannot parse them.

## JavaScript Modules

JavaScript modules have no source representation, so the specification makes a source phase import of one fail with a `SyntaxError`. Rolldown follows that:

- A static `import source x from './dep.js'` would make the whole module graph fail to link, so Rolldown reports a `NON_EXTERNAL_SOURCE_PHASE_IMPORT` error at build time.
- `import.source('./dep.js')` only fails when it runs, and the failure can be caught. Rolldown reports a `NON_EXTERNAL_SOURCE_PHASE_IMPORT` warning and replaces the call with `Promise.reject(new SyntaxError(...))`, so the behavior at runtime is the same as without bundling.

## Plugins

As in Rollup, the `resolveId` and `resolveDynamicImport` hooks do not receive the phase of an import. A source phase import and a regular import of the same specifier resolve to the same id. If that id is a `.wasm` file in the bundle, the source phase import then goes to a separate module with the id `<path>?phase=source`.

Plugins see the phase of a module as they see its [import attributes](./import-attributes.md):

- The `load` and `transform` hooks receive `phase: 'source'` for the module that holds the source, and `phase: 'evaluation'` for other modules (in the options of `load`, and in the `meta` of `transform`). Their `rawId` is the path without `?phase=source`, so read the file from it.
- The `resolveId` and `resolveDynamicImport` hooks receive `importerPhase: 'source'` when the importer is such a module, and `importerPhase: 'evaluation'` for other importers. Their `importerRawId` is the path without `?phase=source`.
- `this.load({ id: { rawId, phase: 'source' } })` loads the module that holds the source of `rawId`, and `this.resolve(source, { rawId, phase: 'source' })` resolves from it.
- `stringifyModuleId(rawId, attributes, phase)` and `parseModuleId(id)` from `rolldown/utils` build and split the id.

::: warning Avoid `?phase=source`
Only Rolldown sets the phase. A `?phase=source` query that you write in a specifier or return from `resolveId` is a normal query: `import x from './a.wasm?phase=source'` does not import the source.
:::

To load the source of a `.wasm` file in your own way, use a `load` hook:

```js
export default {
  name: 'load-wasm-source',
  load(id, { rawId, phase }) {
    if (phase === 'source' && rawId.endsWith('.wasm')) {
      // The generated module must have a `default` export that is the source.
      return `export default await loadWasmModule(${JSON.stringify(rawId)});`;
    }
  },
};
```

The built-in loader runs after user plugins, so your plugin can also support output formats that the built-in strategies do not support.

The built-in loader reads the file of `rawId` from disk. For a virtual module, such as `\0foo.wasm`, your plugin must also load the module when `phase` is `'source'`. Otherwise, the build fails with `UNLOADABLE_DEPENDENCY`.
