# Configuring a Build

::: info About this page
- **Read this page when** you set a build’s platform and output format, or when one set of options no longer fits every build.
- **Go deeper:** [Non-ESM Output Formats](/in-depth/non-esm-output-formats), for when to choose CommonJS, IIFE, or UMD output.
:::

A Rolldown config file exports the options for your builds.
Set [`input`](/reference/InputOptions.input) to the files where the build starts. Use [`output`](/reference/Interface.OutputOptions) to choose the bundle’s format, location, and filenames.
Run `npx rolldown -c` to load the config file.
See the [CLI reference](/apis/cli#configuration-files) for config file discovery and loaders.

## Choose a platform and format {#choose-a-platform}

Set [`platform`](/reference/InputOptions.platform) to choose how imports resolve and [`output.format`](/reference/OutputOptions.format) to choose the module syntax.
The Node platform leaves imports such as `node:fs` external.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  platform: 'node',
  output: {
    file: 'dist/notes.mjs',
    format: 'esm',
  },
});
```

Rolldown defaults to `node` for CommonJS output and `browser` otherwise.
Choose `neutral` for a library that needs neither platform’s package conditions.
See the [`platform` reference](/reference/InputOptions.platform) for using Node APIs in browser builds.

On the browser platform, Rolldown replaces `process.env.NODE_ENV` with `'production'` when [`output.minify`](/reference/OutputOptions.minify) is `true` or an options object. With `false`, `'dce-only'`, or the default, it uses `'development'`. An explicit [`transform.define`](/reference/InputOptions.transform#define) for that key takes precedence.

## <span id="change-an-option-while-watching">Use different options in watch mode</span> {#choose-options-for-watch-mode}

You may want source maps while you develop in watch mode and minified output for release.
Export a function to choose options when the CLI loads the config.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig(({ watch }) => ({
  input: 'src/main.ts',
  output: {
    file: 'dist/main.mjs',
    sourcemap: Boolean(watch),
    minify: !watch,
  },
}));
```

Run `npx rolldown -c -w` for source maps or `npx rolldown -c` for minified output. To override that setting for a single build, run `npx rolldown -c --no-minify`.

Your own arguments are passed too. Start their names with `config`, for example `--configDebug`, so that Rolldown doesn't warn about an unrecognized option.

## Build more than one target

Each build has one `platform`, so a browser client and a Node.js server need separate builds.
Use an array of configurations for targets with different inputs, platforms, or plugins. The CLI runs them in order.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig([
  {
    input: 'src/app.ts',
    platform: 'browser',
    output: { dir: 'dist/client' },
  },
  {
    input: 'src/server.ts',
    platform: 'node',
    output: { file: 'dist/server.mjs' },
  },
]);
```

For several formats of the same entry, use an [array of outputs](./libraries).
