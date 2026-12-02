# Production Output

For a browser app, keep a stable name for the entry your HTML loads and use content hashes for chunks and assets referenced from it. That lets a browser reuse an unchanged editor chunk after a release that only changes the notes list.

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

Load the entry with `<script type="module" src="/notes.js"></script>` when serving `dist` at the site root. Deploy its referenced chunks and assets alongside it. A cached entry can still request files from a previous release.

## Debug a minified bundle

`sourcemap: true` writes a separate map and points to it from the JavaScript. Use `'inline'` to embed the map, or `'hidden'` to generate it without a source map comment. With hidden maps, upload the `.map` files to your error reporting service and choose whether to publish them with the site. [Source map options](/reference/OutputOptions.sourcemap)

## Keep names used at runtime

Minification can change function and class names. If a framework reads `Function.name`, enable `output.keepNames`. For readable output while investigating unused code, use `output.minify: 'dce-only'` to run dead code elimination without full compression. [Minification options](/reference/OutputOptions.minify)

## Clean generated files

Set `output.cleanDir: true` when the output directory belongs entirely to the build. When writing to `output.dir`, Rolldown empties the directory before generating the output. A build using `output.file` leaves neighboring files in place. For sequential outputs in one directory, enable cleaning only on the first. Give concurrent builds separate directories. [Output cleanup](/reference/OutputOptions.cleanDir)
