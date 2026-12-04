# In-Browser Bundling

A playground can turn source from an editor into a JavaScript bundle without sending the source to a server. Use `@rolldown/browser` and provide the files through plugin hooks.

## Set up the page

Install the browser package in the playground app.

```sh
npm install @rolldown/browser
```

The WebAssembly binding uses shared memory. Serve the page from a secure, cross-origin-isolated context. In a Vite development app, use these headers and exclude the package from dependency prebundling so its worker and WebAssembly URLs resolve relative to the package.

```ts [vite.config.ts]
import { defineConfig } from 'vite';

export default defineConfig({
  server: {
    headers: {
      'Cross-Origin-Opener-Policy': 'same-origin',
      'Cross-Origin-Embedder-Policy': 'require-corp',
    },
  },
  optimizeDeps: { exclude: ['@rolldown/browser'] },
});
```

On your production host, configure equivalent response headers and serve the package’s worker and WebAssembly resources. `window.crossOriginIsolated` should be `true` in the playground.

## Bundle an editor buffer

The example handles two in-memory files. The resolver turns a relative import into a path in the file map. The load hook returns the corresponding source.

```js
import { rolldown } from '@rolldown/browser';

const files = new Map([
  ['/main.js', "import { title } from './note.js'; console.log(title);"],
  ['/note.js', "export const title = 'First note';"],
]);

const bundle = await rolldown({
  input: '/main.js',
  plugins: [
    {
      name: 'editor-files',
      resolveId(source, importer) {
        if (files.has(source)) return source;
        if (!importer || !(source.startsWith('./') || source.startsWith('../'))) return;
        const path = new URL(source, new URL(importer, location.origin)).pathname;
        return files.has(path) ? path : null;
      },
      load(id) {
        return files.get(id) ?? null;
      },
    },
  ],
});

try {
  const { output } = await bundle.generate({ format: 'esm' });
  for (const file of output) {
    if (file.type === 'chunk') console.log(file.code);
  }
} finally {
  await bundle.close();
}
```

The generated chunk contains the note title and its caller. To use an editor’s current contents, update the file map before starting the next build. Package imports require a resolver and source provider for those packages.
