# Bundling CommonJS

Import a CommonJS helper from a TypeScript entry.

```js [src/slug.cjs]
module.exports = (title) => {
  return title.trim().toLowerCase().replaceAll(' ', '-');
};
```

```ts [src/main.ts]
import slug from './slug.cjs';

console.log(slug('Meeting Notes'));
```

The bundle prints `meeting-notes`. A bundled `require()` runs a module on the first call and reuses its exports on later calls.

## Requiring an external package {#require-external-modules}

An external `require()` still needs a runtime that can load the dependency. For Node ESM output, set [`platform: 'node'`](/reference/InputOptions.platform) so Rolldown can use Node’s `createRequire`. If you want ES imports in the output, give the [ESM external require plugin](/builtin-plugins/esm-external-require) the packages to convert. An ES import can select a different package entry and run it earlier than the original `require()`.

### Supply a require function

For browser builds with known `require()` calls, use [`transform.inject`](/reference/InputOptions.transform#inject) to supply a shim.
This shim maps `require('node:crypto').randomUUID()` to the browser’s `crypto.randomUUID()`.

```js [rolldown.config.mjs]
import { fileURLToPath } from 'node:url';

const shimUrl = new URL('./require-shim.mjs', import.meta.url);
const requireShim = fileURLToPath(shimUrl);

export default {
  input: 'src/main.cjs',
  platform: 'browser',
  transform: {
    inject: { require: requireShim },
  },
  output: { file: 'dist/main.mjs' },
};
```

```js [require-shim.mjs]
export default function requireBuiltin(id) {
  if (id === 'node:crypto') return { randomUUID };
  throw new Error('Unsupported dependency: ' + id);
}

function randomUUID() {
  return globalThis.crypto.randomUUID();
}
```

For a runtime that exposes `node:path` through ES imports, set `platform: 'neutral'` and `external: ['node:path']`.
Point the same `transform.inject.require` mapping at a shim that returns the imported module to the caller.

```js [require-shim.mjs]
import path from 'node:path';

export default function requireBuiltin(id) {
  if (id === 'node:path') return path;
  throw new Error('Unsupported dependency: ' + id);
}
```

## CommonJS path variables in ES module output {#commonjs-path-variables-in-esm-output}

In Node ESM output, `__filename` and `__dirname` inside bundled CommonJS code refer to the emitted chunk. Ship any neighboring data file at the corresponding output location. These bindings use `import.meta.filename` and `import.meta.dirname` and require a Node runtime that provides them.

## Default imports from compiled CommonJS {#ambiguous-default-import-from-cjs-modules}

When the importing file is explicitly ESM, Rolldown follows Node’s interpretation and gives the default import the entire `module.exports` value.
CommonJS can assign any value to `module.exports`, including a function or an object that has a `default` property.

Transpilers such as Babel can write the original default export to `exports.default` and set `__esModule: true`.
A transpiled consumer recognizes the marker and unwraps `default`.

```js [compiled.cjs]
Object.defineProperty(exports, '__esModule', { value: true });
exports.default = 'notes';
```

Build an entry containing `import value from './compiled.cjs'; console.log(value)`.
Rolldown uses the importer’s module format to distinguish a Node ES module from a consumer of transpiled CommonJS.

| Importing file                                                       | Value logged                                                            |
| -------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| `main.mjs`, `main.mts`, or `main.js` in a `"type": "module"` package | `{ default: 'notes' }`, as when running the ES module directly in Node. |
| `main.js` in a package with no `type` field                          | `'notes'`, the transpiler’s default export.                             |

In the transpiler case, unwrapping requires a truthy `__esModule` and an **own** `default` property.
A package that sets only the marker still imports as `module.exports`.
Dynamic imports from `.cjs`, `.cts`, or a `"type": "commonjs"` package also use the Node interpretation.

### Publishing a library {#recommendations-for-library-authors}

Publish the ES module directly when possible. If you also ship CommonJS, prefer named exports so consumers can import the same names from either format. Try the `import` and `require` entry points as consumers would. [Building a Library](/guide/libraries)

### Consuming a compiled dependency {#recommendations-for-library-users}

If a default import has an unexpected `default` property, check the dependency’s CommonJS entry for the marker and test how your entry is classified. [publint’s CommonJS default-export rule](https://publint.dev/rules#cjs_with_esmodule_default_export) can flag this packaging pattern.

For the dependency above, this adapter reads the string under either interpretation. Use it at the dependency boundary when you know what the package exports.

```js
import raw from './compiled.cjs';

const isObject = raw !== null && typeof raw === 'object';
const marked = isObject && raw.__esModule;
const unwrap = marked && Object.hasOwn(raw, 'default');
const value = unwrap ? raw.default : raw;
console.log(value);
```

If the dependency declares the default import as a string, TypeScript can reject the object branch with `TS2339`. In a TypeScript adapter, import the value as `imported` and set `const raw = imported as string | { __esModule?: boolean, default: string }`.

If the ambiguous import is inside a dependency, report the two observed values to its author. A local dependency patch can apply the adapter until a fix ships.

## UMD dependencies on pages with AMD

A bundled UMD dependency that checks `define.amd` takes its CommonJS branch even if the page loads an AMD loader.
Rolldown hides the page’s `define` from code inside the CommonJS wrapper.

## Legacy CommonJS syntax

If a legacy `.js` file relies on syntax allowed only in sloppy mode, use the `.cjs` extension to identify it as CommonJS.
