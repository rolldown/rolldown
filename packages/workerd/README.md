# @rolldown/workerd

Rolldown on single-thread WebAssembly (`wasm32-unknown-emscripten`). It needs no threads and no `SharedArrayBuffer`, so it runs where WebAssembly threads are not available, such as workerd (Cloudflare Workers) and web pages without cross-origin isolation. In workerd it needs the global `MessageChannel`, which takes a compatibility date of 2025-08-15 or later, or the `expose_global_message_channel` flag. It needs no other compatibility flags.

In Node.js, use [`rolldown`](https://www.npmjs.com/package/rolldown). This package runs there too, to try it in [StackBlitz](#in-stackblitz).

The package has the entries of `rolldown` that work without Node.js, with the same exports: `@rolldown/workerd`, `/experimental`, `/utils`, `/parseAst`, `/filter`, `/plugins` and `/getLogFilter`. In Node.js it also has `/config`.

The package is in testing and has its own `0.x` versions, which can contain breaking changes. `VERSION` is not the version of this package. It is the Rolldown version and commit that the package was built from, such as `1.5.1+commit.61f1ad8`.

## In workerd

```js
import { rolldown } from '@rolldown/workerd';

export default {
  async fetch() {
    const bundle = await rolldown({ input: 'virtual:entry', plugins: [myVirtualFilesPlugin] });
    try {
      const { output } = await bundle.generate({ format: 'esm' });
      return new Response(output[0].code);
    } finally {
      await bundle.close();
    }
  },
};
```

The package creates one instance when it is imported, and every call uses it. The instance has its own Wasm memory, and Wrangler loads its Wasm module, `@rolldown/workerd/rolldown.wasm`, with no extra configuration.

If the instance runs out of memory or crashes, the calls running on it reject, and a new instance replaces it. Calls made while the new one is created reject too, so retry them. `await getDefaultInstance()` returns the instance once it is ready. You can dispose it, for example once `memoryBytes` passes a limit you choose, and a new one replaces it too.

## Your own instances

The default instance has no memory cap. To fail an oversized build before it reaches your platform's memory limit, create an instance with a cap and run the calls on it with `withInstance()`:

```js
import { build, createInstance, withInstance } from '@rolldown/workerd';
import wasmModule from '@rolldown/workerd/rolldown.wasm';

const instance = await createInstance(wasmModule, { maximumMemoryPages: 1600 });

const code = await withInstance(instance, async () => {
  const { output } = await build({ input: 'virtual:entry', plugins: [files], write: false });
  return output[0].code;
});
```

`withInstance()` runs the calls of its callback on the instance until the promise that the callback returns settles. Read the results inside the callback, because objects from an instance can no longer be read once it is disposed. Only one instance can be in use at a time. While a `withInstance()` call runs, a call on another instance rejects, and calls made without `withInstance()` use its instance too.

If the instance crashes or reaches `maximumMemoryPages` (64 KiB pages), its calls reject and `instance.broken` becomes `true`. A broken instance is never used again. Dispose it and create a new one. Set the cap below your platform's memory limit, which also counts the JavaScript heap and the compiled module. Each instance has its own Wasm memory, so do not create one per request.

## In a web page

The same code runs in a web page or a Web Worker. The package fetches its Wasm module when it is imported. A Web Worker loses the messages it gets before that import finishes, so let it tell the page when it is ready.

## In StackBlitz

Install the package as `rolldown` to run your project's `rolldown` command with it:

```json
{
  "scripts": {
    "build": "rolldown -c"
  },
  "devDependencies": {
    "rolldown": "npm:@rolldown/workerd@latest"
  }
}
```

There it reads and writes your files, and finds your `tsconfig.json`, like `rolldown`.

## Limits

There is no dev server or watch mode, and `watch()` throws.

In workerd and web pages there is no file system. `write()` and `build()` without `write: false` throw. Modules come from plugins, and no tsconfig file is found (pass TypeScript options through `transform`).

There is no native MagicString, so hooks get no `meta.magicString`, and `new RolldownMagicString()` throws. Use the [`magic-string`](https://www.npmjs.com/package/magic-string) package instead.

A build whose plugin waits on a request that has ended never finishes, because workerd stops that request's work. It keeps its memory until its instance is disposed. If it runs inside `withInstance()`, no other instance can be used until then, not even the default one.
