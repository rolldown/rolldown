# @rolldown/workerd

Rolldown on single-thread WebAssembly (`wasm32-unknown-emscripten`). It needs no threads and no `SharedArrayBuffer`, so it runs where WebAssembly threads are not available, such as workerd (Cloudflare Workers) and web pages without cross-origin isolation. In workerd it needs the global `MessageChannel`: a compatibility date of 2025-08-15 or later, or the `expose_global_message_channel` flag. It needs no other compatibility flags.

In Node.js, use [`rolldown`](https://www.npmjs.com/package/rolldown).

```js
import { build, createInstance } from '@rolldown/workerd';
import wasmModule from '@rolldown/workerd/rolldown.wasm';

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

Wrangler loads `@rolldown/workerd/rolldown.wasm` as a compiled module with no extra configuration.

Create the instance once and pass it to every call, at module scope or in the first request. Builds on one instance may overlap. Only one instance can run builds at a time: a build on another instance rejects while one is running. Each instance has its own Wasm memory, so do not create one per request.

If an instance runs out of memory or crashes, its builds reject and `instance.broken` becomes `true`. A broken instance is never used again: dispose it and create a new one. Set `createInstance(wasmModule, { maximumMemoryPages })` (64 KiB pages) below your platform's memory limit, which also counts the JavaScript heap and the compiled module, so that an oversized build fails this way instead of the whole isolate.

A build whose plugin waits on a request that has ended never finishes, because workerd stops that request's work. It keeps its memory until the instance is disposed. To bound this, dispose the instance and create a new one when `instance.memoryBytes` passes a limit you choose.

The package exports `build`, `transform`, `minify` and `createInstance`. It has no file system, dev server or watch mode: modules come from plugins, and `tsconfig` is always `false` (pass TypeScript options through `transform`). In a web page, pass `await WebAssembly.compileStreaming(fetch(wasmUrl))` to `createInstance()`, where `wasmUrl` is the URL of `@rolldown/workerd/rolldown.wasm`.
