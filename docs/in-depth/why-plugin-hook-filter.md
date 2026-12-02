# Reducing Plugin Calls

A `transform` hook that handles Markdown might see thousands of JavaScript files and just a few notes. An early return saves the Markdown work, but the bundler still has to call the hook for each file. A hook filter lets Rolldown skip the JavaScript call entirely.

## Find a candidate

Enable a [build report](./build-report) and open `timing.md`. Look for a `load` or `transform` hook with many calls that return without changing the module. Check which file types the plugin actually handles.

For a third-party plugin, apply a filter with `withFilter`. For example, if a YAML plugin handles both `.yaml` and `.yml` in your project, include both in the filter.

```js
import yaml from '@rollup/plugin-yaml';
import { withFilter } from 'rolldown/filter';

export default {
  input: 'src/main.ts',
  plugins: [withFilter(yaml(), { transform: { id: /\.ya?ml$/ } })],
};
```

Rebuild the same entry and compare the hook counts in `timing.md`. Check the bundle still contains the expected data. When you own the plugin, [declare the filter on the hook](/apis/plugin-api/hook-filters).
