# Workerd Managed Instance Implementation

`@rolldown/workerd` (`packages/workerd`) runs rolldown on the threadless
`wasm32-wasip1` binding, in runtimes without WebAssembly threads: workerd and web
pages without cross-origin isolation. Each `createInstance()` owns its N-API state, emnapi context and
unshared memory. Why it is its own package: [design.md](./design.md).

```
  src/workerd.ts, src/workerd-build.ts     public entry: createInstance, build(), transform(), minify()
        │  each call: enterInstance → rolldown build / transformSync / minifySync → exitInstance
  src/workerd-managed-instance.ts          instance handle: build count, dispose gate
        │
  rolldown-binding.wasip1-deferred.js      cli loader: module check, fresh claimed Memory,
                                           per-instance hosts, settlement barrier, dispose()
```

- The deferred loader is `@napi-rs/cli` output, committed verbatim. The
  rolldown layer adds only whether a build uses the instance.
- `build.ts` `bundleManagedWorkerdLoaders()` bundles the entries self-contained
  (emnapi, wasm runtime, `buffer` polyfill) and aliases `src/binding.cjs` to
  `src/binding-workerd-proxy.ts`, which forwards each use to the entered
  instance: one `lazyExport` per name in the `napi-rs-artifact-metadata`
  header of the plain threadless loader `src/rolldown-binding.wasip1.cjs` (a
  missing header fails the build), minus the seven host exports and
  `getRuntimeCapabilities` (static while no instance is active).
- Consumers import the wasm under a `CompiledWasm` rule (`docs/guide/wasi.md`).

## Package build

- `build.ts` `TARGET=workerd` (`workerd-pkg`) runs only
  `bundleManagedWorkerdLoaders()` (`workerd.mjs`, `workerd.browser.mjs`,
  `workerd.d.mts`) and copies `rolldown-binding.wasm32-wasip1.wasm` and
  `workerd-wasm.d.ts` from `packages/rolldown/src` into `packages/workerd/dist`.
  The package has no runtime dependencies.
- Scripts: `build-workerd-pkg:debug|release` in `packages/rolldown` (threadless
  binding, then `build-node`); `build`, `build:release` and `build-node` (glue
  only) in `packages/workerd`; `just build-workerd`, `just build-workerd-release`.
- `napi.targets` in `packages/rolldown/package.json` lists only
  `wasm32-wasip1-threads`, so pre-publish adds no threadless binding package and
  no root facade. `build-binding.ts` still builds `--target wasm32-wasip1`.
  napi deletes an unlisted flavor's files on every other build and adds the
  flavor to the root loader when it builds it, so `build-binding.ts` sets files
  aside around the napi build: the threadless build keeps `binding.cjs`,
  `binding.d.cts` and `browser.js`; every other build keeps
  `rolldown-binding.wasip1*` and `rolldown-binding.wasm32-wasip1.*`.

## Invariants

1. **Fresh memory.** Every instance runs on a Memory no other instance used.
   The loader allocates and claims it; the entry forwards only the page counts,
   never a caller `memory`, because a second bundled copy of the entry has its
   own loader that would not know the Memory is in use.
2. **One active instance per bundled copy.** The binding proxy routes the
   pipeline to one instance's exports at a time; entering another instance
   throws "Another workerd Rolldown instance is currently active".
3. **Build count.** Each `build()` holds one count from `enterInstance` to
   `exitInstance` (a `finally`), so the count covers `closeBundle` and a failed
   build.
4. **Dispose gate.** `dispose()` rejects with "Cannot dispose this workerd
   Rolldown instance with N active binding operation(s) ..." while the count is
   above zero. Otherwise it sets the disposal-started flag, then runs the
   loader's `dispose()`; if that rejects, the handle stays undisposed and a
   later call retries.
5. **No use after disposal starts.** `enterInstance`, `build()` and the
   internal `instanceExports()` throw once the flag is set; `.memory` throws
   once disposal completed, and the handle drops the loader instance so it
   retains no memory.
6. **Private instance disposal.** `build({ wasmModule })` retries a rejected
   dispose of its private instance (the loader's retryable
   `ERR_NAPI_WASI_CLEANUP_PENDING`) a few macrotasks apart; if it still fails,
   the error is reported and the handle is dropped. When the build also
   failed, the build error is always what `build()` rejects with; the disposal
   error becomes its `cause`, or, if it already has one, an `AggregateError` of
   that cause and then the disposal error. A
   `cause` that refuses the assignment (read-only, getter-only, or a throwing
   setter) is redefined as a data property. A thrown value that is not an
   object, or whose `cause` cannot be read or can be neither assigned nor
   redefined (a frozen error, a non-extensible one with no own `cause`, or a
   non-configurable `cause` that refuses the assignment), drops the disposal
   error; nothing is thrown in its place (`attachDisposeError` in
   `workerd-build.ts`). A completed `dispose()` destroys the environment and
   drops the handle's loader reference; the Memory itself is reclaimed only
   once nothing references it and the host garbage-collects, which workerd
   rarely does. An instance dropped without a completed `dispose()` is
   reclaimed the same way (nothing in the loader or emnapi pins it), so
   keeping a stuck handle would not free it sooner; the entry holds no
   registry of them.

The public handle has no raw binding exports: only `build()`, `transform()` and
`minify()` reach them, and they count every use. Objects taken through the internal `instanceExports()`
before disposal keep the dead instance's own Memory alive until dropped; emnapi
refuses every `napi_*` call into the destroyed context, so they cannot reach
any live instance. `build()` copies the
result into plain data (`toPlainOutput` in `workerd-build.ts`), so a retained
result stays readable after disposal and keeps no instance alive.

What a plugin keeps still holds its binding wrapper, whose methods close over
the instance's emnapi env, so it keeps that instance's Memory alive. The native
data behind a wrapper waits for its GC finalizer, as on every other build.
V8 counts wasm memory as external memory, next to about 7.4 MiB for the
compiled module and 7.5 MiB for an instance. In workerd 2026-11-23 (V8 15.8.62)
grown memory is counted rounded up to a power of two (67 MiB counts as 128 MiB);
workerd 2026-07-30 (V8 15.0) counts the exact size. Wasm memory never shrinks,
so rebuilds on one instance keep its peak until the instance is dropped.
Freeing that data earlier is a separate change (#11899).

`build()` waits one macrotask before it returns. emnapi releases a threadsafe
function's references (the plugin hooks, and through them the build's plugin
context data) in a `setImmediate` task, and outside Durable Objects workerd
cancels a request's pending timers, `setImmediate` included, when the request
returns. One wait is enough: when `bundle.close()` resolves, only emnapi's final
`finalize` tasks are still queued, and a `setTimeout(0)` runs after them. Without
the wait, 15 strong references leaked per build (20 builds of 1000 modules: live
heap after GC 8.6 to 11.9 MiB; with it 8.4 to 9.6, the rest mostly emnapi's
free-id list). Running those tasks costs about 3 ms per build in workerd
2026-11-23 (a one-module build 8.9 to 12.2 ms).

## Tests

- `packages/workerd-tests/suite.mjs` (real workerd via Miniflare, against
  `packages/workerd/dist`). Before the cases it checks the bundle (no bare
  emnapi, wasm-runtime or Buffer import, both CurrentThread hosts) and packs the
  package to resolve `@rolldown/workerd` and `./wasm` under the `workerd`
  condition. Its last case runs `module-scope-worker.js`, the documented
  pattern: the instance is created while the module loads, where workerd
  allows no timers, random values or I/O, and two overlapping requests build
  on it.
- `memory.mjs`, against the source deferred loader by default: creates
  concurrent instances, checks that each has its own Memory, disposes each
  twice and checks that no instance stays live. It never runs a build.
  `--max-rss-growth-mb` adds an RSS limit; no CI step passes it.
- `packages/rolldown/tests/workerd-loader.test.ts` and `workerd-build.test.ts`
  need no build artifacts and run in `test:main`. `workerd-artifacts.test.ts`
  needs the single-thread `.wasm` and the built dist, and fails when either is
  missing, so `test:main` leaves it out and `test:workerd` runs it;
  `just test-workerd` runs it before `suite.mjs`. `exports-consistency.test.ts`
  pins the export map.
- CI: `reusable-wasi.yml` builds the glue after `just build-rolldown-wasi-single`
  and runs `test:workerd`, `suite.mjs` and `memory.mjs`. The
  `build-rolldown-workerd` job of `reusable-release-build.yml` builds the
  release package, runs `memory.mjs` against it and uploads `workerd-artifact`,
  which `publish-to-npm.yml` and `publish-to-pkg.pr.new.yml` publish.

Related: [async-runtime/implementation.md](../async-runtime/implementation.md)
(WASI artifacts and loaders), [async-runtime/design.md](../async-runtime/design.md)
(why the threadless artifact exists).
