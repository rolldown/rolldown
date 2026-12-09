# WASI and workerd support

Pick the package by where Rolldown runs:

| Package             | Build                                         | Runs in                                                                                                      |
| ------------------- | --------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| `rolldown`          | Native binary                                 | Node.js                                                                                                      |
| `@rolldown/browser` | Multi-threaded Wasm (`wasm32-wasip1-threads`) | Web pages with cross-origin isolation                                                                        |
| `@rolldown/workerd` | Single-thread Wasm (`wasm32-wasip1`)          | Runtimes without WebAssembly threads: workerd (Cloudflare Workers), web pages without cross-origin isolation |

The two Wasm packages trade speed for memory. Pick the one that fits:

- `@rolldown/browser` uses threads and shared memory. It builds faster and uses
  more memory: its Wasm memory starts at 1 GiB. Shared memory needs
  `SharedArrayBuffer`, so serve the page with
  `Cross-Origin-Opener-Policy: same-origin` and
  `Cross-Origin-Embedder-Policy: require-corp`. It has the `rolldown` API,
  `watch()` included (see the [support matrix](#support-matrix)).
- `@rolldown/workerd` has no threads and needs no cross-origin isolation. It
  uses less memory (an instance starts at 8 MiB) and builds more slowly. It has
  `build()`, `transform()` and `minify()`, with no file system, dev server or
  watch mode. See [`@rolldown/workerd`](#rolldown-workerd) below.

In Node.js, `rolldown` falls back to the threaded Wasm package
(`@rolldown/binding-wasm32-wasi`) when no native binary fits. Set
`NAPI_RS_FORCE_WASI=error` to always load that build. Rolldown then never
falls back to the native binary.

## Runtime flavors

The threaded build defaults to the `MultiThread` flavor. Set
`ROLLDOWN_RUNTIME=single` to run it on `CurrentThread`. The threaded build
starts with 1 GiB of memory, and its heap can grow to just under 2 GiB.

The threadless build (`@rolldown/workerd`) always runs `CurrentThread`, and the
native binary always runs `MultiThread`. Both ignore `ROLLDOWN_RUNTIME`.

### Environment variables

The binding reads these once, when it loads. Later changes have no effect.

- `ROLLDOWN_RUNTIME` (threaded build only): `current`, `current-thread`,
  `single` or `single-thread` selects `CurrentThread`; `multi` or
  `multi-thread` selects `MultiThread`. Other values keep the default.
- `ROLLDOWN_WORKER_THREADS`: the number of scheduler workers. On threaded WASI
  `4` built big projects faster than the default `2` on macOS, for more CPU and
  memory.
- `TOKIO_WORKER_THREADS` (native only): used when `ROLLDOWN_WORKER_THREADS` is
  unset, `0` or not a positive integer.
- `ROLLDOWN_MAX_BLOCKING_THREADS` (native only): the most threads that read
  source files. The pool starts with `min(4, CPUs / 2)` threads, at least 1,
  and adds threads only when reads are slow, up to this number (default: 4 on
  macOS, and the CPU count, from 4 to 32, elsewhere).

| Setting                    | Value                                                                           |
| -------------------------- | ------------------------------------------------------------------------------- |
| Native default workers     | One per available CPU (affinity, cgroup quota)                                  |
| Native async lanes         | 6 on macOS when there are more workers, else every worker                       |
| Threaded WASI workers      | 2 by default; `ROLLDOWN_WORKER_THREADS` is clamped to 2 to 4                    |
| `MultiThread`              | At least 2 workers; blocking tasks are limited to one less than the async lanes |
| `CurrentThread`            | 1 worker and 1 blocking task                                                    |
| `ROLLDOWN_*` thread counts | `0` or a non-number keeps the default; worker counts are capped at 256          |

## Support matrix

Call `getRuntimeSupport()` from `rolldown/experimental` or
`@rolldown/browser/experimental` to check the loaded build instead of guessing
from environment variables. Its field names are in parentheses below. Threaded
WASI is the Node.js fallback and `@rolldown/browser`.

| Feature (field)                   | Native | Threaded WASI                  | `@rolldown/workerd` |
| --------------------------------- | ------ | ------------------------------ | ------------------- |
| One-shot `rolldown()` / `build()` | Yes    | Yes                            | `build()`           |
| `dev()` (`dev`)                   | Yes    | Yes on `MultiThread` (default) | No                  |
| `watch()` (`watch`)               | Yes    | Yes on `MultiThread` (default) | No                  |

Unsupported features throw `ERR_ROLLDOWN_UNSUPPORTED_RUNTIME_FEATURE` before
any work starts, so they fail at once instead of hanging.

`watch()` works on threaded WASI in Node.js, in WebContainer and in a
cross-origin isolated web page. Wasm gets no file change events from the
system, so the watcher checks every watched file every 100 ms, on its own
Worker. The first rebuild also starts the runtime's timer thread, one more
Worker. Idle CPU use grows with the number of watched files. Set
[`watch.watcher.pollInterval`](/reference/InputOptions.watch) to check less
often.

`viteImportGlobPlugin()` does not follow directory symlinks on WASI.

## `@rolldown/workerd`

`@rolldown/workerd` bundles in memory with the usual `input`, `plugins` and
`output` options. In Cloudflare Workers:

```js
import wasmModule from '@rolldown/workerd/wasm';
import { build, createInstance } from '@rolldown/workerd';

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

- Create the instance at module scope, as above, and share it across requests.
  `createInstance()` needs no timers, random values or I/O, which workerd does
  not allow outside a handler.
- Each `createInstance()` call has its own Wasm memory and runtime, but only one
  instance can run builds at a time: builds on the same instance may overlap,
  and a build on another instance rejects.
- To release an instance, wait for its builds to settle, then
  `await instance.dispose()`. It rejects while a build is running; if cleanup
  itself rejects, call it again.
- If an instance runs out of memory or crashes, it is broken and you need a
  new one. See [When an instance breaks](#when-an-instance-breaks).
- `meta.magicString` is not available on this build. Reading it in `transform`
  or `renderChunk` throws. Return `{ code }` from the hook instead.

In a web page, fetch and compile the Wasm file (`@rolldown/workerd/wasm`)
yourself, then pass the module the same way. `wasmUrl` is where the page serves
that file:

```js
const wasmModule = await WebAssembly.compileStreaming(fetch(wasmUrl));
```

`transform()` and `minify()` work on one file, like esbuild's `transform`.
They take the same `instance` option as `build()`. Nothing is read from disk,
so pass `tsconfig` as inline options when you need it:

```js
import { minify, transform } from '@rolldown/workerd';

const { code, errors } = await transform('input.tsx', source, {
  instance,
  jsx: { runtime: 'automatic' },
  target: 'es2020',
});
const minified = await minify('input.js', code, { instance });
```

Syntax errors come back in `errors`; they are not thrown.

Hooks can await host I/O, so a plugin can load modules with `fetch` from a CDN,
KV or R2 the way an esbuild-wasm Worker does. Rolldown loads sibling imports
concurrently.

Coming from esbuild-wasm (note that Rolldown's JSX default is the automatic
runtime; pass `jsx: { runtime: 'classic' }` for esbuild's `React.createElement`
output):

| esbuild-wasm                                                  | `@rolldown/workerd`                                            |
| ------------------------------------------------------------- | -------------------------------------------------------------- |
| `initialize({ wasmModule })`                                  | `const instance = await createInstance(wasmModule)`            |
| `build({ entryPoints, bundle: true, write: false, plugins })` | `build({ instance, input, plugins, output })`                  |
| plugin `onResolve` / `onLoad`                                 | plugin `resolveId` / `load`                                    |
| `onLoad` returns `{ contents, loader: 'ts' }`                 | `load` returns `{ code, moduleType: 'ts' }`                    |
| `result.outputFiles[0].text`                                  | `result.output[0].code`                                        |
| `transform(code, { loader: 'tsx' })`                          | `transform('input.tsx', code, { instance })`, or `lang: 'tsx'` |
| `transform(code, { minify: true })`                           | `minify('input.js', code, { instance })`                       |

Configure Wrangler to import the Wasm file as a precompiled module. The loader
rejects byte buffers, URLs and `Response` objects, because workerd does not
allow compiling Wasm at runtime.

```json
{
  "rules": [
    {
      "type": "CompiledWasm",
      "globs": ["**/*.wasm"],
      "fallthrough": true
    }
  ]
}
```

### Memory

An instance starts with 8 MiB of Wasm memory (a 4 MiB stack, static data and
some room) and grows as a build needs it;
`createInstance(module, { initialMemoryPages, maximumMemoryPages })` sizes it
in 64 KiB pages; `initialMemoryPages` must be at least 128.
`instance.memoryBytes` reports address space, not the memory the platform
counts.

By default the memory can grow to 4 GiB (65536 pages), more than a Worker can
use. Set `maximumMemoryPages` below your platform's limit, with room left for
the JavaScript heap. A build that needs more memory then fails and breaks only
its instance (see [below](#when-an-instance-breaks)), instead of running into
the platform's limit. To choose the value, build your largest expected input a
few times on one instance, read `instance.memoryBytes`, and leave room for
larger inputs. For example, 1024 pages is 64 MiB.

A build frees its Wasm memory when it finishes, so the next builds reuse it and
the instance stays close to the size of its largest build. Two copies of
three.js with `minify` and source maps needed 86.9 MiB after the first build
and 88.1 MiB after the tenth, in workerd. Wasm memory never shrinks, so an
instance keeps that size until you dispose it.

Results are plain JavaScript data. The data that hooks get, such as module info,
rendered chunks and the bundle in `generateBundle`, is read from the build when
a hook reads it. A value read during the build stays readable, but one read for
the first time after the build finishes throws, and so does a plugin context
that a plugin keeps: `This plugin context or build data can no longer be used
because its build has finished`.

Cloudflare Workers limits the JavaScript heap and Wasm memory of an isolate to
128 MB. Test representative bundles with `wrangler dev` before production, and
watch the memory metrics after you deploy. See the Cloudflare documentation for
[memory profiling](https://developers.cloudflare.com/workers/observability/dev-tools/memory-usage/),
[memory metrics](https://developers.cloudflare.com/workers/observability/metrics-and-analytics/#memory-usage),
and [platform limits](https://developers.cloudflare.com/workers/platform/limits/#memory).

### When an instance breaks

If an instance runs out of Wasm memory, or its Wasm code crashes, the instance
is broken. Its memory may be in a bad state, so Rolldown does not use it again:

- Every build running on it rejects with the same error, for example:
  `The workerd Rolldown instance ran out of memory: allocating 1717787 bytes failed with 9.3 MiB of Wasm memory in use (maximum 10 MiB). It cannot be used again: dispose() it and create a new instance.`
  The error's `cause` is the Wasm error.
- `instance.broken` is `true`. Every later `build()`, `transform()` and
  `minify()` call on it rejects with the same error.
- `instance.dispose()` works right away, and a new instance can run builds.

With one shared instance, replace it once, even when several requests see the
error:

```js
// 64 MiB, sized as described in Memory above.
const instanceOptions = { maximumMemoryPages: 1024 };
let instance = await createInstance(wasmModule, instanceOptions);
let replacing;

async function liveInstance() {
  if (instance.broken) {
    replacing ??= instance
      .dispose()
      .then(() => createInstance(wasmModule, instanceOptions))
      .then((fresh) => {
        instance = fresh;
      })
      .finally(() => {
        replacing = undefined;
      });
    await replacing;
  }
  return instance;
}

export default {
  async fetch() {
    const { output } = await build({
      instance: await liveInstance(),
      input: 'virtual:entry',
      plugins: [myVirtualFilesPlugin],
    });
    return new Response(output[0].code);
  },
};
```
