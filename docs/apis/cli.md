# Command Line Interface

Run the local CLI with `npx rolldown` or invoke `rolldown` from a package script.

```sh
npx rolldown src/main.ts --file dist/main.mjs
npx rolldown -c --minify
npx rolldown -c --watch
```

With a positional input and no config, `--file`, or `--dir`, the CLI prints the generated output to the terminal. Use `--dir` to write a build that produces multiple chunks.

## Configuration files

`-c` or `--config` looks for `rolldown.config.{js,mjs,cjs,ts,mts,cts}` in the working directory. Supply a filename to select another config. CLI flags override matching options in the config.

```sh
npx rolldown -c configs/browser.ts --dir dist/preview
```

The default loader bundles the config before importing it. Use `--configLoader native` to import it directly when the runtime supports the file’s syntax and imports. See [Configuring a Build](/guide/configuration) for config functions and arrays.

## Environment variables

`--environment` sets values in `process.env` before the config loads. A name without a value becomes the string `'true'`. Later assignments override earlier ones.

```sh
npx rolldown -c --environment BUILD:preview,ANALYZE
```

Read `process.env.BUILD` in the config to select the preview output. To embed a value in application code, use [`transform.define`](/guide/transforms#replace-a-build-time-constant).

## Boolean and nested flags

Use `--minify` to enable minification and `--no-minify` to disable it. Boolean flags take their value from the flag itself. Options with nested fields use dot notation, for example `--codeSplitting.minSize 30000`.

## Watch {#w-watch}

`-w` and `--watch` rebuild on file changes. Without a config file, pass an output path, for example `npx rolldown src/main.ts --dir dist --watch`. With `-c --watch`, the CLI sets `ROLLDOWN_WATCH` and `ROLLUP_WATCH` to `'true'` in watch mode. Plugins can read `this.meta.watchMode`. [Watch Mode](/guide/watch-mode)

## All flags

Run `npx rolldown --help` for the flags supported by your installation and `npx rolldown --version` to print the version.

<script setup>
import { data } from '../data-loading/cli-help.data'
</script>

```sh-vue
{{ data.help }}
```
