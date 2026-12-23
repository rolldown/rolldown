# Writing a Plugin

A plugin is an object with a `name` and hooks.
The plugin below adds a virtual module that exports a label set in the Rolldown config.

## Create a virtual module {#virtual-modules}

```js [build-label.mjs]
export function buildLabel(label) {
  const publicId = 'virtual:notes/build-label';
  const resolvedId = '\0' + publicId;

  return {
    name: 'notes-build-label',
    resolveId(source) {
      if (source === publicId) return resolvedId;
    },
    load(id) {
      if (id !== resolvedId) return;
      return `export default ${JSON.stringify(label)};`;
    },
  };
}
```

`resolveId` turns the public name into a unique module ID. `load` supplies its JavaScript. Returning nothing for other IDs lets the next plugin handle them. Use `virtual:` for the name an application imports and prefix the resolved ID with `\0` to distinguish it from a filesystem path. Submodules derived from a real source file can keep file-based IDs so source maps point back to that file.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';
import { buildLabel } from './build-label.mjs';

export default defineConfig({
  input: 'src/main.js',
  plugins: [buildLabel('preview')],
});
```

```js [src/main.js]
import label from 'virtual:notes/build-label';

console.log(label);
```

The bundle prints `preview`.

## Plugin conventions {#conventions}

Give the plugin a descriptive `name` so users can recognize it in build logs. For a published package, the `rolldown-plugin-` prefix and `rolldown-plugin` keyword make it easier to find. Export a factory if the plugin takes options. Use the [virtual module convention](#virtual-modules) for generated modules and [return a source map](./plugin-api/transformations) when moving source code.

## Hooks

| Task                                                    | Hook             |
| ------------------------------------------------------- | ---------------- |
| Resolve an import or mark it external                   | `resolveId`      |
| Supply source for an ID                                 | `load`           |
| Edit one module before bundling                         | `transform`      |
| Edit the JavaScript in a generated chunk before hashing | `renderChunk`    |
| Inspect all output files or emit a manifest             | `generateBundle` |
| Act on files after writing them                         | `writeBundle`    |
| Release resources when the build closes                 | `closeBundle`    |

Hooks can be methods or objects with a `handler`. The object form accepts options such as [filters](./plugin-api/hook-filters). A **first** hook stops at the first result other than `null` or `undefined`. **Sequential** hooks wait for the previous handler. **Parallel** hooks can overlap. See the [Plugin reference](/reference/Interface.Plugin) for each hook’s arguments, result, and execution order.

### Build hooks

`rolldown()` runs the `options` hook. Each `generate()` or `write()` call then applies `outputOptions`, calls `buildStart`, and builds the module graph for that output.

For each module, Rolldown resolves its ID, loads its source, and applies the `transform` hooks.
For a dynamic `import()`, Rolldown tries `resolveDynamicImport` before falling back to `resolveId`.
External modules skip `load`.
By the time `moduleParsed` runs, Rolldown has resolved the module’s direct imports.
Their modules may still be loading.
Use `buildEnd` for work that needs the complete graph after a successful build.

The `transform` hook sees TypeScript and JSX before Rolldown lowers either to JavaScript.
To parse that source in a plugin, pass its language to `this.parse`, for example `this.parse(code, { lang: 'tsx' })`.

### Output generation hooks

Use `renderChunk` for edits that belong in the chunk’s source map and content hash.
`renderBundle` runs once per output, after `renderChunk` has finished for every chunk.
Use `generateBundle` when a manifest needs the final filenames.
Both `generate()` and `write()` run those hooks.
Only `write()` writes the files and calls `writeBundle`.

```dot+hooks-graph
# styles
!hook: shape=box
# nodes
renderStart(/reference/Interface.Plugin#renderstart): hook
renderChunk(/reference/Interface.Plugin#renderchunk): hook
renderBundle(/reference/Interface.Plugin#renderbundle): hook
generateBundle(/reference/Interface.Plugin#generatebundle): hook
writeBundle(/reference/Interface.Plugin#writebundle): hook
# edges
renderStart -> renderChunk: each chunk
renderChunk -> renderBundle: after all chunks
renderBundle -> generateBundle: after hashing
generateBundle -> writeBundle: after writing to disk
```

## Rollup compatibility

Most Rollup plugins use the same hooks in Rolldown, with a few differences in hook behavior.

- In watch mode, `options` runs for each configured output when the watcher is created. Use `buildStart` for work that must happen on each rebuild.
- `closeBundle` on a bundle requires at least one `generate()` or `write()` call.
- If a hook returns a source map with a source or name index outside its `sources` or `names` array, the build fails with `Failed to convert json sourcemap to struct` and reports that index.
  See [Source Maps in Plugins](./plugin-api/transformations).
- Enable [import attributes](/in-depth/import-attributes) to receive attributes in hooks. With the option off, hooks receive an empty attributes object.

Rolldown does not implement Rollup’s `shouldTransformCachedModule`, `resolveImportMeta`, or `renderDynamicImport` hooks. See the [hook compatibility tracker](https://github.com/rolldown/rolldown/issues/819) for the full list.

### `writeBundle` order {#sequential-hook-execution}

In Rolldown, when several plugins implement `writeBundle`, each handler finishes before the next starts. For example, a second plugin can read a manifest the first one just wrote. Rollup runs these handlers in parallel by default. A plugin that also needs this ordering in Rollup can use the object form of the hook with `sequential: true`.
