# Injecting Imports

Use `injectPlugin` when a set of modules expects a global supplied by another package.
For legacy codecs that need `Buffer` in a browser, install `buffer` and limit injection to the codec files.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';
import { injectPlugin } from 'rolldown/plugins';

const files = { include: 'src/codecs/**' };
const shim = injectPlugin({ Buffer: ['buffer', 'Buffer'] }, files);

export default defineConfig({
  input: 'src/main.ts',
  plugins: [shim],
});
```

A matching file that uses an undeclared `Buffer` now imports `{ Buffer }` from `'buffer'`. Files that declare their own `Buffer` keep that binding.

## Choose the import

| Mapping                          | Import                      |
| -------------------------------- | --------------------------- |
| `{ $: 'jquery' }`                | Default export as `$`       |
| `{ useKey: ['keys', 'useKey'] }` | Named export `useKey`       |
| `{ tools: ['tools', '*'] }`      | Namespace import as `tools` |

## Limit injection to matching files

`include` and `exclude` accept globs, regular expressions, or arrays. Relative globs use the build’s working directory. Exclusions take precedence. Virtual IDs containing a null byte are skipped. Use separate plugin instances for different implementations in different files.

## <span id="inject-after-transforms">When does injection run?</span> {#when-does-injection-run}

The plugin runs before built-in JSX and TypeScript lowering.
It skips `.cjs` files.

Classic JSX inserts `React.createElement` after `injectPlugin` runs, so the plugin cannot supply `React` for that generated call.
A TypeScript `declare const` also prevents `injectPlugin` from injecting the declared name.
For either case, use [`transform.inject`](/reference/InputOptions.transform#inject) to inject across the build after JSX and TypeScript lowering.

If a plugin injects `process`, a later definition of `process.env.NODE_ENV` can no longer match the global `process`.
Apply the replacement first or choose a narrower injection.
