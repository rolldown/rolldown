# Bundling CommonJS

Rolldown bundles ES modules and CommonJS in the same graph. You can import an existing CommonJS helper from a TypeScript entry without a conversion plugin.

```js [src/slug.cjs]
module.exports = (title) => title.trim().toLowerCase().replaceAll(' ', '-');
```

```ts [src/main.ts]
import slug from './slug.cjs';

console.log(slug('Meeting Notes'));
```

The bundle prints `meeting-notes`. A bundled `require()` evaluates the module when the call first runs. Later calls reuse its exports. This preserves conditional initialization in CommonJS modules.

## Requiring an external package {#require-external-modules}

If the bundle reports that its environment doesn’t expose `require`, check which dependency the error names. A bundled CommonJS module gets a wrapper; an **external** `require()` still needs a runtime that can load it.

For Node ESM output, set `platform: 'node'`. Rolldown can use Node’s `createRequire` for remaining external requires. On other platforms the runtime must supply `require`, or you can convert selected dependencies with [the ESM external require plugin](/builtin-plugins/esm-external-require).

In Node ESM output, bundled CommonJS modules that use `__filename` or `__dirname` receive paths to the emitted chunk containing their code. If a module reads a neighboring data file, ship that file at the expected output location. These bindings use `import.meta.filename` and `import.meta.dirname` and require a Node runtime that provides them.

## Default imports from compiled CommonJS {#ambiguous-default-import-from-cjs-modules}

Some transpilers write `exports.default` and mark the module with `__esModule: true`. Node gives an ES module’s default import the entire `module.exports` object. Transpilers often unwrap its `default` property. The difference is visible with this file.

```js [compiled.cjs]
Object.defineProperty(exports, '__esModule', { value: true });
exports.default = 'notes';
```

Try `import value from './compiled.cjs'; console.log(value)` in each of these entries. The same dependency exposes two different values.

| Importing file                                                       | Value logged                                                     |
| -------------------------------------------------------------------- | ---------------------------------------------------------------- |
| `main.mjs`, `main.mts`, or `main.js` in a `"type": "module"` package | An object with a `default` property containing `'notes'`.        |
| `main.js` in a package with no `type` field                          | The string `'notes'`. Rolldown unwraps the transpiler’s default. |

Unwrapping requires both `__esModule: true` and an own `default` property. Otherwise the default import gets `module.exports`. Dynamic imports from explicitly CommonJS files or packages also use the Node interpretation.

For a library that you control, named exports avoid this ambiguity. If a legacy `.js` file depends on sloppy-mode syntax, use a `.cjs` extension to identify it as CommonJS.
