# Bundle Analysis

Add the experimental `bundleAnalyzerPlugin` to write a chunk and module inventory alongside the bundle.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';
import { bundleAnalyzerPlugin } from 'rolldown/experimental';

const analyzer = bundleAnalyzerPlugin({
  format: 'md',
  fileName: 'notes-analysis.md',
});

export default defineConfig({
  input: 'src/main.ts',
  output: { dir: 'dist' },
  plugins: [analyzer],
});
```

Run `npx rolldown -c` and open `dist/notes-analysis.md`.
Check the largest chunks for modules used by only one feature.
A dependency used only by the editor is a candidate for a [dynamic import](/guide/code-splitting).

See the runnable multi-entry demo in [`examples/bundle-analyzer-demo`](https://github.com/rolldown/rolldown/tree/main/examples/bundle-analyzer-demo).

## Read chunk sizes from JSON

With `bundleAnalyzerPlugin()` the default file is `analyze-data.json`.

```js [sizes.mjs]
import { readFile } from 'node:fs/promises';

const data = await readFile('dist/analyze-data.json', 'utf8');
const report = JSON.parse(data);
const chunks = report.chunks.toSorted((a, b) => b.size - a.size);
for (const chunk of chunks) {
  console.log(chunk.name, chunk.size);
}
```

| Field     | Contents                                                                                                                                                                                        |
| --------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `meta`    | Optional bundler name, version, and build timestamp.                                                                                                                                            |
| `chunks`  | Chunk names, output code sizes in bytes, and types. `moduleIndices` and `entryModule` index into `modules`. `imports` records the import type and `targetChunkIndex` for each referenced chunk. |
| `modules` | Module IDs, paths, and source sizes in bytes, after plugin transforms and before tree shaking. The size is `0` when the source is unavailable.                                                  |

The Markdown report lists rendered module sizes instead: the code left after tree shaking, before `renderChunk` hooks and chunk minification.

Use [Build Reports](/in-depth/build-report) for plugin timings, comparisons between builds, and estimates of how much code a deferred import can move off the initial load.
