# ClassicBundler

## Summary

`ClassicBundler` is the Rollup API compatibility wrapper for one-time builds. It lives in the NAPI binding layer and implements the two-step `build()` + `write()`/`generate()` pattern that Rollup exposes. Each call creates a completely fresh `BundleFactory` and `Bundle` with no shared state — no caching, no incremental rebuilds.

## The Rollup API Compatibility Problem

Rollup's JS API is:

```javascript
const bundle = await rollup(inputOptions); // build step
await bundle.write(outputOptions); // output step
bundle.close(); // cleanup
```

This is a **two-step pattern**: the build is separate from the output. Rolldown's internal `Bundle` combines both into a single operation (`write()` or `generate()` consumes the bundle). `ClassicBundler` bridges this gap by providing the Rollup-compatible surface while delegating to Rolldown's internals.

## Struct

```rust
// crates/rolldown_binding/src/classic_bundler.rs
pub struct ClassicBundler {
    session_id: Arc<str>,
    debug_tracer: Option<rolldown_devtools::DebugTracer>,
    session: rolldown_devtools::Session,
    closed: bool,
    last_bundle_handle: Option<BundleHandle>,
}
```

Each `create_bundle()` call:

1. Checks the `closed` flag — rejects if already closed
2. Creates a **fresh `BundleFactory`** with the provided options and plugins
3. Creates a `Bundle` with `FullBuild` mode and **no cache** (`None`)
4. Stores the `BundleHandle` for later cleanup

There is no persistent state between builds. No `ScanStageCache`, no shared resolver, no reused factory.

## Key Differences from Bundler

| Aspect             | `Bundler`                    | `ClassicBundler`                   |
| ------------------ | ---------------------------- | ---------------------------------- |
| Location           | `crates/rolldown/`           | `crates/rolldown_binding/`         |
| BundleFactory      | Created once, reused         | Fresh each `create_bundle()` call  |
| ScanStageCache     | Persisted across builds      | None                               |
| SharedResolver     | Shared, cache survives       | Fresh each build                   |
| Incremental builds | Supported                    | Not supported                      |
| Use case           | Watch mode, dev mode, HMR    | Rollup-compatible `rollup()` API   |
| Close semantics    | Being refactored (see below) | User-facing `closed` flag, correct |

## Close Mechanism

The `closed` flag on `ClassicBundler` is **user-observable** — it's what `RolldownBuild.closed` checks in the JS API. This is correct and stays:

```rust
pub fn close(&mut self) -> impl Future<Output = anyhow::Result<()>> + Send + 'static {
    self.closed = true;
    // calls plugin_driver.close_bundle(None) on the last bundle handle
}

pub fn closed(&self) -> bool {
    self.closed
}
```

This is fundamentally different from `Bundler.closed`:

- **`ClassicBundler.closed`** — User-facing API contract. "This build result is done, don't call write/generate again." Correct.
- **`Bundler.closed`** — Internal hack. Exists to gate `closeBundle` calls, but `closeBundle` is a per-build concern that should live on `Bundle`. Being removed — see [rust-bundler.md](../rust-bundler/implementation.md).

`close()` takes the last `BundleHandle` (`take`, not `clone`), so the first close releases it instead of retaining it until the N-API finalizer. A second native close finds no handle and does not run `closeBundle` again. `closeBundle` runs under `catch_unwind`, so a panicking hook becomes an error.

A second native close does not wait for the first one's `closeBundle`. `RolldownBuild.close()` keeps the first close promise, and later calls wait for it and resolve. The first call runs `BindingBundler.close()` and releases the async runtime holder (`shutdownAsyncRuntime`) in `finally`. If an output build through `generate()` or `write()` has failed on that object, `close()` suppresses errors from native cleanup so that the caller's `finally` block preserves the output error. The `scan()` API also suppresses a cleanup error when scanning fails.

When the scan fails, `closeBundle` runs with the build error as its argument. If the hook fails too, only the build error is reported. The plugins after the failed one were not called, so the hooks run again on close, without the error. Watch's `result.close()` and the dev engine report their close errors separately from the build diagnostics.

On wasm with `tokio_unstable`, each `spawn_boxed_future()` call also holds the shared runtime; napi's finalize callback releases it on the JavaScript thread once the call's promise resolves or rejects. So a method called after its object's `close()` reaches its closed-state check instead of spawning onto a stopped runtime. `BindingPluginContext.resolve()` and `.load()` use the same helper, so a plugin context kept past its owner's close behaves the same way.

At the end of its close future, `BindingBundler.close()` also requests the release of the JS functions of the options. The release waits for each build that started before the close. See [bundler-data-lifecycle](../bundler-data-lifecycle/implementation.md#js-callback-lifetime).

## Related

- [rust-bundler](../rust-bundler/implementation.md) — Long-lived bundler for watch/dev/HMR
- `crates/rolldown_binding/src/classic_bundler.rs` — Implementation
