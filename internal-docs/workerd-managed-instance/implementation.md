# Workerd Managed Instance: Implementation

> The rationale lives in [design.md](./design.md).

## Summary

`@rolldown/workerd` (`packages/workerd`) runs Rolldown on the single-thread
Emscripten binding linked for web pages and workers. It has the entries of
`rolldown` that work without Node.js, and in Node.js also the `rolldown` command.
Each instance owns an Emscripten module, an emnapi context and a linear memory.

```
  src/workerd/index.ts                     root entry: `rolldown`'s exports, createInstance,
        │                                  withInstance, getDefaultInstance
  src/workerd/start-default-instance-*.ts  imported first by the entries of each platform
  src/workerd/default-instance.ts          creates the default instance, replaces it when it ends
        │  each pipeline call goes through
  src/workerd/binding-proxy.ts             (the bundle's `binding.cjs`) to the instance that
        │                                  withInstance() entered, or to the default instance
  src/workerd/managed-instance.ts          instance handle: withInstance() calls, pending
        │                                  binding promises, broken state, dispose()
  src/workerd/emscripten-loader.js         re-exports createInstance of the generated loader
  src/emscripten-web/rolldown-binding.emscripten-deferred.js
        │                                  @napi-rs/cli loader: one Emscripten module and
        │                                  emnapi context per instance, dispose()
  src/workerd/wasm-trap-guard.ts           Emscripten `instantiateWasm`/`printErr` overrides:
                                           guards every call into the instance's wasm, caps memory
```

## Package build

- `pnpm --filter rolldown build-workerd-pkg:release` builds the native binding
  (`packages/rolldown/build.ts` runs on Rolldown itself), then
  `build-binding --target wasm32-unknown-emscripten`, then `build.ts` with
  `TARGET=workerd`. It needs emsdk and the `rust-src` component;
  `.github/workflows/reusable-emscripten.yml` has the exact steps.
- The Emscripten binding is linked for web pages and workers: the package's
  napi config sets `wasm.emscripten.environment` to `web,worker`.
  `build-binding.ts` writes it into `src/emscripten-web` (not committed), so its
  generated `binding.cjs` does not replace the native one. TypeScript reads
  `src/workerd/emscripten-loader.d.ts`, so type checks do not need those files.
  `wasm.threadlessInitialMemory` (128 pages, 8 MiB) is this build's initial
  memory; `wasm.initialMemory` is sized for the threaded WASI pool.
- `link-emscripten.mjs` is rustc's linker for this target. After the link above it
  links the same objects with `-sENVIRONMENT=node -sNODERAWFS=1` into
  `src/emscripten-node`, which takes about two seconds. Only the JavaScript glue
  differs, and the script fails if the `.wasm` does too. A second `napi build`
  would compile the Rust code again, and its `.wasm` came out different. rustc
  starts the script by its shebang, so this build needs macOS or Linux.
- `build-binding.ts` builds std for `wasm32-unknown-emscripten` with
  `-Zbuild-std` (`RUSTC_BOOTSTRAP=1`, needs the `rust-src` component). Rustup's
  prebuilt std for this target matches an older Emscripten (the target's
  documentation installs 3.1.68), and Emscripten's ABI can change between
  versions. std, core and alloc get `opt-level = 3`, like the prebuilt std:
  `release-wasi`'s `"s"` made builds 2-4% slower. The binding then has no Wasm
  exception instructions at all (the prebuilt std kept 264 unused legacy `try`
  blocks under `panic=abort`).
- `bundleWorkerdEntries()` in `packages/rolldown/build.ts` bundles the entries
  of `workerdEntries` with shared chunks, so they share one binding proxy and one
  default instance. The loader, the glue and `@emnapi/runtime` are inlined, and
  the package has no runtime dependencies. The `.wasm` and
  `src/workerd/wasm.d.ts` (as `workerd-wasm.d.ts`) are copied next to them, and
  the declarations come from the real modules.
- The entries that call the binding (the root, `experimental`, `parseAst`,
  `plugins`, `utils`) have a file per platform: a virtual module that imports the
  platform's `start-default-instance-*.ts` and re-exports the entry.

  | Condition | Files                | How the `.wasm` is loaded                               |
  | --------- | -------------------- | ------------------------------------------------------- |
  | `workerd` | `workerd/[name].mjs` | `import` of `@rolldown/workerd/rolldown.wasm`           |
  | `node`    | `node/[name].mjs`    | read from disk                                          |
  | `default` | `[name].mjs`         | `fetch` of `new URL('../<name>.wasm', import.meta.url)` |

  workerd and web pages share the other chunks. A page needs no bundler.

- The Node.js files are a build of their own, with the glue of
  `src/emscripten-node`, `node:` imports, the `config` entry and the CLI
  (`bin/cli.mjs` imports `node/cli.mjs`). `workerdNodeModules()` changes two things.
  The glue calls `fs.fstatSync()` for stdin, stdout and stderr when it starts,
  which fails in WebContainer with `EBADF`, so it gets a fallback. And the CLI
  starts the default instance with `commands/bundle`, not at its start, because it
  first sets the variables of `--environment`, and an instance reads the
  environment once.
- Emscripten's own `new URL('<name>.wasm', import.meta.url)` is removed from the
  glue. It is never used, as the loader gets a compiled module, but bundlers
  resolve it at build time, and there is no `.wasm` next to the chunk.
- The Wasm export is `@rolldown/workerd/rolldown.wasm`: Wrangler matches its
  `CompiledWasm` rule (`**/*.wasm`) against the import specifier, so a subpath
  that does not end with `.wasm` would need a rule in every project.
  `start-default-instance-workerd.ts` imports this export of its own package,
  which the build keeps external, so the app's bundler loads it like the app's own
  import.
  A relative import would not work: Rolldown renders an external path relative
  to where the importer sits among the inputs, as Rollup does, not relative to
  the output.
- The pipeline imports `src/binding.cjs` at module evaluation, so the bundle
  aliases it to `src/workerd/binding-proxy.ts`: one `lazyExport` per binding
  export of the generated `rolldown-binding.emscripten.mjs` that the proxy does
  not define itself, each forwarding to the instance of the call.
  `src/binding-magic-string.ts` (which patches a binding prototype at
  evaluation) is aliased to `src/workerd/magic-string-stub.ts`, so hooks get no
  `meta.magicString` and fall back as on Rollup, and `new RolldownMagicString()`
  throws. The binding has no file watcher, so `src/api/watch/index.ts` and
  `src/utils/notify.ts`, the watcher of `rolldown/utils`, are aliased to
  `watch-stub.ts` and `notify-stub.ts`, whose exports throw. `signal-exit` reads
  `process` at module evaluation, and `setup.ts` calls the binding then, before the
  default instance is ready, so both are marked side-effect free.

## Runtime behavior the binding needs

These come from `@napi-rs/cli` and `napi` (napi-rs/napi-rs#3781):

- **Init at module scope.** The hosted Tokio loop starts on first use, not at
  module registration: Tokio's `Builder` reads random bytes for its seed, and
  workerd forbids random values in a Worker's global scope.
- **Scheduling.** Without `setImmediate` (a page, a Web Worker, workerd
  without `nodejs_compat`), the glue and emnapi schedule on one
  `MessageChannel` per instance, and in workerd they do so even when
  `nodejs_compat` defines `setImmediate`, which is a timer of about 0.2 ms
  there. `setTimeout(0)` is clamped to 4 ms once calls nest (builds 2 to 6
  times slower in a Web Worker), Emscripten's own path in a page leaves a
  `message` listener on the window that keeps every disposed instance alive,
  and emnapi opens a new channel per call. workerd has a global
  `MessageChannel` from compatibility date 2025-08-15 (or with the
  `expose_global_message_channel` flag), and `createInstance()` throws without
  it: the glue would fall back to timers, which workerd cancels with their
  request, so the plugins of every build would stay alive (300 builds kept
  300 MiB) and builds ran about 4 times slower.

## Default instance

- `start-default-instance-*.ts` await `startDefaultInstance()` at the top level,
  so the default instance exists before the code importing the package runs. A
  failure to load the `.wasm` or to create the instance is not thrown there, so
  the Worker still starts; calls reject with the error, and
  `getDefaultInstance()` tries again.
- A Web Worker does not wait for a top-level `await`. It delivers the messages of
  the page meanwhile, and they are lost if the code that sets `onmessage` has not
  run yet.
- Synchronous calls work at module scope too. Rust's standard hash maps read a
  random seed on first use, which workerd forbids there, so `guardedModule()`
  falls back to `Math.random()`.
- workerd fails a module whose top-level `await` does not settle within the
  microtasks of its evaluation ("Top-level await in module is unsettled"), so
  creating an instance must not wait for a task, such as a `MessageChannel`
  message or a timer. Every Worker importing the package would fail to start,
  and so would the first test of the suite.
- The proxy routes a call to the exports that `withInstance()` entered, else to
  the default exports, else throws the stored error.
- When a trap or `dispose()` ends the default instance, the proxy gets the
  error "…a new one is being created. Retry the call" at once, so no call
  reaches the ended exports. The old instance is disposed, then a new one is
  created and its exports are set.

## Invariants

1. **One active instance per bundled copy.** The binding proxy routes the
   pipeline to one instance's exports at a time; entering another instance
   throws "Another workerd Rolldown instance is currently active".
2. **Operations.** `withInstance()` enters the binding proxy synchronously, runs
   the callback, and holds the instance until the callback's promise settles,
   so it covers `closeBundle` and a failed build. Its promise rejects at once
   when the instance ends. The JS of a failed operation keeps running, and its
   module-level binding calls go to the instance in use by then: the parser of
   `this.parse()` keeps no state, and the bundler it creates belongs to that
   instance. The objects that the build already holds belong to its own
   instance, whose end stops them (invariant 4).
3. **The instance owns its async runtime.** The proxy makes
   `startAsyncRuntime()` and `shutdownAsyncRuntime()` no-ops. A build of an
   ended instance still reaches `close()`, and with a forwarded call its
   release would stop the runtime of the instance in use, under that instance's
   running builds. The runtime goes with the instance's disposal.
4. **Binding calls of an ended instance.** `endAwareExports()` wraps every
   exported function, and the members of the exported classes in place (each
   instance has its own classes). Once the instance has ended, a call throws
   why; a call during which the wasm trapped throws the trap; and a promise
   that a call returned rejects, since the wasm work that would settle it never
   runs again. A failed build then ends instead of staying pending.
5. **Dispose.** `dispose()` marks disposal as started. If calls are running,
   the guard is closed first so their wasm work stops where it is, as after a
   trap. Operations and pending promises reject. Then it runs the loader's
   `dispose()`, closes the guard so objects kept from a build no longer enter
   the wasm, and drops the loader, the exports and the guard with the memory.
   The loader destroys the emnapi context even when draining fails, so a failed
   disposal still disposes the instance and only rejects with the error.
6. **No use after disposal starts, and no wasm call after a trap.**
7. **No tsconfig lookup by default in workerd and pages.** There `tsconfig`
   defaults to `false` (`import.meta.workerdBuild` in
   `bindingify-input-options.ts`, which is `false` in the Node.js files).
   There is no file system to find one in, and each failed lookup in
   Emscripten's in-memory file system throws in JS: a 1,500-module build took
   10-14% longer with the lookup (local workerd, 2026-12-21).
8. **No wait after a build.** emnapi releases a threadsafe function's
   references (the plugin hooks, and through them the build's plugin context
   data) in a later turn. That turn runs on the instance's `MessageChannel`,
   which workerd does not cancel when a request returns, so the operation ends
   with the build. A timer there would be cancelled with the request and leave
   the operation open.
9. **Outputs stay with their instance.** `trackOutputExternalMemory()` takes the
   outputs of a build, and only the instance that ran the build can unwrap them.
   Another instance can be in use when the build ends, so the proxy makes this
   call a no-op. emnapi only counts the size it reports.
10. **No file output in workerd and pages.** `RolldownBuild.write()` throws.
    Emscripten's in-memory file system would keep the files, and builds of other
    requests could read them.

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
  trap and calls `onTrap`. A nested guarded call rethrows it; the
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
- **Instance.** `onTrap` sets `broken` and ends the instance with an error
  naming the memory in use and the cap, with the trap as `cause`. Ending
  rejects every running operation and pending binding promise with it, and
  releases the binding, as `dispose()` does: workerd never runs the `finally`
  of an operation whose request has ended, so waiting for it would keep the
  binding entered. Every later call rejects with the same error. The default
  instance is then replaced (see "Default instance").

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
(Miniflare), `web.mjs` in a Chrome page and a Web Worker without cross-origin
isolation, and `node.mjs` its CLI on a project on disk. They compare the output
with native Rolldown, so the native package must be built too
(`just build-rolldown`).

The `Emscripten` CI job (`.github/workflows/reusable-emscripten.yml`) builds
the package and runs all three. `publish-workerd.yml` and
`publish-to-pkg.pr.new.yml` run the same job without caches and publish the
`dist` it tested (`upload-dist`). See `MAINTENANCE.md` for the release steps.

## Related

- [design.md](./design.md)
- [../bundler-data-lifecycle/implementation.md](../bundler-data-lifecycle/implementation.md)
