# Injecting Imports

Use `injectPlugin` when a set of modules expects a global supplied by another package. For example, a browser build might need `Buffer` in legacy codecs. Install the `buffer` package and restrict the shim to those files.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';
import { injectPlugin } from 'rolldown/plugins';

export default defineConfig({
  input: 'src/main.ts',
  plugins: [injectPlugin({ Buffer: ['buffer', 'Buffer'] }, { include: 'src/codecs/**' })],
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

The plugin runs before built-in JSX and TypeScript lowering. It skips `.cjs` files. Use [`transform.inject`](/reference/InputOptions.transform#inject) to inject across the build after those transforms. If a plugin injects `process`, a later definition of `process.env.NODE_ENV` can no longer match the global `process`. Apply the replacement first or choose a narrower injection.
