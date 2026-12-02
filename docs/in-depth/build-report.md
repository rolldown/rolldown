# Build Reports

Use a build report to answer two questions about a bundle. Where did the build spend its time, and which modules reached the output? Reports are experimental and available in Rolldown 1.3.0 and later.

```sh
npx rolldown src/main.ts --dir dist --devtools.mode report
```

For a config-based build, set `devtools: { mode: 'report' }`. Open `node_modules/.rolldown/report/dist/entry.md` after the build finishes. The directory follows the output path relative to `cwd`, with `..` segments written as `__`. The JavaScript API writes the report when you [close the bundle](/apis/bundler-api).

## Find the source of a change {#files}

| Question                                        | File                         |
| ----------------------------------------------- | ---------------------------- |
| Did time, size, or the number of chunks change? | `entry.md`, then `delta.md`  |
| Did a plugin run on files it never changed?     | `timing.md`                  |
| Which entry pulls in a large dependency?        | `graph.md`                   |
| What went into a chunk?                         | `chunks.md` and `modules.md` |
| Did two versions of the same package ship?      | `packages.md`                |

For example, open `timing.md` if a Markdown plugin has many no-op calls. Add a [hook filter](/apis/plugin-api/hook-filters), rebuild the same entry, then compare the call counts and timings.

## Read retained size

Suppose the editor imports a Markdown parser and a formatter. The list also imports the formatter. Deferring the editor can move the parser out of the initial load, but the formatter must stay. The editor’s **retained size** estimates the rendered module bytes that leave the initial load when all eager paths to it are cut. It does not measure network compression or startup time. Compare the per-entry initial load in `delta.md` after moving the import.

## Compare against a baseline

By default a report compares against the previous build for that output directory. Pin a baseline before trying several changes.

```sh
cd node_modules/.rolldown/report/dist
cp .state.json baseline.json
```

Subsequent reports show both comparisons. Delete `baseline.json` to unpin it. For automation, read the `metrics` object in `metrics.json`, for example `jq -e '.metrics["output.total_bytes"] < 2000000' metrics.json`. The complete graphs are in `module-graph.json` and `chunk-graph.json`.

Sizes are measured before compression and before output hooks add files. Watch mode does not write reports. A bundle with several outputs uses the first output’s directory and reports on the last output. A clean install removes reports and baselines stored under `node_modules`. For runtime measurements, see [Measuring Startup](./perf-kit).
