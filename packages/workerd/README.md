# @rolldown/workerd

Rolldown on the single-thread WebAssembly build (`wasm32-wasip1`). It needs no threads and no `SharedArrayBuffer`, so it runs where WebAssembly threads are not available, such as workerd (Cloudflare Workers) and web pages without cross-origin isolation.

It uses less memory than [`@rolldown/browser`](https://www.npmjs.com/package/@rolldown/browser), which runs the multi-threaded build, but it builds more slowly. In Node.js, use [`rolldown`](https://www.npmjs.com/package/rolldown).

```js
import { build, createInstance } from '@rolldown/workerd';
import wasmModule from '@rolldown/workerd/wasm';

// One instance for the whole Worker, shared by every request.
const instance = await createInstance(wasmModule);

export default {
  async fetch() {
    const { output } = await build({
      instance,
      input: 'virtual:entry',
      plugins: [myVirtualFilesPlugin],
      output: { format: 'esm' },
    });
    return new Response(output[0].code);
  },
};
```

Create the instance once, at module scope, and pass it to every call. Builds on one instance may overlap. Only one instance can run builds at a time: a build on another instance rejects while one is running. Each instance also has its own Wasm memory, so do not create one per request.

If an instance runs out of memory or crashes, its builds reject and `instance.broken` becomes `true`. A broken instance is never used again: dispose it and create a new one. Set `createInstance(wasmModule, { maximumMemoryPages })` below your platform's memory limit, so that an oversized build fails this way.

The package exports `build`, `transform`, `minify` and `createInstance`. It has no file system, dev server or watch mode: modules come from plugins. In a web page without a Wasm-aware bundler, pass `await WebAssembly.compileStreaming(fetch(wasmUrl))` to `createInstance()`.

[Read the guide](https://rolldown.rs/guide/wasi) for instances, memory and the Wrangler setup.
