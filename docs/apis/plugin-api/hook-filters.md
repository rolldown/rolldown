# Hook Filters

A plugin that reads `.note` files only needs to run when someone imports one. Declare the filter on the hook so Rolldown can skip calls for the rest of the graph.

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

An `id` string in a `load` or `transform` filter is a glob. A `code` string matches source text. With several properties, all properties must match. An `include` list accepts any match. An `exclude` match takes precedence.

```js
const filter = {
  id: { include: /\.[jt]sx$/, exclude: /node_modules/ },
  code: 'data-note',
};
```

Use this as a transform hook’s `filter` to run the handler only for JSX or TSX source containing `data-note` outside dependencies.

## <span id="combine-conditions">Combine conditions</span> {#composable-filters}

Rolldown plugins can use composable expressions from `@rolldown/pluginutils`. For example, `filter: [include(and(id(/\.tsx$/), moduleType('tsx')))]` matches when both the filename and current module type agree. Import the named helpers from that package. Its `importerId` matcher is available in `resolveId`, and `query` can inspect a query parameter. [Filter helpers](https://github.com/rolldown/plugins/tree/main/packages/pluginutils)

## Support other hosts

For a plugin that also runs on hosts that ignore hook filters, repeat the essential condition inside the handler. Basic hook filters are supported in Rollup 4.38+ and Vite 6.3+. Keep Rolldown-specific composable or module-type filters out of code that relies on an older host enforcing them.

For a plugin you already use, see [applying a filter from the config](/in-depth/why-plugin-hook-filter).
