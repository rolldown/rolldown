# Workerd Managed Instance: Design

> How it works: [implementation.md](./implementation.md).

## Summary

`@rolldown/workerd` runs Rolldown where WebAssembly threads are not available:
workerd (Cloudflare Workers) and web pages without cross-origin isolation. It
uses the single-thread `wasm32-unknown-emscripten` binding, and a caller makes
an instance with `createInstance(wasmModule)` and passes it to `build()`,
`transform()` and `minify()`.

## Decisions

- **Its own package.** `@rolldown/browser` stays on the multi-threaded WASI
  build, with the full API, for pages that can be cross-origin isolated. The
  single-thread build is a different memory and speed trade-off, and has no
  file system, watcher or dev server.
- **Emscripten, not `wasm32-wasip1`.** The Cloudflare Workers team asked for
  Emscripten, which their toolchain is built around. With the same Rust code
  and settings it matched the `wasm32-wasip1` build in workerd on speed and
  memory (rolldown/rolldown#12212). Tokio stays the async runtime, hosted on
  the JavaScript event loop (tokio-rs/tokio#8479, napi-rs/napi-rs#3781).
- **One build for workerd and pages.** The binding is linked for the `web,worker`
  Emscripten environments: no Node.js file system and no `node:` imports, so a
  Worker needs no compatibility flags, and the same files run in a page or a Web
  Worker. There is no Node.js-linked Emscripten build: Node.js keeps the WASI
  fallback of the `rolldown` package.
- **Explicit instances.** A Worker isolate lives across many requests, and an
  instance whose Wasm trapped (out of memory, a panic) cannot run again. An
  explicit handle lets the caller see `broken`, dispose it and create a new one,
  instead of losing the isolate. A memory cap below the platform limit turns an
  oversized build into that recoverable error. `dispose()` does not wait for
  running builds, but fails them: a build can wait forever on a hook of a request
  that workerd cancelled, and waiting for it would lock the instance, and every
  other instance with it.

## Rejected alternatives

- **The Node.js-linked Emscripten build in workerd.** It needs `nodejs_compat`,
  whose `setImmediate` is a timer of about 0.2 ms; a build hops through it
  thousands of times. The init also read random bytes, which workerd forbids at
  module scope.
- **Hiding the instance behind a lazy global.** A trap would leave nothing to
  dispose and no way to tell the caller.

## Trade-offs kept for now

- **A forwarding proxy for the binding.** The JS pipeline imports `binding.cjs`
  as one module-level object, so the bundle routes each export through a
  `Proxy` to the instance of the running call, and one instance can run at a
  time. It also means a failed build's JS, which keeps running, calls whichever
  instance is active later. Giving the pipeline its binding as a value would
  remove all three, but touches every module that imports the binding.
- **The memory cap wraps `memory.grow`.** Emscripten grows the memory through
  that method, so a throw there fails an allocation like a full heap. A memory
  that the module imports, created with the cap as its `maximum`, would let
  the engine enforce it, but needs an `IMPORTED_MEMORY` link option from
  `@napi-rs/cli`.

## Unresolved Questions

- How the platform counts the memory of an isolate with a large grown Wasm
  memory, beyond the local workerd measurements.
- Whether to publish the package before the napi-rs and Tokio changes it
  depends on are released.
