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

Rolldown supports source phase imports of [external modules](./external-modules.md), which are kept as they are. For a source phase import of any other module, Rolldown reports `NON_EXTERNAL_SOURCE_PHASE_IMPORT`, as for [JavaScript modules](#javascript-modules).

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
