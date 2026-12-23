# Build Reports

Generate a build report to see where the build spends time and what loads with each entry.
Reports are experimental. Use Rolldown 1.3.0 or later for all the report files on this page.

```sh
npx rolldown src/main.ts --dir dist --devtools.mode report
```

Open `node_modules/.rolldown/report/dist/entry.md`. To enable reports in your config, set [`devtools: { mode: 'report' }`](/reference/InputOptions.devtools). The report directory mirrors the output path relative to `cwd`, replacing `..` with `__`. In a build script, [close the bundle](/apis/bundler-api) to write the report.

Collecting metrics and writing a report adds work to the build.
Enable reports only while investigating a build.

## Choose a report file {#files}

| Question                                        | File                         |
| ----------------------------------------------- | ---------------------------- |
| Did time, size, or the number of chunks change? | `entry.md`, then `delta.md`  |
| Did a plugin run on files it never changed?     | `timing.md`                  |
| Which entry pulls in a large dependency?        | `graph.md`                   |
| What went into a chunk?                         | `chunks.md` and `modules.md` |
| Did two versions of the same package ship?      | `packages.md`                |

Start with the slowest plugins you can change. Fast no-op rows named `builtin:*` come from Rolldown itself.
If `timing.md` shows a Markdown plugin returning nothing on most calls, check that those calls do nothing else, then [filter its hooks](/apis/plugin-api/hook-filters), rebuild, and compare the call counts.

The complete graphs are in `module-graph.json` and `chunk-graph.json`.

## Check bundle size in CI

From the report directory, set `SIZE_LIMIT` to the byte limit and run this size check.

```sh
jq -e --argjson limit "$SIZE_LIMIT" \
  '.metrics["output.total_bytes"] < $limit' metrics.json
```

The check fails when the total reaches the limit.

## What retained size means

The editor imports a parser and a formatter.
The list also needs the formatter.
Making the editor lazy can move the parser out of the initial load while the formatter stays.
A module’s **retained size** estimates how many rendered bytes would leave the initial load, across all user-defined entries, if every eager import path to it were cut.

For a lazy-load change, check the affected entry in **Per-entry initial load** in `delta.md`.
The `output.max_initial_load_bytes` metric tracks the largest initial load across entries, so it can describe a different entry.

## What the report measures

Sizes are uncompressed and exclude files added in `generateBundle` or `writeBundle`. Watch mode produces no report. For multiple outputs, the report describes the last output in the first output’s report directory. To measure the running app, see [Measuring Startup](./perf-kit).

## Compare against a baseline

By default a report compares against the previous build for that output directory. Pin a baseline before trying several changes.

```sh
cd node_modules/.rolldown/report/dist
cp .state.json baseline.json
```

Subsequent reports show both comparisons. Delete `baseline.json` to unpin it. A clean install also removes reports and baselines stored under `node_modules`.

Build each version a few times on the same machine to see whether the difference is consistent.
