# Building a Library

::: info About this page
- **Read this page when** you publish your code as an npm package.
- **Read first:** [Core Concepts](./core-concepts), for the reading-time entry that the subpath example publishes.
- **Go deeper:** [Non-ESM Output Formats](/in-depth/non-esm-output-formats), for what changes in CommonJS output, such as top-level `await` and `import.meta`.
:::

Library builds produce the files that other projects import from your package.
Package the [word counter](./getting-started) so consumers can load it with either `import` or `require`.

## Build ES module and CommonJS outputs

Give each output its own extension so Node can identify the format.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/words.ts',
  platform: 'neutral',
  output: [
    { file: 'dist/words.mjs', format: 'esm' },
    { file: 'dist/words.cjs', format: 'cjs' },
  ],
});
```

Point the package’s `exports` field at the two files.

```json [package.json]
{
  "name": "note-words",
  "files": ["dist"],
  "exports": {
    ".": {
      "import": "./dist/words.mjs",
      "require": "./dist/words.cjs"
    }
  }
}
```

Run `npx rolldown -c`, then try both package entries from the package directory.

```sh
node --input-type=module -e "import { countWords } from 'note-words'; console.log(countWords('Two words'))"
node -e "console.log(require('note-words').countWords('Two words'))"
```

Both commands print `2`. Generate TypeScript declarations separately if you ship types.

## Add a public subpath

To also expose `note-words/reading`, name both entries and write to a directory. This example publishes ES modules only.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: { index: 'src/words.ts', reading: 'src/reading-time.ts' },
  output: {
    dir: 'dist',
    entryFileNames: '[name].mjs',
    chunkFileNames: '[name]-[hash].mjs',
  },
});
```

```json [package.json]
{
  "exports": {
    ".": "./dist/index.mjs",
    "./reading": "./dist/reading.mjs"
  }
}
```

Declare each public module as an entry to preserve its exports. [`output.preserveModules`](/reference/OutputOptions.preserveModules) can retain the layout of included source modules, but tree shaking still removes unused exports from internal modules.

## <span id="preserve-registration-and-styles">Let consumers skip unused modules</span> {#let-consumers-skip-unused-modules}

If only a few files do work on import, list them under `sideEffects` in `package.json`.
Bundlers can skip the other modules when their exports are unused.
Include any registration modules and stylesheets your consumers need.
See [how to write `sideEffects`](/guide/tree-shaking#describe-a-packages-side-effects).

## Keep a peer dependency external

Rolldown bundles the packages that your code imports unless you mark them external.
If the package exposes a React component, declare `react` as a peer dependency and tell Rolldown to keep React imports in the output.

```ts
export default {
  input: 'src/WordCount.tsx',
  external: /^react(?:\/|$)/,
  output: { file: 'dist/WordCount.mjs' },
};
```

The pattern includes `react/jsx-runtime`, which the JSX transform can import. The app provides one copy of React for itself and the component. See [External Modules](/in-depth/external-modules) for how specifiers are matched.
