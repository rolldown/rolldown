# @rolldown/workerd

Rolldown on the single-thread WebAssembly build (`wasm32-wasip1`). It needs no threads and no `SharedArrayBuffer`, so it runs where WebAssembly threads are not available, such as workerd (Cloudflare Workers) and web pages without cross-origin isolation.

It uses less memory than [`@rolldown/browser`](https://www.npmjs.com/package/@rolldown/browser), which runs the multi-threaded build, but it builds more slowly. In Node.js, use [`rolldown`](https://www.npmjs.com/package/rolldown).

```js
import { build } from '@rolldown/workerd';
import wasmModule from '@rolldown/workerd/wasm';

export default {
  async fetch() {
    const { output } = await build({
      wasmModule,
      input: 'virtual:entry',
      plugins: [myVirtualFilesPlugin],
      output: { format: 'esm' },
    });
    return new Response(output[0].code);
  },
};
```

The package exports `build`, `transform`, `minify`, `createInstance` and `getWorkerdRuntimeStats`. It has no file system, dev server or watch mode: modules come from plugins. In a web page without a Wasm-aware bundler, pass `WebAssembly.compileStreaming(fetch(wasmUrl))` as `wasmModule`.

[Read the guide](https://rolldown.rs/guide/wasi) for instances, memory and the Wrangler setup.
