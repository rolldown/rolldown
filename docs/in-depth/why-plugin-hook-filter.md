# Reducing Plugin Calls

A Markdown plugin may return early for every JavaScript file. Those calls still run on the JavaScript thread that plugins share. A hook filter lets Rolldown skip them.

## Find a candidate

Open `timing.md` in a [build report](./build-report). Look for a hook with many no-op calls and check which files the plugin actually handles.

## Filter a third-party hook

Wrap the plugin in [`withFilter`](/reference/Function.withFilter).
Limit `@rollup/plugin-yaml`’s transform to `.yaml` and `.yml` files.

```js
import yaml from '@rollup/plugin-yaml';
import { withFilter } from 'rolldown/filter';

export default {
  input: 'src/main.ts',
  plugins: [withFilter(yaml(), { transform: { id: /\.ya?ml$/ } })],
};
```

The supplied filter replaces any existing filter on that hook.
Keep its exclusions when narrowing it.
For a plugin array, match the plugin name with `pluginNamePattern`.

A `renderChunk` filter matches the generated `code`.
For a plugin that only rewrites a `__BUILD_STAMP__` marker, use `withFilter(plugin, { renderChunk: { code: '__BUILD_STAMP__' } })`.
The wrapper supports this hook in builds after 1.4.0.
On 1.4.0, declare the filter on the plugin’s own `renderChunk` hook.

Rebuild the same entry. Check that an imported YAML value still appears in the output and compare the hook counts in `timing.md`. If you own the plugin, [declare the filter on the hook](/apis/plugin-api/hook-filters).
