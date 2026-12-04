# Reducing Plugin Calls

A Markdown plugin may inspect thousands of JavaScript files just to reject them. A hook filter lets Rolldown skip those calls.

## Find a candidate

Open `timing.md` in a [build report](./build-report). Look for a hook with many no-op calls and check which files the plugin actually handles.

## Filter a third-party hook

Wrap the plugin in [`withFilter`](/reference/Function.withFilter). For example, install `@rollup/plugin-yaml` and limit its transform to both YAML extensions.

```js
import yaml from '@rollup/plugin-yaml';
import { withFilter } from 'rolldown/filter';

export default {
  input: 'src/main.ts',
  plugins: [withFilter(yaml(), { transform: { id: /\.ya?ml$/ } })],
};
```

The supplied filter replaces any existing filter on that hook. Keep its exclusions when narrowing it. For a plugin array, use `pluginNamePattern` to select the plugin you intend to change.

A `renderChunk` filter matches the generated `code`. For example, wrap a plugin that processes a particular marker with `withFilter(plugin, { renderChunk: { code: '__BUILD_STAMP__' } })`. The wrapper supports this hook in builds after 1.4.0. On 1.4.0, declare the filter on the plugin’s own `renderChunk` hook.

Rebuild the same entry. Check that an imported YAML value still appears in the output and compare the hook counts in `timing.md`. If you own the plugin, [declare the filter on the hook](/apis/plugin-api/hook-filters).
