When you enable this check, Rolldown measures the execution time for each plugin hook and each option callback.
Rolldown warns you if these operations use a significant part of the build time.

When both `checks.bundlerTimings` and the deprecated `checks.pluginTimings` are set, `checks.bundlerTimings` takes priority. The diagnostic code is `PLUGIN_TIMINGS`.
With `bundlerTimings: 'error'`, the report rejects `close()` after the output has already been generated or written.

**How it works:**

The clock starts and stops **inside the JavaScript callback**, not around the call. Rolldown dispatches most hooks concurrently and they queue up on JavaScript's single thread, so the time between handing a call over and getting a result back is mostly time the call spent waiting. Measuring from inside the callback excludes that wait by construction.

1. **Minimum build time**: to avoid noisy warnings for fast builds, the warning is only triggered if Rolldown's internal build time (Rust side) exceeds **3 seconds**.

2. **Detection threshold**: a warning is triggered when plugin time (total build time minus link stage time) exceeds 100x the link stage time. This threshold was determined by studying plugin impact on real-world projects. The link stage is the one part of a build that runs no plugins at all, which is what makes it a usable baseline.

3. **Rows**: The report is a table. It lists up to 12 callbacks that cost at least 1 second, sorted by total time. Up to 3 callbacks whose calls overlapped come after them, with `-` in the time columns.
   - `total` is the time of all calls added up.
   - `%build` is `total` as a share of the build time.
   - `calls` is how many times the callback ran.
   - `avg` and `max` are the average call and the longest single call. When `max` is close to `total`, one call took most of the time.
   - `callback` names the plugin and the hook. Option callbacks appear under `input options` or `output options`.

   These callbacks include `external`, `treeshake.moduleSideEffects`, file-name callbacks, and addon callbacks. They also include `manualChunks` and the group callbacks in [`output.codeSplitting`](/reference/OutputOptions.codeSplitting). The deprecated [`output.advancedChunks`](/reference/OutputOptions.advancedChunks) option uses the same group callbacks.

   Code-splitting rows include the group index and an available label. Rolldown uses `debugName` first. It uses a string `name` when `debugName` is absent. Set `debugName` when `name` is a function. When the group has no label, Rolldown warns once for that group.

   The headline figure is the wall time in which at least one measured callback ran. Overlap counts once. The figure can be more than the build time, because `closeBundle` runs after the build clock stops. The message says so when that happens. The rows can add up to more than the headline figure, because callbacks can overlap. One callback can run inside another: `this.emitFile()` in `buildStart` runs your `assetFileNames`, and that time counts for both. Two `async` callbacks can also overlap. The message says so when the rows add up to more.

> [!IMPORTANT]
> **The message lists some callbacks without a time.**
>
> Their time columns show `-`. Only plugin hooks appear here. Every option callback is synchronous, so it cannot overlap itself.
>
> A span from hook entry to hook exit can be added to another span only if the two never overlap. A synchronous hook cannot overlap — it holds the thread until it returns. An `async` one can: it may suspend at an `await` and let another call of the same hook begin, and then both spans cover the same wall clock and adding them counts it twice. Overlap also changes what the span means — a hook that awaits Rolldown itself, via `this.resolve` or `this.load`, spends most of its span waiting for the bundler, so its elapsed time describes the bundler rather than your plugin.
>
> Rolldown measures the overlap rather than assuming it, and judges its size: it records exactly how much of a hook's total is double counted, and keeps the number when that is under 1% of the span. So a hook dispatched concurrently is still measured exactly when its calls happen not to overlap, and one incidental overlap among thousands of calls does not discard an otherwise good measurement — which also keeps the report stable from run to run rather than dependent on scheduling. A hook that genuinely overlaps itself is named but given no number, because any number would be an upper bound that ranks it above hooks doing more work. To find the real cost of those, profile the JavaScript directly — for example `node --cpu-prof` on your build script, which samples what is actually executing.

**What the listed numbers mean.** Measuring from inside the callback excludes the time a call spent queued; it does not separate running from awaiting. A listed callback is wall time for that callback, not CPU time, so one that awaits I/O without overlapping another call of itself is charged for the wait. The figure excludes the data conversion Rolldown does on either side of the call.

**Not covered.** Plugins written in Rust (`builtin:` and the plugins Rolldown ships internally) have no JavaScript callback to measure and never appear. The report is produced when the build is closed, so watch and dev-server rebuilds do not emit it.
