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

Rolldown checks `external` first against the specifier as written. A match here skips plugins and file resolution. Otherwise plugins can handle the import, and Rolldown checks the resolved ID again. Match package names on the first pass to keep portable specifiers in the output. Matching a path under `node_modules` on the second pass can embed a machine-specific path.

## Keep or rewrite a path

A `resolveId` hook can externalize its own resolved ID.

```js
resolveId(source) {
  if (source === 'notes-runtime') {
    return { id: 'https://cdn.example.com/notes/runtime.js', external: true };
  }
}
```

HTTP, HTTPS, and protocol-relative URLs are external by default. A supported `data:` URL can be bundled. For filesystem externals, [`makeAbsoluteExternalsRelative`](/reference/InputOptions.makeAbsoluteExternalsRelative) controls whether an absolute ID is rendered relative to the output chunk. A plugin can override this for one ID with `external: 'relative'` or `'absolute'`.

## Keep side-effect imports

Rolldown removes unused bindings from an external import. If none remain, the bare `import 'package'` can still run initialization code. The entire statement can disappear when the module is marked side-effect-free. [Tree Shaking](./dead-code-elimination)
