# Inlining Shared Chunks

Imagine two pages that share a small helper. A separate common chunk lets the browser reuse that helper. On a cold visit to just one page, fetching it separately can cost more than transferring a few extra bytes. Experimental common chunk inlining lets you measure that tradeoff.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: { notes: 'src/notes.ts', search: 'src/search.ts' },
  preserveEntrySignatures: false,
  output: {
    dir: 'dist',
    format: 'esm',
    codeSplitting: {
      experimentalInlineCommonChunks: {
        maxSize: 2048,
        maxDuplicatedSize: 4096,
      },
    },
  },
});
```

`maxSize` applies to the common chunk’s transformed source size before minification and compression. It defaults to zero, which disables inlining. `maxDuplicatedSize` limits the additional copies. The feature requires ES module output, `preserveEntrySignatures: false`, and strict execution order. Rolldown enables strict execution order when you omit that option.

## Load a second entry

Both entries can carry the same helper. A shared runtime ensures it initializes once, so a counter incremented on both pages still has one value when both entries run in the same environment. Downloading the second entry transfers its copy even if the helper has already run. Compare cold visits and navigation between entries before increasing the size limit.

## Exclude a module

Entries and manual chunks stay separate. Rolldown also skips chunks when duplication could change semantics, including chunks with top-level await, external imports, surviving uses of `import.meta` other than emitted file URLs, or built-in `asset` and `copy` modules.

Use `exclude` for modules processed by plugins that expect each module in just one chunk. Matching one module excludes its entire common chunk. For example, a CSS extraction plugin may need `exclude: /\.css(?:\?|$)/`. An inlined module appears in each containing chunk’s `modules` and `moduleIds`. If a plugin produces different code or file URLs for each copy, the first registered copy determines the value. [Inlining options](/reference/TypeAlias.ExperimentalInlineCommonChunksOptions)
