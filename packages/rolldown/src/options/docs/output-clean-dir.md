Only enable cleaning for a directory dedicated to generated files. It empties the directory before generating the output, so files emitted in `generateBundle` or created in `writeBundle` survive that write. A build with `output.file` or an in-memory `bundle.generate()` leaves the directory alone.

For sequential outputs targeting the same directory, clean it on the first write and use distinct filenames for each format.

```js
export default {
  input: 'src/index.js',
  output: [
    {
      dir: 'dist',
      format: 'esm',
      entryFileNames: '[name].mjs',
      chunkFileNames: '[name]-[hash].mjs',
      cleanDir: true,
    },
    {
      dir: 'dist',
      format: 'cjs',
      entryFileNames: '[name].cjs',
      chunkFileNames: '[name]-[hash].cjs',
    },
  ],
};
```

When independent builds run concurrently, use separate output directories or clean their shared directory once before starting them.
