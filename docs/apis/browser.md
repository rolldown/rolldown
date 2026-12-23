# In-Browser Bundling

A playground can use `@rolldown/browser` and plugin hooks to bundle code from its editor without sending it to a server.

## Set up the page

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

```js
import { rolldown } from '@rolldown/browser';

const files = new Map([
  [
    '/main.js',
    `
    import { title } from './note.js';
    console.log(title);
  `,
  ],
  ['/note.js', "export const title = 'First note';"],
]);

const bundle = await rolldown({
  input: '/main.js',
  plugins: [
    {
      name: 'editor-files',
      resolveId(source, importer) {
        if (files.has(source)) return source;
        if (!importer || !/^\.\.?\//.test(source)) return;
        const base = new URL(importer, location.origin);
        const path = new URL(source, base).pathname;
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

Running the generated chunk prints `First note`.
To use an editor’s current contents, update the file map before starting the next build.
Package imports require a resolver and source provider for those packages.
