# External Modules

An external import stays in the bundle for the runtime to resolve. This is useful in a Node application that loads a separately installed package or a library that shares a dependency with its consumer.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/server.ts',
  platform: 'node',
  external: ['better-sqlite3'],
  output: { file: 'dist/server.mjs' },
});
```

An `import Database from 'better-sqlite3'` in the entry stays a package import. Install the dependency wherever the server runs. For a browser ESM build, the browser needs a URL or an import map for each bare external specifier.

## Match package subpaths

A string matches an exact ID. To externalize a package and its subpaths, match the package boundary, for example `/^react(?:\/|$)/`. This includes `react/jsx-runtime` and leaves `react-dom` alone.

Rolldown checks [`external`](/reference/InputOptions.external) first against the specifier as written. A match here skips plugins and file resolution. Otherwise plugins can handle the import, and Rolldown checks the resolved ID again. Match package names on the first pass to keep portable specifiers in the output. Matching a path under `node_modules` on the second pass can embed a machine-specific path.

## Keep or rewrite a path

A `resolveId` hook can externalize its own resolved ID.

```js
resolveId(source) {
  if (source === 'notes-runtime') {
    const id = 'https://cdn.example.com/notes/runtime.js';
    return { id, external: true };
  }
}
```

HTTP, HTTPS, and protocol-relative URLs are external by default. A supported `data:` URL can be bundled. For filesystem externals, [`makeAbsoluteExternalsRelative`](/reference/InputOptions.makeAbsoluteExternalsRelative) controls whether an absolute ID is rendered relative to the output chunk. A plugin can override this for one ID with [`external: 'relative'`](/reference/Interface.PartialResolvedId#external) or `'absolute'`. With `"absolute"`, Rolldown keeps the absolute ID as-is. With `"relative"`, Rolldown always converts it to a relative path using the same rule as [`makeAbsoluteExternalsRelative: true`](/reference/InputOptions.makeAbsoluteExternalsRelative#true): the base is the common parent directory of all entry points, adjusted for the chunk's subdirectory, and `output.dir` and `output.file` are not taken into account.

## <span id="keep-side-effect-imports">Remove external imports completely</span> {#remove-external-imports-completely}

An unused binding from `import { format } from 'note-format'` can disappear while `import 'note-format'` stays, because the package may run setup code on load.
Rolldown leaves export validation to the runtime. Once the unused binding is gone, a missing `format` export no longer throws.

If evaluating `note-format` can be skipped safely, mark it as side-effect-free.

```js
export default {
  input: 'src/main.js',
  external: ['note-format'],
  treeshake: {
    moduleSideEffects: [
      {
        test: /^note-format$/,
        external: true,
        sideEffects: false,
      },
    ],
  },
};
```

When none of its exports are used, the whole import disappears. If an export is used, the dependency stays external.

[`treeshake.moduleSideEffects: 'no-external'`](/reference/InputOptions.treeshake#modulesideeffects) applies this assumption to **all** externals. It also marks bundled modules as having side effects, overriding the normal package and code analysis used to decide module side effects. To keep the usual analysis for bundled modules, use `[{ external: true, sideEffects: false }]` instead. Check for side-effect-only imports such as polyfills before applying either broad rule. [How tree shaking works](./dead-code-elimination)
