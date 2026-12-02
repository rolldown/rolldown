# Bundle Analysis

Use the experimental `bundleAnalyzerPlugin` to emit an inventory alongside your output. Choose Markdown to inspect the bundle or JSON to feed its chunk and module graph to another tool.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';
import { bundleAnalyzerPlugin } from 'rolldown/experimental';

export default defineConfig({
  input: 'src/main.ts',
  output: { dir: 'dist' },
  plugins: [bundleAnalyzerPlugin({ format: 'md', fileName: 'notes-analysis.md' })],
});
```

Run `npx rolldown -c` and open `dist/notes-analysis.md`. Start with the largest chunks, then inspect which modules they contain and how those modules are reached. A dependency used only by the editor is a candidate for a [dynamic import](/in-depth/automatic-code-splitting).

## Read chunk sizes from JSON

With `bundleAnalyzerPlugin()` the default file is `analyze-data.json`. Each chunk has a name, byte size, type, and indices into the module list.

```js [sizes.mjs]
import { readFile } from 'node:fs/promises';

const report = JSON.parse(await readFile('dist/analyze-data.json', 'utf8'));
for (const chunk of report.chunks.toSorted((a, b) => b.size - a.size)) {
  console.log(chunk.name, chunk.size);
}
```

Use [Build Reports](/in-depth/build-report) for plugin timings, comparisons between builds, and estimates of how much code a deferred import can move off the initial load.
