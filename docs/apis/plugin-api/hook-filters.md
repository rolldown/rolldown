# Hook Filters

Filter a `load` hook by file extension so Rolldown calls it only for matching imports.

```js
import { readFile } from 'node:fs/promises';

export function noteText() {
  return {
    name: 'notes-text',
    load: {
      filter: { id: /\.note(?:\?.*)?$/ },
      async handler(id, { rawId }) {
        const source = await readFile(rawId, 'utf8');
        return { code: source, moduleType: 'text' };
      },
    },
  };
}
```

The query suffix matters when the build uses [import attributes](/in-depth/import-attributes#match-the-extension). For plain text files that need no custom processing, use [`moduleTypes`](/in-depth/module-types).

## Choose what to match

| Hook          | Filter properties                                        |
| ------------- | -------------------------------------------------------- |
| `resolveId`   | `id`, a regular expression against the import as written |
| `load`        | `id`                                                     |
| `transform`   | `id`, `code`, `moduleType`                               |
| `renderChunk` | `code`                                                   |

String IDs in `load` and `transform` are globs. String `code` filters match source text. All properties must match. Within one property, any inclusion suffices and exclusions win.

```js
const filter = {
  id: { include: /\.[jt]sx$/, exclude: /node_modules/ },
  code: 'data-note',
};
```

Use this as a transform hook’s `filter` to run the handler only for JSX or TSX source containing `data-note` outside dependencies.

## <span id="combine-conditions">Combine conditions</span> {#composable-filters}

Import filter helpers from `@rolldown/pluginutils` to combine conditions. This filter requires both a TSX filename and a TSX module type.

```js
import { and, id, include, moduleType } from '@rolldown/pluginutils';

const filter = [include(and(id(/\.tsx$/), moduleType('tsx')))];
```

Use `importerId` in `resolveId` to match the importing module, or `query` to match a query parameter. [Filter helpers](https://github.com/rolldown/plugins/tree/main/packages/pluginutils)

## Support other hosts

Rollup 4.38+ and Vite 6.3+ support basic hook filters. If your plugin also runs on a host that ignores a filter, check the same condition inside its handler.

For a plugin you already use, see [applying a filter from the config](/in-depth/why-plugin-hook-filter).
