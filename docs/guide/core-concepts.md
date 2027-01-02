# Core Concepts

::: info About this page
- **Read this page when** you add a second entry, or when another page mentions entries, the module graph, or chunks.
- **Read first:** [Getting Started](./getting-started), for the word counter that the examples extend.
- **Go deeper:** [How Rolldown Splits Code](/in-depth/automatic-code-splitting), for what loads with each entry and why Rolldown can create more than one shared chunk.
:::

An [**entry**](/glossary/entry) is a starting file. Its imports and their dependencies form a **module graph**. Rolldown groups the code each entry needs into output files called **chunks**.

## Add a second entry

Add a reading-time entry to the [Getting Started](./getting-started) project.

```ts [src/reading-time.ts]
import { countWords } from './words';

export function minutesToRead(text: string) {
  return Math.ceil(countWords(text) / 200);
}
```

Give each entry a name. Switch from [`output.file`](/reference/OutputOptions.file) to [`output.dir`](/reference/OutputOptions.dir) so Rolldown can write multiple chunks.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: {
    notes: 'src/main.ts',
    reading: 'src/reading-time.ts',
  },
  output: {
    dir: 'dist',
    entryFileNames: '[name].mjs',
    chunkFileNames: 'shared/[name]-[hash].mjs',
  },
});
```

Run `npm run build`. Open `dist/notes.mjs` and `dist/reading.mjs` and follow their imports into `dist/shared/` to find the word counter. Deploy the whole `dist` directory.

## Run the entry {#run-an-entry-and-drop-unused-code}

Import the reading-time function from the generated entry.

```sh
node --input-type=module -e "import { minutesToRead } from './dist/reading.mjs'; console.log(minutesToRead('A short note'))"
```

You should see `1`. Now add a second, unused function to `src/words.ts`. If nothing imports it and defining it has no side effects, Rolldown can remove it. This is [tree shaking](./tree-shaking).

## Choose what to bundle

An entry loads everything it imports statically, even features the user may never open.
A dynamic `import()` lets you [load a feature on demand](./code-splitting).

Mark a dependency [external](/in-depth/external-modules) when the runtime or your library’s consumer will provide it.
