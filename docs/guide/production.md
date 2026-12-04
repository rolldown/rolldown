# Production Output

Give the entry loaded by your HTML a stable name. Give chunks and assets content hashes so browsers can reuse files that haven’t changed.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: { notes: 'src/main.ts' },
  output: {
    dir: 'dist',
    entryFileNames: '[name].js',
    chunkFileNames: 'chunks/[name]-[hash].js',
    assetFileNames: 'assets/[name]-[hash][extname]',
    minify: true,
    sourcemap: 'hidden',
  },
});
```

Serve `dist` at the site root and load `/notes.js` with a module script. Have browsers revalidate that entry. Keep the previous release’s hashed files available during rollout. An open tab may still request its editor chunk.

## Identify files to cache

Since Rolldown 1.4, chunks and assets expose `immutable`. If your deployment script sets cache headers, use that flag to select files for long-lived caching.

```js [build.mjs]
import { build } from 'rolldown';

const { output } = await build({
  input: 'src/main.ts',
  output: { dir: 'dist', chunkFileNames: 'chunks/[name]-[hash].js' },
});

for (const file of output) {
  if (file.immutable) console.log(file.fileName);
}
```

Run `node build.mjs` with the [lazy editor example](./code-splitting). It prints the hashed editor filename. The stable `main.js` entry has `immutable: false`. A filename template containing `[hash]` sets the flag automatically. Rolldown-generated source maps report `false`. [Output chunk metadata](/reference/Interface.OutputChunk#immutable)

## Debug a minified bundle

Use `sourcemap: true` for a linked `.map` file, `'inline'` to embed it, or `'hidden'` to omit the link from the JavaScript. Upload hidden maps to your error reporter and exclude them from the public site if they should stay private. [Source maps](/reference/OutputOptions.sourcemap)

## Keep names used at runtime

Enable [`output.keepNames`](/reference/OutputOptions.keepNames) if a framework reads `Function.name`. To inspect unused-code removal in readable output, use [`output.minify: 'dce-only'`](/reference/OutputOptions.minify). [Minification](/reference/OutputOptions.minify)

## Clean generated files

[`output.cleanDir: true`](/reference/OutputOptions.cleanDir) empties [`output.dir`](/reference/OutputOptions.dir) before generating files. Use it only for a dedicated output directory. For sequential outputs in one directory, clean on the first write. Give concurrent builds separate directories. A build using [`output.file`](/reference/OutputOptions.file) leaves its neighbors alone.
