# Inlining Shared Chunks

Suppose the notes and search entries both use a small counter. With [automatic splitting](./automatic-code-splitting), a cold visit to either entry can require a second request for the shared helper. Experimental common chunk inlining puts the helper’s code inside the entries that need it.

```ts [src/counter.ts]
let edits = 0;
export const nextEdit = () => ++edits;
```

```ts [src/notes.ts]
import { nextEdit } from './counter';

console.log('Notes', nextEdit());
```

```ts [src/search.ts]
import { nextEdit } from './counter';

console.log('Search', nextEdit());
```

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: { notes: 'src/notes.ts', search: 'src/search.ts' },
  preserveEntrySignatures: false,
  output: {
    dir: 'dist',
    format: 'esm',
    entryFileNames: '[name].mjs',
    chunkFileNames: '[name]-[hash].mjs',
    codeSplitting: {
      experimentalInlineCommonChunks: { maxSize: 2048, maxDuplicatedSize: 4096 },
    },
  },
});
```

Build with `npx rolldown -c`, then load both entries in **one** process.

```sh
node --input-type=module -e "await import('./dist/notes.mjs'); await import('./dist/search.mjs')"
```

The output is `Notes 1` followed by `Search 2`. Both entries carry code for the helper. A shared runtime registers the first copy and initializes it once, so every consumer gets the same counter. Run the entries in separate processes and each starts at `1`.

## When does inlining save a request?

A cold visit to the notes page can skip the helper request. Loading search later downloads its copy too, even if the helper is already initialized. Updating only the notes entry also makes a returning visitor download the helper again with that entry. Include the cost of the shared runtime when you [measure the result](./perf-kit).

- [`maxSize`](/reference/TypeAlias.ExperimentalInlineCommonChunksOptions#maxsize) tests the chunk’s size before rendering, minification, and compression. It uses transformed source sizes unless a plugin supplies `declaredModuleSize`. The default, zero, disables inlining.
- [`maxDuplicatedSize`](/reference/TypeAlias.ExperimentalInlineCommonChunksOptions#maxduplicatedsize) limits the cost of extra copies. A 1,500-byte helper copied into four files adds 4,500 bytes beyond the first copy. A limit of 4,096 keeps that helper in a separate chunk. The default is `Infinity`.

If a lazy-loaded detail view can only open through an entry that already registered the helper, it can reuse that copy. A dynamic import of the helper itself may still need a small file that registers it for callers arriving by another path. The import resolves to the shared module. Use a configured or plugin-emitted entry for any file that must also load independently by URL.

## Which chunks stay separate?

Inlining requires ES modules, [`preserveEntrySignatures: false`](/reference/InputOptions.preserveEntrySignatures), and strict execution order. Rolldown enables strict execution order when you omit it. Entries and manual chunks stay separate. Even a small common chunk stays separate if, for example:

- It contains or statically depends on top-level `await`, imports an external module, or has a dynamic import whose target is unknown at build time.
- It needs its own `import.meta` after tree shaking, apart from emitted-file URL references.
- Another chunk re-exports one of its bindings, or it contains declaration modules or built-in `asset` or `copy` modules.

Direct `eval` and some cycles involving a separate chunk can also prevent inlining.

## What does a plugin see?

An inlined module appears in the `modules` and `moduleIds` of **each** chunk that carries a copy. Rolldown calls `resolveFileUrl` for each copy with that chunk’s ID and relative path. If a plugin makes the copies behave differently, the first one registered wins. Use [`exclude`](/reference/TypeAlias.ExperimentalInlineCommonChunksOptions#exclude) for those modules. Matching one module excludes its whole common chunk.

For example, a CSS extraction plugin that expects one owner per stylesheet can exclude the file types it handles with a pattern such as `/\.css(?:\?|$)/`. [Inlining options](/reference/TypeAlias.ExperimentalInlineCommonChunksOptions)
