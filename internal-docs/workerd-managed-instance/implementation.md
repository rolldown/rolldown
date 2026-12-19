# Workerd Managed Instance: Implementation

> The rationale lives in [design.md](./design.md).

## Summary

`@rolldown/workerd` (`packages/workerd`) runs Rolldown on the single-thread
Emscripten binding linked for web pages and workers. Each `createInstance()`
owns an Emscripten module, an emnapi context and a linear memory.

```
  src/workerd.ts, src/workerd-build.ts     public entry: createInstance, build(), transform(), minify()
        │  each call: runOperation(rolldown build / transformSync / minifySync)
  src/workerd-managed-instance.ts          instance handle: operations, broken state, dispose()
        │  each operation enters its instance's exports in
        │  src/workerd-binding-proxy.ts          (the bundle's `binding.cjs`)
  src/workerd-emscripten-loader.js         re-exports createInstance of the generated loader
  src/emscripten-web/rolldown-binding.emscripten-deferred.js
        │                                  @napi-rs/cli loader: one Emscripten module and
        │                                  emnapi context per instance, dispose()
  src/workerd-wasm-trap-guard.ts           Emscripten `instantiateWasm`/`printErr` overrides:
                                           guards every call into the instance's wasm, caps memory
```

## Package build

- `pnpm --filter rolldown build-workerd-pkg:release` builds the native binding
  (`build.ts` runs on Rolldown itself), then
  `build-binding --target wasm32-unknown-emscripten`, then `build.ts` with
  `TARGET=workerd`.
- The Emscripten binding is linked only for web pages and workers: the package's
  napi config sets `wasm.emscripten.environment` to `web,worker`. Node.js keeps
  the WASI fallback. `build-binding.ts` writes it into `src/emscripten-web`
  (not committed), so its generated `binding.cjs` does not replace the native
  one. TypeScript reads `src/workerd-emscripten-loader.d.ts`, so type checks do
  not need those files.
- `build-binding.ts` builds std for `wasm32-unknown-emscripten` with
  `-Zbuild-std` (`RUSTC_BOOTSTRAP=1`, needs the `rust-src` component). Rustup's
  prebuilt std for this target matches an older Emscripten (the target's
  documentation installs 3.1.68), and Emscripten's ABI can change between
  versions. std, core and alloc get `opt-level = 3`, like the prebuilt std:
  `release-wasi`'s `"s"` made builds 2-4% slower. The binding then has no Wasm
  exception instructions at all (the prebuilt std kept 264 unused legacy `try`
  blocks under `panic=abort`).
- The crates that this target needs and that are not released yet (`napi` of
  napi-rs/napi-rs#3781, Tokio master with tokio-rs/tokio#8479, `oxc-browserslist` of
  oxc-project/oxc-browserslist#921) are patched in `.cargo/emscripten.toml`,
  which only `build-binding.ts` loads for this target. The native and WASI
  builds, which a release publishes, keep the released crates of `Cargo.lock`.
  The patched build resolves into its own lock file under the target directory,
  made from `Cargo.lock` with the patched crates updated: a patch is not used
  while the lock file has a newer version of its crate. A dependency moves only
  when a patch needs a newer version of it, and then to its newest release. The lock is kept per hash of
  `Cargo.lock` and the patches, so a later build reuses it, and
  `build-binding.ts` fails when Cargo did not use a patch. The resolve of std
  (`-Zbuild-std`) also gets the patches and warns that they are not used there.
- `bundleWorkerdEntry()` in `build.ts` bundles `src/workerd.ts` into one
  `workerd.mjs` with the loader, the glue and `@emnapi/runtime` inlined, and
  writes `workerd.d.mts`; the `.wasm` and `src/workerd-wasm.d.ts` are copied
  next to it. The package has no runtime dependencies.
- The Wasm export is `@rolldown/workerd/rolldown.wasm`: Wrangler matches its
  `CompiledWasm` rule (`**/*.wasm`) against the import specifier, so a subpath
  that does not end with `.wasm` would need a rule in every project.
- The pipeline imports `src/binding.cjs` at module evaluation, so the bundle
  aliases it to `src/workerd-binding-proxy.ts`: one `lazyExport` per
  `export const X = __napiExports.X` line of the generated
  `rolldown-binding.emscripten.mjs`, each forwarding to the instance entered by
  the running operation. `src/binding-magic-string.ts` (which patches a binding
  prototype at evaluation) is aliased to `src/workerd-magic-string-stub.ts`.

## Runtime behavior the binding needs

These come from `@napi-rs/cli` and `napi` (napi-rs/napi-rs#3781):

- **Init at module scope.** The hosted Tokio loop starts on first use, not at
  module registration: Tokio's `Builder` reads random bytes for its seed, and
  workerd forbids random values in a Worker's global scope.
- **Scheduling.** Without `setImmediate` (a page, a Web Worker, workerd
  without `nodejs_compat`), the glue and emnapi schedule on one
  `MessageChannel` per instance, and in workerd they do so even when
  `nodejs_compat` defines `setImmediate`, which is a timer of about 0.2 ms
  there. Before, a Web Worker fell back to `setTimeout(0)`, which browsers clamp
  to 4 ms once calls nest: builds were 2 to 6 times slower. In a page,
  Emscripten's own path left a `message` listener on the window that kept every
  disposed instance alive, and emnapi opened a new channel per call.

## Invariants

1. **One active instance per bundled copy.** The binding proxy routes the
   pipeline to one instance's exports at a time; entering another instance
   throws "Another workerd Rolldown instance is currently active".
2. **Operations.** `runOperation` enters the binding proxy synchronously,
   starts the call, and holds the instance until its result settles, so it
   covers `closeBundle` and a failed build. The JS of an operation that
   `dispose()` or a trap failed keeps running, and its binding calls go to the
   instance active by then. The workerd `build()` adds a last `options` hook
   that stops such a build before it creates a bundler there. Once the bundler
   exists, the build calls the objects of its own instance, whose closed guard
   stops them; only a function that keeps no state, such as the parser of
   `this.parse()`, can still run on the active instance.
3. **Dispose.** `dispose()` marks disposal as started. Operations still
   running reject, and the guard is closed so their wasm work stops where it
   is, as after a trap. Then it runs the loader's `dispose()`, closes the guard
   so objects kept from a build no longer enter the wasm, and drops the loader
   and the guard with the memory. The loader destroys the emnapi context even
   when draining fails, so a failed disposal still disposes the instance and
   only rejects with the error.
4. **No use after disposal starts, and no wasm call after a trap.**
5. **No tsconfig.** `build()` passes `tsconfig: false`, the only value its type
   allows. There is no file system to find or read one in, and each failed
   lookup in Emscripten's in-memory file system throws in JS: tsconfig
   discovery was half of the about 3,500 file lookups of a 1,500-module build.
6. **Plain results.** The workerd `build()` reads every output field into plain
   data while the instance is entered (`toPlainOutput`), so a kept result never
   calls into an instance that is disposed by then.
7. **No wait after a build.** emnapi releases a threadsafe function's
   references (the plugin hooks, and through them the build's plugin context
   data) in a later turn. That turn runs on the instance's `MessageChannel`,
   which workerd does not cancel when a request returns, so the operation ends
   with the build. A timer there would be cancelled with the request and leave
   the operation open.

## Traps

A trap (`unreachable` from a Rust abort on out-of-memory or panic, an
out-of-bounds access, V8's stack-overflow `RangeError`) unwinds the wasm frames
on the stack without running their cleanup, so the instance's memory and Rust
state can be inconsistent from then on. Without a guard, a trap in a build left
its promise pending: Emscripten stops running callbacks after an abort, so the
hosted Tokio loop never woke the build again, and in workerd the request hung.

- **Where the guard sits.** `guardedModule()` gives the deferred loader
  Emscripten's `instantiateWasm` option: it instantiates the module itself and
  hands the glue an instance whose function exports are guarded, and gives the
  function table an own `get()` that returns guarded functions (a Proxy would
  not pass for a `WebAssembly.Table`). Every call from the glue, emnapi, the
  hosted loop's callbacks and `malloc`/`free` goes through these. The module
  must export `memory` and `__indirect_function_table` under these names
  (`crates/rolldown_binding/build.rs` links at `-O1`, which keeps them), or
  `createInstance()` fails.
- **Guard.** A depth counter. An exception out of a guarded call latches the
  trap and calls the listeners. A nested guarded call rethrows it; the
  outermost one returns `undefined` to its caller (an emnapi turn, an
  immediate, a plugin), so nothing reaches the host as an uncaught exception.
  After the latch, or after `close()`, no guarded call enters wasm. A trap during the loader's
  registration makes `createInstance()` dispose the loader and throw. A failed instantiation
  rejects the promise that `instantiateWasm` returns, and the loader rejects with it.
- **Out of memory.** `printErr` keeps the tail of stderr, where Rust prints
  "memory allocation of N bytes failed" and an arena that cannot grow panics
  with "out of memory". The error then says the instance ran out of memory.
- **Memory cap.** `maximumMemoryPages` gives the instance's exported memory an
  own `grow()` that throws past the cap. Emscripten treats a throwing `grow()`
  as a full heap, so `malloc` fails and Rust aborts, as at the module's own
  maximum. A cap below the memory the module starts with fails `createInstance()`.
- **Instance.** The listener sets `broken` to an error naming the memory in use
  and the cap, with the trap as `cause`, rejects every running operation
  with it and releases it, as `dispose()` does: workerd never runs the
  `finally` of an operation whose request has ended, so waiting for it would
  keep the binding entered. Every later call rejects with the same error.

## Memory across builds

The native objects that JS gets during a build (plugin contexts, module infos,
rendered chunks, outputs) keep the build's data until the GC collects them, as
in the other bindings (see
[bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md)). The GC
does not see Wasm memory, so Wasm memory grows over the first builds on one
instance until a GC runs: 1,000 React modules went from 69 to 131 MiB over 15
builds, esbuild-wasm 0.28.2 from 79 to 139 MiB (local workerd, 2026-12-14).
rolldown/rolldown#12300 makes each build own that data and drop it when the build
ends, which keeps the same builds at 70 MiB.

## Tests

`packages/workerd-tests/suite.mjs` runs `packages/workerd/dist` in workerd
(Miniflare): output equal to native Rolldown with and without `nodejs_compat`,
an instance made at module scope and in a request, a result read after its
instance is disposed, overlapping builds, also from two requests whose hooks
wait on timers, `devtools`, `transform()` and `minify()`, `this.parse()`
in a plugin, a binary asset, `dispose()` during a build whose hook never
settles, a build disposed in its `options` hook, and a 10 MiB cap that breaks
the instance, after which a new instance builds again.
`packages/workerd-tests/web.mjs` builds in a Chrome page and in a Web Worker,
both without cross-origin isolation.

The `Emscripten` CI job (`.github/workflows/reusable-emscripten.yml`) builds
the package and runs both; it builds the CLI of napi-rs/napi-rs#3781 at the
revision `.cargo/emscripten.toml` pins until that CLI is released.

## Related

- [design.md](./design.md)
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md)
