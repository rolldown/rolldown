# JavaScript API

Use `rolldown()` to inspect files in memory or write several formats. Use `build()` for a one-off build.

## <span id="rolldown">Inspect an output</span> {#inspect-an-output}

```js [inspect.mjs]
import { rolldown } from 'rolldown';

const bundle = await rolldown({ input: 'src/main.ts' });
try {
  const { output } = await bundle.generate({ format: 'esm' });
  for (const file of output) {
    if (file.type === 'chunk') {
      const { fileName, imports, dynamicImports } = file;
      console.log(fileName, { imports, dynamicImports });
    }
  }
} finally {
  await bundle.close();
}
```

Run `node inspect.mjs` on the [lazy editor example](/guide/code-splitting). The main chunk lists the editor in `dynamicImports`. Read `imports` for static chunk dependencies and external specifiers. If you build a preload list, match those names against the emitted chunks before treating them as local files.

`generate()` returns JavaScript in `chunk.code` and asset contents in `asset.source`. It writes nothing to disk.

## Write multiple outputs

Each `write()` or `generate()` builds the graph with its output options and runs the build hooks again. Close the bundle in `finally` to release plugin resources after a failed write.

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

## <span id="build">Run a one-off build</span> {#run-a-one-off-build}

The experimental `build()` helper writes one output and closes the bundle. Set `write: false` to inspect it in memory.

```js
import { build } from 'rolldown';

const { output } = await build({
  input: 'src/main.ts',
  output: { minify: true },
  write: false,
});

for (const file of output) {
  if (file.type === 'chunk') {
    const bytes = Buffer.byteLength(file.code);
    console.log(file.fileName, bytes);
  }
}
```

Pass an array to build independent configs concurrently, each with its own output path. To rebuild on file changes, use <a id="watch" href="/guide/watch-mode"><code>watch()</code></a>.
