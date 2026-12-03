# Devtools — Design & Future Directions

> Implementation map — output format, architecture, action catalog, codegen, and the consumer side: see [implementation.md](./implementation.md).

## Summary

Rolldown devtools is a tracing-based system that emits structured build-time data (module graphs, chunk graphs, plugin hook calls, generated assets) to disk so that external tools (e.g. Vite devtools) can consume it to provide debugging, profiling, and visualization experiences.

## Future Directions

### Plugin-Supplied Metadata

Consumers cannot always tell what a virtual module is or which package a plugin came from. Rolldown lets plugins attach descriptive metadata to both, so the devtools output can surface richer, human-authored context. The metadata is informational and does not affect bundling. See vitejs/devtools [#171](https://github.com/vitejs/devtools/issues/171) (module descriptions) and [#172](https://github.com/vitejs/devtools/issues/172) (plugin package name).

**Author-facing contract (already typed in `packages/rolldown`):**

- **Module description** — plugins return a top-level `description` from the `resolveId`/`load`/`transform` hooks. It is a direct optional field on `ModuleOptions` (so it is also readable via `this.getModuleInfo`) and works for dynamically-generated virtual modules.
- **Plugin metadata** — plugins set `meta.packageName`, `meta.version`, and `meta.description` on the plugin object (`PluginMeta`).

These fields are all optional and inert to bundling. They are general-purpose descriptive metadata; the tracing layer is one consumer that forwards them to tools such as Vite devtools.

**Emission side (not yet wired):** the trace actions need to carry these values so consumers actually receive them.

- `SessionMeta.plugins[]` (`PluginItem` in `rolldown_devtools_action`) should gain `package_name: Option<String>`, `version: Option<String>`, and `description: Option<String>`, populated by reading each plugin's `meta` when the session meta is emitted.
- Module descriptions should be attached where per-module data is emitted (e.g. `HookLoadCallEnd` / `ModuleGraphReady`), read from the module's resolved `description`.

Until that plumbing lands, setting the fields is a no-op beyond type-checking; the contract is defined first so plugin authors and consumers can align on the shape.

### Performance

The initial implementation prioritized unblocking consumability — getting structured data out to disk so that external tools could start building on it. Performance was explicitly not a priority at that stage.

Now that the system is in use, it's a major issue. On large projects, enabling devtools causes builds to become incredibly slow. The main bottlenecks:

- **Synchronous JSON serialization on the hot path.** Every `trace_action!` call serializes the action struct to JSON via `serde_json::to_string`, then the formatter parses it back into `serde_json::Value` for context injection and file writing. This double serialization happens inline during the build.
- **Full module content in hook events.** `HookLoadCallEnd`, `HookTransformCallStart/End`, and `HookRenderChunkStart/End` include the full source text of every module. For large codebases this means serializing and writing megabytes of source code per build.
- **blake3 hashing for dedup.** Every string >5 KB is hashed, and every string >10 KB triggers a hash lookup and `$ref` replacement. This adds CPU work proportional to total source size.
- **Synchronous file I/O.** `DevtoolsFormatter::format_event` writes directly to files via `std::fs::File`, blocking the thread.

Potential approaches:

- **Async/buffered writes.** Move file I/O off the build thread — buffer events in memory and flush on a background thread or at build boundaries.
- **Lazy content emission.** Don't include full source in hook events by default. Instead, emit a content hash or offset reference; let the consumer request full content on demand (or write content to separate sidecar files).
- **Avoid double serialization.** Serialize directly to the output format instead of going through `serde_json::Value` as an intermediate.
- **Tiered verbosity.** Let users opt into levels of detail (e.g. graph-only vs. full hook tracing) so lightweight consumers don't pay for data they don't need.

### Storage Backend

The current storage model — appending JSON lines to a single `logs.json` file — does not scale. On large projects, a single build can produce ~3 GB of devtools data. At that size:

- **Consumers cannot load the file.** Parsing 3 GB of JSON into memory is impractical for a browser-based UI or even a Node.js process. The entire point of emitting data is for tools to consume it, and the current format makes that impossible at scale.
- **No random access.** To find a specific module's transform history, a consumer must scan the entire file linearly. There's no way to query "all HookTransformCall events for module X" without reading everything.
- **No incremental consumption.** When one bundle builds more than once (several `generate`/`write` calls), the file grows with no structure to distinguish boundaries. A consumer that already processed build N has no efficient way to read only build N+1's events.

Report mode (`devtools: { mode: 'report' }`, see `implementation.md`, "Report mode") is the
shipped answer for agents: bounded aggregates and a small set of files per build output,
with no event log. It does not serve a UI that needs every event, so the storage question
below stays open for `full` mode.

#### Database-Backed Storage

A real database backend would address all of these and unlock new capabilities:

**Local embedded DB (e.g. SQLite):**

- Structured tables per action type — consumers query only what they need
- Indexed by module ID, plugin name, build ID, timestamp — fast lookups without full scans
- WAL mode allows concurrent read/write — consumer can tail events while the build is running
- Single-file deployment, no external process needed
- Natural fit for the existing `node_modules/.rolldown/<session_id>/` layout (one `.db` file instead of `.json` files)

**Remote DB:**

- Unlocks centralized devtools for CI/CD — build data from CI pipelines flows to a shared store that developers can query from a dashboard
- Team-wide visibility into build performance regressions across commits
- Historical analysis — compare module graph evolution, plugin timing trends, chunk size growth over time
- Could be opt-in via `devtools: { backend: 'remote', endpoint: '...' }`

#### Schema Considerations

The action types already have well-defined structures (`SessionMeta`, `ModuleGraphReady`, `ChunkGraphReady`, etc.) that map naturally to relational tables. A sketch:

```
sessions(session_id, cwd, platform, format, dir, file, created_at)
builds(build_id, session_id, started_at, ended_at)
modules(build_id, module_id, is_external)
module_imports(build_id, module_id, imported_module_id, kind, module_request)
chunks(build_id, chunk_id, name, reason, is_user_defined_entry, is_async_entry, entry_module)
chunk_imports(build_id, chunk_id, imported_chunk_id, kind)
sources(source_id, content)  -- store large payloads/source text once
hook_calls(build_id, call_id, hook_type, plugin_name, plugin_id, module_id, started_at, ended_at, input_source_id, output_source_id)
assets(build_id, filename, chunk_id, size, content_source_id)
```

Separating large content from metadata means consumers querying plugin timing never touch the multi-GB source text. For a database-backed design specifically, source-like payloads should live in standalone fields/rows (for example, `sources.content`) and actions should reference them by ID (`input_source_id`, `output_source_id`, `content_source_id`) instead of inlining the same source everywhere. This is the relational equivalent of the current `StringRef` dedup pattern, but with proper query support.

#### Migration Path

The storage backend could be abstracted behind a trait so the formatter writes to a `DevtoolsWriter` instead of directly to files:

```rust
trait DevtoolsWriter: Send + Sync {
    fn write_action(&self, session_id: &str, build_id: &str, action: &serde_json::Value);
}
```

This allows the JSON-lines file writer to remain as the default (zero new dependencies) while a SQLite or remote backend can be plugged in via configuration. The `@rolldown/debug` consumer package would gain a corresponding `DevtoolsReader` abstraction.

### Per-Build Scoping (vs. Global Activation)

The current implementation uses a process-global `tracing_subscriber` registry initialized via `DebugTracer::init()` with an `AtomicBool` singleton guard. This means:

- Setting `devtools: {}` in **one** rolldown config causes **all** bundler instances in the same process to emit devtools data, even those that didn't opt in.
- There's no way to enable devtools for one build and disable it for another within the same process (e.g. a monorepo tool running multiple rolldown builds).

The root cause is that `tracing_subscriber::registry().init()` installs a global subscriber. Once installed, every `tracing::trace!` event in the process flows through the devtools layer.

#### `tracing` Scoped Subscriber Mechanisms

The `tracing` crate provides several scoping primitives:

**`set_default` / `with_default`** — Sets a thread-local subscriber, returns a `DefaultGuard` that restores the prior subscriber on drop. **Thread-local only** — does **not** survive `.await` on multi-threaded tokio runtimes. When a task migrates to a different worker thread after an await point, it loses the scoped subscriber and falls back to the global default.

**`.with_subscriber()` (`WithDispatch`)** — The most promising primitive. Wraps an async future so the subscriber is re-installed into thread-local storage on **every poll**. This is async-safe: regardless of which thread polls the future, the correct subscriber is active.

Under the hood, `WithDispatch` implements `Future` by calling `set_default` before every `poll`:

```rust
// Simplified from tracing's instrument.rs
impl<T: Future> Future for WithDispatch<T> {
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        let _default = dispatcher::set_default(this.dispatcher); // set TLS on EVERY poll
        this.inner.poll(cx)
    }
}
```

Usage for per-bundler scoping would look like:

```rust
use tracing::Instrument; // also brings in WithSubscriber trait

let devtools_subscriber = tracing_subscriber::registry()
    .with(DevtoolsLayer)
    .with(fmt::layer().event_format(DevtoolsFormatter));

// Each bundler's top-level future gets its own subscriber
let build_future = bundle.write().with_subscriber(devtools_subscriber);
tokio::spawn(build_future);
```

**Key caveat: `tokio::spawn` does NOT inherit.** If the wrapped future internally calls `tokio::spawn(sub_task)`, the sub-task falls back to the global default subscriber. Every internal spawn must be explicitly wrapped:

```rust
// Inside bundler code that spawns sub-tasks:
let sub_task = do_work().with_current_subscriber(); // captures current thread-local subscriber
tokio::spawn(sub_task);
```

Missing a single `.with_current_subscriber()` silently drops the subscriber context for that task. This is the main risk for rolldown, which spawns tasks internally in the scan stage and elsewhere.

**Per-layer filtering on a global registry** — Keep one global subscriber installed via `.init()`, but attach per-layer `FilterFn`s that route events based on span fields (e.g. session ID). No propagation issue since the subscriber is global; the complexity shifts to the filter logic and dynamic layer management.

#### Applicability to Rolldown

| Approach                                     | Async-safe? | `tokio::spawn` propagation?                          | Complexity | Fits rolldown?                                                                                          |
| -------------------------------------------- | ----------- | ---------------------------------------------------- | ---------- | ------------------------------------------------------------------------------------------------------- |
| **`.with_subscriber()` per bundler future**  | **Yes**     | Manual (`.with_current_subscriber()` on every spawn) | Medium     | **Best semantic fit** — true per-bundler isolation. Requires auditing all internal `tokio::spawn` sites |
| Per-layer filtering on global registry       | Yes         | Free (global)                                        | Medium     | Good fit — session ID already in span context, no spawn propagation needed                              |
| `set_default` + `current_thread` per bundler | Yes         | Free (single-thread)                                 | High       | Impractical — changes the runtime model                                                                 |
| Session-aware check in `trace_action!`       | Yes         | N/A (pre-emit)                                       | Low        | Complementary — zero cost for disabled sessions regardless of which approach above is chosen            |

**`.with_subscriber()` is the strongest candidate** for true per-build isolation — it gives each bundler instance its own subscriber with clean separation. The `tokio::spawn` propagation gap is the main adoption cost: it requires auditing every internal spawn site and wrapping with `.with_current_subscriber()`. However, this is a one-time audit that also makes subscriber scoping correctness explicit in the codebase. A lint or wrapper helper (e.g. a `devtools_spawn(future)` that auto-wraps) could enforce this going forward.

Regardless of which approach is chosen for subscriber scoping, a **pre-emit check in `trace_action!`** should be added as a complementary optimization so disabled sessions skip serialization entirely.

## JS Thread Self Time

> Implementation: [implementation.md](./implementation.md), "JS thread self time".

### Problem

The report's hook "Time" runs from a call's start event to its end event, both emitted in
Rust. JavaScript plugins share one JS thread, and Rolldown calls them from many Rust tasks at
once, so for a JS plugin that span is mostly the wait for the thread while other calls run on
it, summed over concurrent calls. On n8n's editor-ui build (16 s) it showed `vite:css` at
11,470 s and `unplugin-icons` at 24,228 s, while a CPU profile put `unplugin-icons` under
0.1 s. The column ranks queueing, so the plugin that blocks the thread the most lengthens
everyone else's spans and looks no worse than the cheapest one.

What an agent needs instead is each call's own work on the JS thread: the handler's
synchronous part plus the promise continuations the call scheduled, until its result settled.

### Options

| Option                                                                     | What it misses                                                                                                                                                      | Cost                                                                                                                                                                                    |
| -------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Time the synchronous part only (call to first `await`)                     | All work after the first `await`. `@vitejs/plugin-vue` compiles the template and styles after awaits; postcss is promise-based throughout.                          | One clock read per call                                                                                                                                                                 |
| Start-to-settle inside the callback (what `checks.pluginTimings` measures) | Counts the time other calls run during the awaits; its overlap rule then refuses to rank the hooks that matter, which overlap                                       | Two clock reads per call                                                                                                                                                                |
| `async_hooks` `before`/`after` with `AsyncLocalStorage`                    | Nothing more than the chosen option                                                                                                                                 | Enables Node's full async resource tracking for every promise and callback                                                                                                              |
| `AsyncLocalStorage` read from a `node:v8` promise hook                     | Works only where `AsyncLocalStorage` uses `AsyncContextFrame` (Node 24 by default); on Node 22 the store is not visible inside the hook                             | Similar to the chosen option                                                                                                                                                            |
| In-process sampling profiler (`node:inspector`)                            | Samples name functions, not plugin calls: postcss frames cannot be charged to `vite:css`, and continuations start from the microtask queue, not from the call       | Profiler overhead, large data                                                                                                                                                           |
| **`node:v8` promise hooks with a tag on each promise (chosen)**            | GC runs are charged to the running call; a plain callback (timer, `fs` callback) counts only from the promise it resolves; work after the result settled is dropped | A property store per promise created during a call, a hook call per reaction, a clock read only where the running call changes; hook registered only while measured calls are in flight |

The chosen tracker tags each promise created while a call runs with that call, and charges
each reaction of a tagged promise to it. `await` creates its promise in the awaiting code, so
continuations are charged to the right call however many calls interleave. It works the same
on every supported Node version.

### Where the number travels

The JS thread is the bottleneck this measures, so the path from JS must stay cheap there.

- **Per call, as a devtools action from the JS thread (rejected).** The wrapper called a
  plugin-context method that emitted `HookJsSelfTime` right away. Each emit serializes the
  action and walks the span tree on the JS thread: about 14 µs per call, 1.4 s of n8n's 20 s
  build.
- **On the hook's return value (rejected).** It would change every binding hook signature,
  and a `null` result would need a wrapper object.
- **Pulled once per build through an option callback, like `checks.pluginTimings` (rejected).**
  JS would keep the sums, but that needs a new option threaded through the bundler options
  into the bundle, and a per-build pull point.
- **Chosen: summed in Rust, emitted at build end.** The wrapper passes the hook index and the
  microseconds to the plugin context it already receives (`ctx.recordJsSelfTime`), which adds
  them to the build's sums behind a mutex. The bundle emits one `HookJsSelfTime` per
  `(plugin, hook)`, or per `(plugin, module)` for `transform`, before its last `BuildEnd`, on
  its own thread. The JS side never sees the Rust `call_id`, and the report needs only sums,
  so no call identity crosses. A new action rather than a field on the end events keeps the
  existing actions and their consumers unchanged.

The wrapper sits on the binding function, so a call's time includes Rolldown's own argument
and result conversion for that call. That conversion is work the plugin's hook causes on the
JS thread, and it is one wrapper site instead of one per hook.

### Accuracy and cost

Measured on n8n's editor-ui build (Vite 8, release binding, 4 cores, 2026-12-03).

Against a CPU profile of the same run, with every profile sample mapped onto the call that
the tracker had running at that moment: `vite:vue` `transform` 8.17 s reported vs 8.16 s of
samples, `vite:css` `transform` 3.94 s vs 3.97 s, `svg-loader` `load` 0.57 s vs 0.58 s. The
tracker's segments agree with the profiler to about 1%.

Against an earlier profile grouped by package (`@vitejs/plugin-vue` 5.4–6.4 s, postcss via
`vite:css` 2.5–2.9 s), the report shows more because it counts by call, not by package:
`vite:vue` `transform` also includes GC that ran during it (1.1 s), postcss that
`@vue/compiler-sfc` runs for scoped styles (0.4 s) and tsconfig lookups (0.3 s); `vite:css`
includes Vite's own CSS code and autoprefixer. Over 5 runs without the profiler:
`vite:vue` 7.6–8.1 s, `vite:css` 3.5–3.8 s, all JS hooks 12.7–13.1 s of a 18.8–20.0 s build.

Cost, 5 alternating rounds against `main` (wall time of `vite build`, medians): with devtools
off 18.03 s vs 18.07 s, and in report mode 22.05 s vs 22.56 s; both differences are inside
the run-to-run noise (standard deviation 0.4–0.6 s). In a CPU profile the recording calls
take 0.18 s of JS thread time for about 100k hook calls.

### Open questions

- `checks.pluginTimings` (the `PLUGIN_TIMINGS` warning) measures start-to-settle inside the
  callback and refuses to rank async hooks that overlap. The same tracker could give it a
  number for those hooks, at the cost of registering the promise hook in every build.
- Calls of other hooks (`buildStart`, `generateBundle`, ...) and JS callbacks outside plugins
  (`external`, `manualChunks`, ...) are not measured.

## Unresolved Questions

- **Incremental/watch mode:** Only `ClassicBundler` (the `rolldown()` API) opens a devtools session. The core `Bundler` that `watch()` uses keeps `Session::dummy()`, so watch builds emit no events and write no report. Successive builds of one `ClassicBundler` append to the same `logs.json`. No explicit "rebuild boundary" action exists yet.
- **Dev engine integration:** `BindingDevEngine` creates a session but uses `Session::dummy()` — devtools is not yet wired up for the dev/HMR engine.

## Related

- [implementation.md](./implementation.md) — the devtools implementation map
- [rust-classic-bundler](../rust-classic-bundler/implementation.md) — ClassicBundler design, references devtools session/tracer fields
- [rust-bundler](../rust-bundler/implementation.md) — Core Bundler design, references session field
