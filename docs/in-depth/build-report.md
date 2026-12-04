# Build Reports

Generate a build report to see where time went and what reached each entry. Reports are experimental and require Rolldown 1.3.0 or later.

```sh
npx rolldown src/main.ts --dir dist --devtools.mode report
```

Open `node_modules/.rolldown/report/dist/entry.md`. To enable reports in your config, set [`devtools: { mode: 'report' }`](/reference/InputOptions.devtools). The report directory mirrors the output path relative to `cwd`, replacing `..` with `__`. In a build script, [close the bundle](/apis/bundler-api) to write the report.

## Choose a report file {#files}

| Question                                        | File                         |
| ----------------------------------------------- | ---------------------------- |
| Did time, size, or the number of chunks change? | `entry.md`, then `delta.md`  |
| Did a plugin run on files it never changed?     | `timing.md`                  |
| Which entry pulls in a large dependency?        | `graph.md`                   |
| What went into a chunk?                         | `chunks.md` and `modules.md` |
| Did two versions of the same package ship?      | `packages.md`                |

If `timing.md` shows a Markdown plugin doing no work on most calls, [filter its hooks](/apis/plugin-api/hook-filters), rebuild, and compare the call counts.

For a size check in CI, read the metrics directly. From the report directory, `jq -e '.metrics["output.total_bytes"] < 2000000' metrics.json` exits unsuccessfully when the total reaches two million bytes. The complete graphs are in `module-graph.json` and `chunk-graph.json`.

## Read retained size

The editor imports a parser and a formatter. The list also needs the formatter. Making the editor lazy can move the parser out of the initial load, but the formatter stays. **Retained size** estimates the rendered module bytes that can leave the initial load across all user-defined entries when all eager paths to that module are cut. Compare `delta.md` after making the change.

## What the report measures

Sizes are uncompressed and exclude files added in `generateBundle` or `writeBundle`. Watch mode produces no report. For multiple outputs, the report describes the last output in the first output’s report directory. To measure the running app, see [Measuring Startup](./perf-kit).

## Compare against a baseline

By default a report compares against the previous build for that output directory. Pin a baseline before trying several changes.

```sh
cd node_modules/.rolldown/report/dist
cp .state.json baseline.json
```

Subsequent reports show both comparisons. Delete `baseline.json` to unpin it. A clean install also removes reports and baselines stored under `node_modules`.
