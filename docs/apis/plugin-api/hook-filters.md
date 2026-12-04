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

The query suffix matters when the build uses [import attributes](/guide/import-attributes-in-plugins#match-the-extension). For plain text files that need no custom processing, use [`moduleTypes`](/in-depth/module-types).
To filter a third-party plugin’s hooks from your config, see [Reducing Plugin Calls](/in-depth/why-plugin-hook-filter).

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

Use `and` from `@rolldown/pluginutils` to require both a `.tsx` filename and the `tsx` module type.

```js
import { and, id, include, moduleType } from '@rolldown/pluginutils';

const filter = [include(and(id(/\.tsx$/), moduleType('tsx')))];
```

Use `importerId` in `resolveId` to match the importing module, or `query` to match a query parameter. [Filter helpers](https://github.com/rolldown/plugins/tree/main/packages/pluginutils)

## Support other hosts

Rollup 4.38+ and Vite 6.3+ support basic hook filters.
Rollup 4 and Vite versions before 8 ignore `moduleType` filters.

In Vite 8.4, production builds apply composable filters. The dev server ignores them on plugins passed directly to Vite.
The unplugin 3.7.0 Vite adapter applies filters that combine ID conditions in both production and development.
If a host ignores a filter, check the same condition inside the handler.
