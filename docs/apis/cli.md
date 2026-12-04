# Command Line Interface

Run the local CLI with `npx rolldown` or invoke `rolldown` from a package script.

```sh
npx rolldown src/main.ts --file dist/main.mjs
npx rolldown -c --minify
npx rolldown -c --watch
```

With only an input filename, the CLI prints the bundle to the terminal. Pass `--file` for a single output file or `--dir` for a split build.

## Configuration files

`-c` or `--config` looks for `rolldown.config.{js,mjs,cjs,ts,mts,cts}` in the working directory. Supply a filename to select another config. CLI flags override matching options in the config.

```sh
npx rolldown -c configs/browser.ts --dir dist/preview
```

The default loader imports JavaScript configs directly.
It bundles TypeScript configs unless `NODE_OPTIONS` includes `--import=tsx`.
Use `--configLoader native` to let the runtime load a TypeScript config.
This works with Bun, Deno, or Node.js with [type stripping](https://nodejs.org/api/typescript.html#type-stripping) enabled, including Node.js 22.18 and later on the Node 22 line.
To use `tsx` on a Node.js version without type stripping, install `tsx` and pass `--import tsx` to `node` before the Rolldown CLI script.
See [Configuring a Build](/guide/configuration) for config functions and arrays.

## Environment variables

`--environment` sets values in `process.env` before the config loads. A name without a value becomes the string `'true'`. Later assignments override earlier ones.

```sh
npx rolldown -c --environment BUILD:preview,ANALYZE
```

Read `process.env.BUILD` in the config to select the preview output. To embed a value in application code, use [`transform.define`](/guide/transforms#replace-a-build-time-constant).

## Boolean and nested flags

Use `--minify` to enable minification and `--no-minify` to disable it.
Options with nested fields use dot notation, for example `--codeSplitting.minSize 30000`.

## Watch {#w-watch}

`-w` and `--watch` rebuild on file changes.
Without a config file, pass an output path, for example `npx rolldown src/main.ts --dir dist --watch`.
With `-c --watch`, the CLI sets `ROLLDOWN_WATCH` and `ROLLUP_WATCH` to `'true'`.
Plugins can read `this.meta.watchMode`.
See [Watch Mode](/guide/watch-mode) for more ways to watch a build.

## All flags

Run `npx rolldown --help` for the flags supported by your installation and `npx rolldown --version` to print the version.

<script setup>
import { data } from '../data-loading/cli-help.data'
</script>

<pre style="white-space: pre-wrap; overflow-wrap: anywhere"><code>{{ data.help }}</code></pre>
