# Workerd Managed Instance: Design

> How it works: [implementation.md](./implementation.md).

## Summary

`@rolldown/workerd` runs Rolldown where WebAssembly threads are not available:
workerd (Cloudflare Workers) and web pages without cross-origin isolation. It
uses the single-thread `wasm32-unknown-emscripten` binding and has the entries
and exports of `rolldown` that work without Node.js. Calls use a default
instance that the package creates when it is imported. A caller that needs a
memory cap creates its own instance with `createInstance()` and runs calls on it
with `withInstance()`. In Node.js it also has the `rolldown` command, to try the
binding on a project in StackBlitz.

## Goals

- Code written for `rolldown` runs unchanged, so that Vite can later build in
  workerd: Vite calls `rolldown()`, the Vite plugins of `rolldown/experimental`,
  `rolldown/utils` and `rolldown/parseAst`, some of them synchronously.

## Decisions

- **Its own package.** `@rolldown/browser` stays on the multi-threaded WASI
  build, with the full API, for pages that can be cross-origin isolated. The
  single-thread build is a different memory and speed trade-off, and has no
  watcher or dev server.
- **Emscripten, not `wasm32-wasip1`.** The Cloudflare Workers team asked for
  Emscripten, which their toolchain is built around. With the same Rust code
  and settings it matched the `wasm32-wasip1` build in workerd on speed and
  memory (rolldown/rolldown#12212). Tokio stays the async runtime, hosted on
  the JavaScript event loop (tokio-rs/tokio#8479, napi-rs/napi-rs#3781).
- **One build for workerd and pages.** The binding is linked for the `web,worker`
  Emscripten environments: no Node.js file system and no `node:` imports, so a
  Worker needs no compatibility flags, and the same files run in a page or a Web
  Worker.
- **Separate JavaScript for Node.js, with the same `.wasm`.** StackBlitz runs a
  project in Node.js, where the `rolldown` command needs the real file system. In
  Emscripten that is a link option which only changes the JavaScript glue, so
  Node.js gets its own glue and files, behind the `node` condition, and workerd
  and pages load none of them. It is only for trying the binding. The `rolldown`
  package keeps its WASI fallback.
- **The `rolldown` API, with no instance argument.** The package reuses the
  JavaScript pipeline of `rolldown` and exports the same names, so a caller
  needs no change. Each call finds its instance instead of taking one. A
  `workerd` condition in the `rolldown` package can later point at this
  package, so that `import 'rolldown'` in a Worker needs no alias.
- **A default instance, created at import and replaced when it ends.**
  Synchronous calls such as `parseAst()` cannot wait for an instance, so it must
  exist before the importing code runs: the entries create it with a top-level
  `await`. An instance whose Wasm trapped (out of memory, a panic) cannot run
  again, and a Worker isolate lives across many requests, so a new instance
  replaces it: the calls that were running reject with the trap, and the isolate
  keeps working.
- **Each platform loads the `.wasm` its own way.** workerd forbids compiling Wasm
  at runtime, so there the app's bundler imports it as a module. Bundlers do not
  agree on such an import for web pages, but they do handle
  `new URL('<file>', import.meta.url)`, so a page fetches that, as
  `@rolldown/browser` does. Node.js reads the file.
- **Explicit instances for control.** `createInstance()` takes a memory cap
  below the platform limit, which turns an oversized build into a recoverable
  error, and `withInstance()` runs calls on it. `dispose()` does not wait for
  running calls, but fails them: a build can wait forever on a hook of a request
  that workerd cancelled, and waiting for it would lock the instance, and every
  other instance with it.
- **Every promise of an ended instance settles.** Once a trap or `dispose()`
  ends an instance, the promises of its binding calls reject, since the Wasm
  work that would settle them never runs again. Calls of the default instance
  run outside any `withInstance()`, so nothing else would end them.
- **Its own `0.x` versions for now.** A release is cut whenever a build is worth
  testing, not with `rolldown`, so that testing moves faster than Rolldown's
  releases.

## Rejected alternatives

- **The Node.js-linked Emscripten build in workerd.** It needs `nodejs_compat`,
  whose `setImmediate` is a timer of about 0.2 ms; a build hops through it
  thousands of times. The init also read random bytes, which workerd forbids at
  module scope.
- **Only `build()`, `transform()` and `minify()`, each with an `instance`
  option.** The first API of the package. Code written for `rolldown` would need
  changes, and Vite uses much more of the API.
- **A default instance created on first use.** Creating an instance is
  asynchronous, so a synchronous call before the first asynchronous one would
  fail. The first API rejected any hidden instance, because a trap would leave
  nothing to dispose and no way to tell the caller. Replacing the instance, and
  rejecting the promises of its calls, answer both.

## Trade-offs kept for now

- **A forwarding proxy for the binding.** The JS pipeline imports `binding.cjs`
  as one module-level object, so the bundle routes each export through a
  `Proxy` to the instance that `withInstance()` entered, or else to the default
  instance. So one instance runs at a time, and while a `withInstance()` call
  runs, calls without it use its instance too. A failed call's JS, which keeps
  running, also calls whichever instance is in use later. Giving the pipeline
  its binding as a value would remove all three, but touches every module that
  imports the binding.
- **The default instance costs everyone who imports the package.** Its creation
  runs at startup, and its memory starts at 8 MiB, even without a build. A page
  also downloads the `.wasm` then, even if it only uses its own instances.
- **The memory cap wraps `memory.grow`.** Emscripten grows the memory through
  that method, so a throw there fails an allocation like a full heap. A memory
  that the module imports, created with the cap as its `maximum`, would let
  the engine enforce it, but needs an `IMPORTED_MEMORY` link option from
  `@napi-rs/cli`.

## Unresolved Questions

- A file system for the Rust side in workerd and pages (module resolution,
  tsconfig, `write()`), which Vite needs. Emscripten's file system is linked but
  empty.
- Watch mode in Node.js. The file watcher needs threads.
- A memory cap for the default instance.
- How the platform counts the memory of an isolate with a large grown Wasm
  memory, beyond the local workerd measurements.
- When the package moves to Rolldown's version and release.
