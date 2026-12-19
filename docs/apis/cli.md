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

The default loader imports JavaScript configs directly and bundles TypeScript configs before importing them.
Pass `--configLoader native` to have the runtime load a TypeScript config.
Bun and Deno can load TypeScript directly, as can Node.js with [type stripping](https://nodejs.org/api/typescript.html#type-stripping) enabled. On the Node.js 22 line, type stripping is on by default starting in 22.18.
To load a TypeScript config directly on Node.js without type stripping enabled, install `tsx` and run `NODE_OPTIONS=--import=tsx npx rolldown -c`. The default loader then imports the TypeScript config through `tsx`.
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
See [Watch Mode](/guide/watch-mode) for the `watch()` API and watcher options.

## `--silent`

Don't print warnings, logs or build summaries to the console, including the status messages of watch mode. Errors are still printed, and so is the bundle when it is written to stdout.

If your config file contains an [`onLog`](/reference/InputOptions.onLog) or [`onwarn`](/reference/InputOptions.onwarn) handler, it is still called. The same goes for plugins with an [`onLog`](/reference/Interface.Plugin#onlog) hook. To prevent that as well, also set [`logLevel`](/reference/InputOptions.logLevel) or pass `--logLevel silent`.

## All flags

Run `npx rolldown --help` for the flags supported by your installation and `npx rolldown --version` to print the version.

<script setup>
import { data } from '../data-loading/cli-help.data'
</script>

```sh-vue
{{ data.help }}
```
