# Bundling CommonJS

Import a CommonJS helper directly from a TypeScript entry.

```js [src/slug.cjs]
module.exports = (title) => title.trim().toLowerCase().replaceAll(' ', '-');
```

```ts [src/main.ts]
import slug from './slug.cjs';

console.log(slug('Meeting Notes'));
```

The bundle prints `meeting-notes`. A bundled `require()` runs a module on the first call and reuses its exports on later calls. Requiring the same bundled ES module twice also returns the same object in Rolldown 1.4.

## Requiring an external package {#require-external-modules}

If the runtime reports a missing `require`, check the dependency named in the error. For Node ESM output, set `platform: 'node'` so Rolldown can use Node’s `createRequire`. For a runtime without `require`, bundle the dependency or convert selected externals with the [ESM external require plugin](/builtin-plugins/esm-external-require).

In Node ESM output, bundled CommonJS modules that use `__filename` or `__dirname` receive paths to the emitted chunk containing their code. If a module reads a neighboring data file, ship that file at the expected output location. These bindings use `import.meta.filename` and `import.meta.dirname` and require a Node runtime that provides them.

## Default imports from compiled CommonJS {#ambiguous-default-import-from-cjs-modules}

Some transpilers write `exports.default` and mark the module with `__esModule: true`. Node gives an ES module’s default import the entire `module.exports` object. Transpilers often unwrap its `default` property. The difference is visible with this file.

```js [compiled.cjs]
Object.defineProperty(exports, '__esModule', { value: true });
exports.default = 'notes';
```

Try `import value from './compiled.cjs'; console.log(value)` in each entry.

| Importing file                                                       | Value logged                                                     |
| -------------------------------------------------------------------- | ---------------------------------------------------------------- |
| `main.mjs`, `main.mts`, or `main.js` in a `"type": "module"` package | An object with a `default` property containing `'notes'`.        |
| `main.js` in a package with no `type` field                          | The string `'notes'`. Rolldown unwraps the transpiler’s default. |

Unwrapping requires both `__esModule: true` and an own `default` property. Otherwise the default import gets `module.exports`. Dynamic imports from explicitly CommonJS files or packages also use the Node interpretation.

For a library that you control, named exports avoid this ambiguity. If a legacy `.js` file depends on sloppy-mode syntax, use a `.cjs` extension to identify it as CommonJS.
