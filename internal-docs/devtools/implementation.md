# Devtools — Implementation

> Forward-looking design (future directions) and open questions live in [design.md](./design.md).

## Summary

Rolldown devtools is a tracing-based system that emits structured build-time data (module graphs, chunk graphs, plugin hook calls, generated assets) to disk so that external tools (e.g. Vite devtools) can consume it to provide debugging, profiling, and visualization experiences.

## User-Facing API

```ts
import { rolldown } from 'rolldown';

const bundle = await rolldown({
  input: 'src/index.js',
  devtools: {
    sessionId?: string,       // optional override; auto-generated if omitted
    mode?: 'full' | 'report', // 'full' (default) writes the event log; 'report' writes the build report
  },
});
await bundle.generate();
```

The `devtools` option is `@experimental`. Setting `devtools: {}` is sufficient to enable tracing. The option flows through the binding layer as `BindingDevtoolsOptions` and normalizes to `DevtoolsOptions { session_id: Option<String>, mode: Option<String> }` on the Rust side.

CLI equivalent: `--devtools.session-id <id>`, `--devtools.mode <full|report>`.

## Output

In the default `full` mode, rolldown writes JSON-lines files to:

```
<InputOptions.cwd>/node_modules/.rolldown/<session_id>/
  meta.json    # SessionMeta action (one JSON object per build; appended on each generate/write)
  logs.json    # All other actions, one JSON object per line
```

The formatter emits paths relative to `node_modules/`, and the writer thread joins them onto the session `cwd` it received from `DebugTracer::init` — `InputOptions#cwd`, which defaults to the working directory the build ran from. The process working directory is not a usable fallback: the wasm bindings run on `wasm32-wasip1-threads` and `wasm32-wasip1`, where there is no process `cwd` and a relative path resolves against the `/` preopen instead of the project.

Events with no session span in scope fall back to the `unknown-session` id (`DEFAULT_SESSION_ID` in `crates/rolldown_devtools/src/static_data.rs`), which never receives a `cwd`. Their paths stay relative, so they follow the process working directory natively and the writer warns instead of writing them on wasm. This is the same process-global activation caveat that [design.md](./design.md) tracks under per-build scoping: once any build turns devtools on, later builds in that process keep emitting under `unknown-session`.

Each line is a self-contained JSON object with an `action` discriminator field. Action events also carry `timestamp`, `session_id`, and `build_id` fields. `StringRef` entries contain only `action`, `id`, and `content` (no timestamp). The consumer reads the file and splits on newlines.

### Report mode

With `devtools: { mode: 'report' }` the session writes no JSON-lines files. The writer
thread folds the same `trace_action!` events into a `MetricsAggregator`
(`crates/rolldown_devtools_metrics`) and renders the report when the session closes, before
the close is acknowledged, so the read-after-close contract below holds for it too. The
aggregator keeps counts, sizes, graph structure and timings only; it never retains the
`content` payloads of load, transform and renderChunk events, so the string deduplication
below does not apply.

The report goes to one folder per build output:

```
<InputOptions.cwd>/node_modules/.rolldown/report/<output dir>/
  metrics.json       # canonical, schema-versioned model; every other file is a view of it
  module-graph.json  # full module graph with retained sizes (dominator annotations)
  entry.md           # summary and file index; timing/chunks/modules/packages/graph/delta.md on demand
  history.jsonl      # one line per build, appended across builds
  AGENTS.md          # the directory contract for agents (text in render.rs)
  .state.json        # previous build, the base of the next `delta`
  baseline.json      # optional, user-pinned copy of .state.json; adds `baselineDelta`
```

`<output dir>` is `output.dir`, else the folder of `output.file`, else `dist`, made relative
to `cwd` by `report_dir_for`; each `..` of a folder outside `cwd` becomes `__`. A bundler
opens one report, so its first output picks the folder; a client and a server build of one
app get two folders. `report_dir_is_one_folder_per_output` in
`crates/rolldown_devtools_metrics/src/tests.rs` pins the mapping. The two modes are
exclusive today: a report build writes no event log.

In `module-graph.json`, `entryModuleIndices`, import targets, and `idom` refer to
positions in the `modules` array. `entryModules` and each module's `id` are display
labels. A project file and a dependency file can have the same label after path
normalization. For older reports, perf-kit uses the entry labels and prefers
statically reachable matches without an immediate dominator. When a shared module
also has no immediate dominator, perf-kit prefers candidates whose static importers
all lie in their own dominator subtree. Those importers can only reach the candidate
after it has already been reached. Ties that remain use the last matching rows.

With `devtools: { mode: 'report' }`, the metrics sink also writes
`chunk-graph.json` beside `metrics.json`. The graph contains every emitted chunk,
including its final filename, size, facade module, static imports, and dynamic
imports. `OutputChunkGraphReady` supplies this data after `generateBundle` hooks
finish. The graph includes plugin changes to filenames, imports, and code. It
excludes chunks that plugins delete. The graph has no top-N limit.
An empty graph replaces the previous file when a new build has no chunk assets.

perf-kit joins this graph to full browser resource timings. It checks
late discovery across static imports before FCP and LCP separately. Each example
keeps one run's timings and an import chain. Source modules and request initiators
help an agent check whether the chunk contributes to visible content. Browser
request priorities and their changes support preload experiments. Repeated URLs
and redirects omit ambiguous request evidence. The report
marks the paint dependency as unverified. It does not follow dynamic imports or
predict a paint gain from a discovery delay. Vite's manifest supplies a fallback
when the build does not emit this graph.
The loader rejects a sidecar when an emitted chunk or the Vite manifest is newer.
This check also applies when a rebuild reuses the same filenames.
The runtime report also records `paintComparison`. It compares both FCP and LCP
with the pinned baseline. A gain in one metric cannot hide a regression beyond
noise in the other. Render-gap advice preserves concurrent resource evidence.

The perf-kit CPU profile also uses emitted sourcemaps for every sampled
same-origin chunk. Schema version 2 records explicit source, engine, and
unattributed rows with chunk filenames. Missing maps cannot produce a clear CPU
verdict. The profile ends when FCP is observed, so its polling tail can include
post-paint work. Use the result to choose experiments, then compare timed FCP
and LCP against the pinned baseline.

### JS thread self time

Why this exists and the options it was chosen over: [design.md](./design.md), "JS thread
self time". The data flow:

1. `wrapHandlers` in `packages/rolldown/src/plugin/bindingify-plugin.ts` wraps the binding
   function of `resolveId`, `load`, `transform` and `renderChunk` with `measureJsSelfTime`
   (`packages/rolldown/src/plugin/js-self-time.ts`) when `devtools` is set and the build is not
   a watch build. It is the innermost wrapper, inside the `checks.pluginTimings` one. Without
   `devtools` nothing is wrapped and no promise hook exists.
2. The wrapper starts a clock for the call, runs the binding function (the user's handler plus
   Rolldown's argument and result conversion), and charges the synchronous part to the call.
   While any measured call is in flight, a `node:v8` promise hook tags each promise created
   while a call runs with that call, and charges each reaction of a tagged promise to it. The
   clock is read only where the running call changes. The hook is removed one event-loop turn
   after the last measured call settled.
3. When the result settles, before it goes back to Rust, the wrapper calls
   `ctx.recordJsSelfTime(hookIndex, micros)`. `ctx` is the first argument of every binding
   hook function: `BindingPluginContext`, `BindingLoadPluginContext` or
   `BindingTransformPluginContext`, which all have the method. The transform context adds its
   module id on the Rust side, so no string crosses the binding.
4. That call runs on the JS thread, the one JS-heavy builds wait for, so it only adds the
   time to the build's `JsSelfTimes` (`crates/rolldown_plugin/src/types/js_self_times.rs`),
   which the plugin driver and every plugin context of the build share. Emitting one devtools
   action per call there cost about 14 µs per call on the JS thread (1.4 s on n8n's 20 s
   build), as each emit serializes the action and walks the span tree.
5. Before its last `BuildEnd`, `Bundle::trace_action_js_self_times` takes the sums and emits one
   `HookJsSelfTime` per `(plugin, hook)`, or per `(plugin, module)` for `transform`, with the
   call count and the summed microseconds.
6. `MetricsAggregator::fold_js_self_time` adds them to `HookStat::js_self_micros` per
   `(plugin, hook)` and, for `transform`, per module. `report.rs` exposes it as `jsSelfMs` on
   `plugins[]`, `plugins[].hooks`, `transformHotspots[]`, and in the two lists ranked by it,
   `jsSelfHooks` and `jsSelfTransformHotspots`; the metric is `plugins.js_self_time_ms`.
   `render.rs` writes the "Time on the JS thread" section of `timing.md` and the top row in
   `entry.md`.

Invariants: the JS thread runs one segment at a time and each segment is charged to at most
one call, so `plugins.js_self_time_ms` cannot exceed the build's wall time. A call that its
hook filter skips never reaches JS and adds nothing. A build that fails before its last
`BuildEnd` emits no `HookJsSelfTime`. In `full` mode the actions are written to `logs.json`
like any other.

### Read-after-close contract

`meta.json` and `logs.json` are only guaranteed to be complete and readable **after `await bundle.close()` resolves**. Internally, events flow through a channel to a background writer thread and are buffered via `BufWriter`, so reading the files immediately after `generate()`/`write()` may return empty or truncated content. `bundle.close()` sends a `CloseSession` command with an ack channel and awaits the writer thread's signal, establishing the happens-before edge consumers depend on. The threadless `wasm32-wasip1` build cannot create OS threads, so its writer handles each command inline under a mutex and sends the ack before `flush_session` returns.

### Large String Deduplication

Top-level string fields larger than 5 KB are cached by blake3 hash. A `StringRef` record is emitted before the action that references it:

```json
{ "action": "StringRef", "id": "<blake3-hash>", "content": "<full string>" }
```

Top-level string fields larger than 10 KB are additionally replaced with a `$ref:<hash>` placeholder in the action itself, pointing back to the `StringRef` entry. This keeps action records compact while preserving full content for consumers that need it. Note: nested strings (e.g. `AssetsReady.assets[].content`) are not ref'd — only top-level fields are considered.

## Architecture

### Crate Layout

| Crate                       | Purpose                                                                               |
| --------------------------- | ------------------------------------------------------------------------------------- |
| `rolldown_devtools`         | Core tracing machinery: `DebugTracer`, `Session`, formatter, layer                    |
| `rolldown_devtools_action`  | Action type definitions (Rust structs with `ts-rs` for TS codegen)                    |
| `rolldown_devtools_metrics` | Report mode: folds the event stream into bounded aggregates, renders the report files |
| `@rolldown/debug`           | TypeScript package: re-exports generated types + `parseToEvents()` utility            |

### Key Types

- **`DebugTracer`** — Initializes a `tracing_subscriber` registry with the devtools-specific layer and formatter. Singleton init via `AtomicBool`, but the session `cwd` it takes is registered with the writer thread on every call, once per session. On drop, sends a best-effort (no-ack) `CloseSession` to the writer thread as a cleanup fallback; the authoritative flush path is `ClassicBundler::close()`, which uses `rolldown_devtools::flush_session(session_id)` and awaits an ack before resolving.
- **`Session`** — Holds a session `id` (e.g. `sid_0_1710000000000`) and a parent `tracing::Span`. All build spans are children of the session span. A `Session::dummy()` is used when devtools is disabled (no-op span).
- **`DevtoolsLayer`** — A `tracing_subscriber::Layer` that extracts `CONTEXT_*` prefixed fields from spans and stores them as `ContextData` in span extensions.
- **`DevtoolsFormatter`** — A `FormatEvent` impl that serializes `devtoolsAction`-tagged events to JSON lines, injects context variables, and writes to the appropriate file.

### Tracing Mechanism

The system is built on the `tracing` crate. The core idea: **spans carry context implicitly, events carry data explicitly**.

```
<SessionSpan CONTEXT_session_id="sid_0_...">
  <BuildSpan CONTEXT_build_id="bid_0_count_0" CONTEXT_hook_resolve_id_trigger="automatic">
    {trace_action!(BuildStart { action: "BuildStart" })}
    <HookResolveIdCallSpan CONTEXT_call_id="uuid-v4">
      {trace_action!(HookResolveIdCallStart { ..., trigger: "${hook_resolve_id_trigger}", call_id: "${call_id}" })}
      ...
      {trace_action!(HookResolveIdCallEnd { ... })}
    </HookResolveIdCallSpan>
    {trace_action!(ModuleGraphReady { ... })}
    {trace_action!(ChunkGraphReady { ... })}
    {trace_action!(PackageGraphReady { ... })}
    {trace_action!(BuildEnd { action: "BuildEnd" })}
  </BuildSpan>
</SessionSpan>
```

**Why spans?**

- Context injection without manual plumbing — `session_id`, `build_id`, `call_id` are all resolved from ancestor spans at emit time via `${variable_name}` placeholder substitution.
- Automatic async context tracking — spans follow across `.await` boundaries.

**Event filtering:** Both `rolldown_devtools` and `rolldown_tracing` filter events by the presence of the `devtoolsAction` field. The devtools layer only processes events with that field; the normal tracing layer (chrome/console) filters them _out_, so devtools events don't pollute standard trace output.

### ID Generation

- **Session ID:** `devtools.sessionId` when set (one path segment; `unknown-session` is reserved regardless of case for events without a session context); otherwise `sid_{atomic_seed}_{unix_ms}`, unique per `ClassicBundler` / `Bundler` instance. A custom id is not checked for uniqueness: callers must give each concurrent bundler its own id, because the writer keys its files and state by that id.
- **Build ID:** `bid_{atomic_seed}_count_{build_count}` — unique per `Bundle` within a session. The `build_count` increments per build in the same `BundleFactory`.

### Lifecycle Integration

**`ClassicBundler`** (binding layer, Rollup-compatible API):

1. `new()` — generates `session_id`, creates dummy session
2. `enable_debug_tracing_if_needed()` — on first build with `devtools` option, swaps in `devtools.sessionId` if given, initializes `DebugTracer` and creates real session span. In report mode it also computes the report folder with `report_dir_for` and registers the session with `open_metrics_session` before any event is emitted
3. Passes `Session` to `BundleFactory` on each `create_bundle()` call

**`BundleFactory`** (core):

1. Stores session, generates unique build spans via `generate_unique_bundle_span()`
2. Each span is a child of `session.span` with `CONTEXT_build_id` and `CONTEXT_hook_resolve_id_trigger` fields

**`Bundle`** (per-build):

1. `trace_action_session_meta()` — emits `SessionMeta` with inputs, plugins, cwd, platform, format, output dir/file
2. `BuildStart` / `BuildEnd` — emitted both around the outer `write()`/`generate()` call and inside `scan_modules()`, so consumers may see nested pairs per build
3. `trace_action_module_graph_ready()` — emits after scan stage with all modules and their import relationships
4. `trace_action_chunks_infos()` — emits after chunk graph construction in the generate stage
5. `trace_action_package_graph_ready()` — emits after chunk instantiation with package metadata discovered from resolved package.json files

**`PluginDriver`** (plugin hooks):

- `resolve_id` — `HookResolveIdCallStart` / `HookResolveIdCallEnd` wrapped in a `HookResolveIdCall` span with `CONTEXT_call_id`
- `load` — `HookLoadCallStart` / `HookLoadCallEnd` wrapped similarly
- `transform` — `HookTransformCallStart` / `HookTransformCallEnd`
- `render_chunk` — `HookRenderChunkStart` / `HookRenderChunkEnd`

Each hook call pair gets a unique `call_id` (UUID v4) via its enclosing span.

A call that the plugin's own hook filter skips logs no events. In devtools mode the driver asks `Pluginable::call_hook_filter_matches` and skips the call, so the log and the report hold only calls whose handler ran. Every `transform` call emits a `HookTransformCallEnd`; a result without `code` ends with the unchanged code.

## Action Catalog

| Action                       | When Emitted                              | Key Fields                                                                                                                     |
| ---------------------------- | ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `SessionMeta`                | Start of build (to `meta.json`)           | inputs, plugins, cwd, platform, format, dir, file                                                                              |
| `BuildStart`                 | Before scan stage + around write/generate | —                                                                                                                              |
| `HookResolveIdCallStart/End` | Per plugin per resolve call               | module_request, importer, plugin_name, plugin_id, trigger, call_id, resolved_id                                                |
| `HookLoadCallStart/End`      | Per plugin per load call                  | module_id, plugin_name, plugin_id, call_id, content                                                                            |
| `HookTransformCallStart/End` | Per plugin per transform call             | module_id, content, plugin_name, plugin_id, call_id                                                                            |
| `ModuleGraphReady`           | After scan + normalize                    | modules[]{id, is_external, imports[]{module_id, kind, module_request}, importers[]}                                            |
| `BuildEnd`                   | After scan stage + after write/generate   | —                                                                                                                              |
| `ChunkGraphReady`            | After chunk graph construction            | chunks[]{chunk_id, name, reason, modules[], imports[], is_user_defined_entry, is_async_entry, entry_module}                    |
| `PackageGraphReady`          | After chunk instantiation                 | packages[]{package_id, name, version, package_json_path, package_root, is_used, dependency_type, size, modules[], chunk_ids[]} |
| `ModuleRenderedReady`        | After chunk instantiation                 | modules[]{id, bytes}                                                                                                           |
| `HookRenderChunkStart/End`   | Per plugin per renderChunk call           | chunk_id, plugin_name, plugin_id, call_id, content                                                                             |
| `AssetsReady`                | After final asset generation              | assets[]{chunk_id, content, size, filename}                                                                                    |
| `OutputChunkGraphReady`      | After `generateBundle` hooks finish       | chunks[]{file_name, name, bytes, is_entry, facade_module_id, imports, dynamic_imports}                                         |
| `HookJsSelfTime`             | Before the last `BuildEnd`                | hook, plugin_name, plugin_id, module_id (transform only), calls, self_micros; sums per hook (see "JS thread self time")        |
| `StringRef`                  | Before any action with large strings      | id (blake3 hash), content                                                                                                      |

All actions except `StringRef` carry injected `session_id`, `build_id`, and `timestamp` fields. `StringRef` entries contain only `action`, `id`, and `content`.

`PackageGraphReady.packages` contains packages discovered from resolved module `package.json` files. `is_used` is true when at least one module for that package appears in a generated chunk, and false when all resolved modules for that package are tree-shaken. `dependency_type` is `direct` when any module in the package is imported by a source module under the build `cwd` and outside `node_modules`; otherwise it is `transitive`. This uses the importer graph and does not inspect `package.json` dependency fields. `size` is the sum of the package's rendered module code bytes after tree-shaking/codegen and before chunk-level `renderChunk`, minification, banners, and final asset emission. `modules` contains the package's generated chunk module IDs, and `chunk_ids` contains the matching `ChunkGraphReady` chunk IDs; both arrays are empty for unused packages. The packages are sorted by package name, version, package root, and package id. Rolldown does not emit a duplicate flag; consumers can identify duplicate packages by grouping non-null package names and checking whether a group contains multiple versions or package roots.

## TypeScript Codegen

Action types are defined as Rust structs with `#[derive(ts_rs::TS, serde::Serialize)]`. The codegen pipeline:

1. `cargo test -p rolldown_devtools_action export_bindings` — ts-rs generates `.ts` files in `crates/rolldown_devtools_action/bindings/`
2. `scripts/src/gen-debug-action-types.ts` — copies to `packages/debug/src/generated/`, creates barrel `index.ts`
3. `packages/debug` publishes as `@rolldown/debug` — exports all action types plus `parseToEvents()` / `parseToEvent()` utilities

Run: `pnpm --filter @rolldown/debug run gen-action-types`

## Static Data Management

File handles, session directories, and hash caches live in `WriterState`, owned by the background writer thread, so no locking is needed (on threadless `wasm32-wasip1` the same state sits behind a mutex and is used inline):

- `files` — one buffered file handle per output file path, preventing duplicate writes
- `files_by_session` — tracks which files belong to which session (for cleanup)
- `exist_hash_by_session` — tracks already-emitted `StringRef` hashes per session (for dedup)
- `cwd_by_session` — the directory each session's relative log paths resolve against, set by `LogCommand::SetSessionCwd`; kept past `CloseSession` because `close()` queues that command before the `closeBundle` hooks run, so it holds one small entry per session for the life of the process
- `unopenable_files_by_session` — log files whose first open failed, so the writer warns once instead of retrying per event; dropped on `CloseSession`, and a late event on a still-broken file warns once more and re-adds its entry

Everything except the session cwd is cleaned up when the background writer thread processes a `CloseSession` command — either sent synchronously via `flush_session(...)` from `ClassicBundler::close()` (ack-based, happens-before `close()` resolving) or best-effort from `DebugTracer::drop`.

## Consumer Side

The `@rolldown/debug` package provides:

```ts
import { parseToEvents, type Event, type StringRef } from '@rolldown/debug';

const data = fs.readFileSync('<InputOptions.cwd>/node_modules/.rolldown/<sid>/logs.json', 'utf8');
const events = parseToEvents(data.trim());
// events: Array<StringRef | { timestamp, session_id, action: "BuildStart" | "ModuleGraphReady" | "PackageGraphReady" | ... }>
```

Consumers (like Vite devtools) read the JSON-lines files, resolve `$ref:<hash>` placeholders against `StringRef` entries, and reconstruct the full build timeline.

## Related

- [design.md](./design.md) — devtools future directions and open questions
- [rust-classic-bundler](../rust-classic-bundler/implementation.md) — ClassicBundler design, references devtools session/tracer fields
- [rust-bundler](../rust-bundler/implementation.md) — Core Bundler design, references session field
