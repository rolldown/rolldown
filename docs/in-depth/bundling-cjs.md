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

## Requiring an external package

For Node ESM output, set `platform: 'node'`. Rolldown can use Node’s `createRequire` for remaining external requires. On other platforms the runtime must supply `require`, or you can convert selected dependencies with [the ESM external require plugin](/builtin-plugins/esm-external-require).

In Node ESM output, bundled CommonJS modules that use `__filename` or `__dirname` receive paths to the emitted chunk containing their code. If a module reads a neighboring data file, ship that file at the expected output location. These bindings use `import.meta.filename` and `import.meta.dirname` and require a Node runtime that provides them.

## Default imports from compiled CommonJS {#ambiguous-default-import-from-cjs-modules}

Some transpilers write `exports.default` and mark the module with `__esModule: true`. Node gives an ES module’s default import the entire `module.exports` object. Transpilers often unwrap its `default` property. The difference is visible with this file.

```js [compiled.cjs]
Object.defineProperty(exports, '__esModule', { value: true });
exports.default = 'notes';
```

An `.mjs` or `.mts` importer, or an importer in a `"type": "module"` package, receives the object with a `default` property. For dynamic imports the Node interpretation also applies in explicit CommonJS files or packages. In other cases Rolldown can unwrap the default when the marker is true and the object has its own `default` property. Without both, Rolldown uses `module.exports`.

For a library that you control, named exports avoid this ambiguity. If a legacy `.js` file depends on sloppy-mode syntax, use a `.cjs` extension to identify it as CommonJS.
