# JavaScript API

Use `rolldown()` when a script needs access to the build result. You can inspect a bundle in memory, write one or more formats to disk, or hand the generated files to another tool.

## Inspect an output

```js [inspect.mjs]
import { rolldown } from 'rolldown';

const bundle = await rolldown({ input: 'src/main.ts' });
try {
  const { output } = await bundle.generate({ format: 'esm' });
  for (const file of output) {
    if (file.type === 'chunk') {
      console.log(file.fileName, file.exports);
    }
  }
} finally {
  await bundle.close();
}
```

Run `node inspect.mjs`. Each chunk has JavaScript in `code` and lists its imports and exports. Other emitted files have `type: 'asset'` and their content in `source`. `generate()` leaves the files in memory.

## Write multiple outputs

Pass input options to `rolldown()` and output options to each `write()`. Rolldown builds the graph when you call `generate()` or `write()`, so each output runs the build hooks again. Close the bundle even if a write fails so plugins can release resources.

```js
import { rolldown } from 'rolldown';

const bundle = await rolldown({ input: 'src/words.ts' });
try {
  await bundle.write({ file: 'dist/words.mjs', format: 'esm' });
  await bundle.write({ file: 'dist/words.cjs', format: 'cjs' });
} finally {
  await bundle.close();
}
```

## Run a one-off build

The experimental `build()` helper accepts input options and a single `output` object. It writes by default and closes the bundle for you. Pass `write: false` for an in-memory result.

```js
import { build } from 'rolldown';

const { output } = await build({
  input: 'src/main.ts',
  output: { minify: true },
  write: false,
});

for (const file of output) {
  if (file.type === 'chunk') console.log(file.fileName, Buffer.byteLength(file.code));
}
```

An array passed to `build()` starts independent builds concurrently. Give each build its own output paths. For rebuilds triggered by file changes, use [`watch()`](/guide/watch-mode).
