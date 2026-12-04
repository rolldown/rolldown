# Core Concepts

An **entry** is a starting file. Its imports and their dependencies form a **module graph**. Rolldown groups the code each entry needs into output files called **chunks**.

## Add a second entry

Suppose the notes app also exposes a function that estimates reading time. Add an entry alongside the word counter from [Getting Started](./getting-started).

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

## Follow an export

Import the reading-time function from the generated entry.

```sh
node --input-type=module -e "import { minutesToRead } from './dist/reading.mjs'; console.log(minutesToRead('A short note'))"
```

You should see `1`. Now add a second, unused function to `src/words.ts`. If nothing imports it and defining it has no side effects, Rolldown can remove it. This is [tree shaking](./tree-shaking).

## Choose what to bundle

A relative import usually leads to another source file. A package import can lead into `node_modules`. Mark a dependency [external](/in-depth/external-modules) when the runtime or your library’s consumer will provide it. A dynamic `import()` lets you [load a feature on demand](./code-splitting).
