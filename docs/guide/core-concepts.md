# Core Concepts

A build starts at an **entry**. Every import that Rolldown resolves to another module adds a connection to the **module graph**. Rolldown follows those connections to decide which code to include and which modules to put in each output file, or **chunk**.

## Add a second entry

Suppose the notes app also exposes a function that estimates reading time. Add an entry alongside the word counter from [Getting Started](./getting-started).

```ts [src/reading-time.ts]
import { countWords } from './words';

export function minutesToRead(text: string) {
  return Math.ceil(countWords(text) / 200);
}
```

Give each entry a name. Switch from `output.file` to `output.dir` so Rolldown can write multiple chunks.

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

Run the build and open `dist/notes.mjs` and `dist/reading.mjs`. Both use the word counter. Rolldown can put it in a shared chunk and write the imports for you. Deploy the entire `dist` directory so those imports resolve.

## Follow an export

An entry’s exports are part of the bundle’s public interface. Another program can import the reading-time function directly.

```sh
node --input-type=module -e "import { minutesToRead } from './dist/reading.mjs'; console.log(minutesToRead('A short note'))"
```

You should see `1`. Now add a second, unused function to `src/words.ts`. If nothing imports it and defining it has no side effects, Rolldown can remove it. This is [tree shaking](/in-depth/dead-code-elimination).

## Choose what to bundle

A relative import usually leads to another source file. A package import can lead into `node_modules`. Mark a dependency [external](/in-depth/external-modules) when the runtime or your library’s consumer will provide it. A dynamic `import()` lets you [load a feature on demand](/in-depth/automatic-code-splitting).
