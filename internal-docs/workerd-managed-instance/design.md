# Workerd Managed Instance: Design

## Summary

Rolldown ships two Wasm packages, and the user picks one by memory and speed:

| Package             | Wasm build                         | Needs                                  | Trade-off                                              |
| ------------------- | ---------------------------------- | -------------------------------------- | ------------------------------------------------------ |
| `@rolldown/browser` | `wasm32-wasip1-threads` (threaded) | cross-origin isolation (COOP and COEP) | faster, more memory (1 GiB initial shared memory)      |
| `@rolldown/workerd` | `wasm32-wasip1` (single-thread)    | nothing                                | less memory (8 MiB initial memory), slower, no threads |

`@rolldown/browser` keeps the full API. `@rolldown/workerd` exports only the
managed-instance API from its root (`build`, `transform`, `minify`,
`createInstance`) and the `.wasm` file from `./wasm`.
It runs in runtimes without WebAssembly threads: workerd (Cloudflare Workers)
and web pages without cross-origin isolation. The machinery:
[implementation.md](./implementation.md).

## Decisions

1. **One Wasm build per package.** A threaded module cannot run without
   `SharedArrayBuffer`, and the two builds differ at compile time (see
   [async-runtime/design.md](../async-runtime/design.md), "Why two WASI
   artifacts"). So each package ships exactly one, and its name says which.
2. **`@rolldown/browser` stays as on main.** It is the threaded build with the
   same exports. A page that can be cross-origin isolated keeps its speed.
3. **`@rolldown/workerd` has no dev, HMR or watch API.** Those need threads or a
   file system. Its inputs come from plugins.
4. **The `rolldown` package publishes no threadless binding.** Its napi
   `targets` list only `wasm32-wasip1-threads`, so `napi pre-publish` adds no
   `@rolldown/binding-wasm32-wasip1` optional dependency and no root facade
   (`./workerd`, `./wasm`). Node.js falls back to the threaded build, which runs
   `CurrentThread` under `ROLLDOWN_RUNTIME=single`. The repo still builds the
   threadless binding for the `@rolldown/workerd` package and the threadless
   Node test lane.

5. **A trap breaks only its instance, for good.** When the instance's wasm
   traps (out of memory, a panic, a stack overflow), the builds running on it
   reject with one error that says what happened (for out of memory: the
   failed allocation, the memory in use and the maximum), every later call
   rejects with it, `dispose()` works, and another instance can run builds. A
   trap abandons wasm frames halfway, so the instance's memory and Rust state
   may be inconsistent; no new call enters it. The docs recommend one
   module-scope instance for the whole Worker, so a trap that pinned the
   instance would stop every later request until the isolate restarts.

## Rejected alternatives

- **A `wasmModule` option that makes a private instance per call.** Used per
  request, it breaks: two overlapping requests make two instances, and the
  second build rejects because only one instance can run builds at a time. Each
  private instance also keeps its memory until a host GC, which workerd rarely
  runs. It needed dispose retries and a rule for a dispose that fails after a
  failed build, which changed the user's `error.cause`. Every call takes a
  caller-owned `instance` instead.
- **One package with a `./workerd` subpath** (`@rolldown/browser/workerd`,
  what the PR first shipped). `@rolldown/browser` then had to pick one build
  for its root. With the threadless build, a page that can be isolated lost the
  threads. With both builds, the package carries two large `.wasm` files, and
  one name stands for two trade-offs.
- **`@rolldown/worker`.** "Worker" also means a Web Worker, a Node.js
  `worker_threads` worker and a Service Worker. Users would expect it to run
  in a Web Worker for threads, which is the opposite of what it is.
- **`@rolldown/edge`.** Edge runtimes differ (Vercel Edge, Deno Deploy, Netlify
  Edge), and only workerd is tested. The name also says nothing about plain
  web pages.
- **`@rolldown/cloudflare`.** A vendor name for a package that also serves
  ordinary web pages. workerd is the open-source runtime, and `workerd` is the
  export condition Cloudflare's bundlers resolve.

`@rolldown/workerd` matches that export condition and the runtime that CI tests
(`packages/workerd-tests`).

For traps (decision 5):

- **Keep using the instance after a trap.** Small builds often still work,
  but a lock, borrow or allocator update the trap abandoned can corrupt later
  results or trap again elsewhere.
- **Detect traps in Rust** (a panic hook, an allocator that records a failed
  allocation) and tell JavaScript before the abort. It misses traps no Rust
  code sees first: a stack overflow (V8's `RangeError` or an out-of-bounds
  access past the wasm stack) and a trap inside emnapi. The trap would still
  leave emnapi's turn as an uncaught exception, and nothing would keep later
  emnapi turns out of the dead instance.
- **Catch it in rolldown's own calls.** Most traps happen in emnapi's turns
  (host turns, plugin hooks), where no rolldown frame is on the stack.
- **Global error handlers** (`process.on('uncaughtException')`, a page's
  `error` event). They see every library's errors, change what the host does
  with them, and workerd has no such handler for a request.
- **Edit the deferred loader.** It is `@napi-rs/cli` output that every
  threadless build regenerates; the guard uses only emnapi's public
  `instantiateNapiModule` options instead.

## Unresolved Questions

- The trap guard is rolldown's: the workerd bundles route the deferred
  loader's `@napi-rs/wasm-runtime` import through it. The deferred loader (or
  emnapi) owns the JavaScript to wasm boundary, so the guard belongs there,
  where every napi-rs addon on workerd would get it.

- No CI lane runs `@rolldown/workerd` in a real browser page. A local
  Chromium check without cross-origin isolation passed (2026-12-06), but the
  browser-tests suite covers only `@rolldown/browser`.

## Related

- [implementation.md](./implementation.md): the machinery
- [async-runtime/design.md](../async-runtime/design.md): why two Wasm builds
- `docs/guide/wasi.md`: which package to use
