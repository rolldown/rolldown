# Command Line Interface

Rolldown can be used from the command line. You can provide an optional Rolldown configuration file to simplify command line usage and enable advanced Rolldown functionality.

## Configuration Files

Rolldown configuration files are optional, but they are powerful and convenient and thus **recommended**.
A config file is an ES module that exports a default object with the desired options.
Typically, it is called `rolldown.config.js` and sits in the root directory of your project.
You can also use CJS syntax in CJS files, which uses `module.exports` instead of `export default`.
Rolldown also natively supports TypeScript configuration files.

Consult the [reference](/reference/) for a comprehensive list of options you can include in your config file.

```js [rolldown.config.js]
export default {
  input: 'src/main.js',
  output: {
    file: 'bundle.js',
    format: 'cjs',
  },
};
```

To use a config file with Rolldown, pass the `-c` (or `--config`) flag:

```shell
rolldown -c                 # use rolldown.config.{js,mjs,cjs,ts,mts,cts}
rolldown --config           # same as above
rolldown -c my.config.js    # use a custom config file
```

If you don't pass a file name, Rolldown will try to load `rolldown.config.{js,mjs,cjs,ts,mts,cts}` in the working directory.
If no config file is found, Rolldown will show an error.

You can also export a function from your config file. The function will be called with command line arguments so you can dynamically adapt your configuration:

```js [rolldown.config.js]
import { defineConfig } from 'rolldown';

export default defineConfig((commandLineArgs) => {
  if (commandLineArgs.watch) {
    // watch-specific config
  }
  return {
    input: 'src/main.js',
  };
});
```

Your own arguments are passed too. Start their names with `config`, for example `--configDebug`, so that Rolldown doesn't warn about an unrecognized option.

### Config Loaders

By default Rolldown loads a config file by bundling it with Rolldown first (`configLoader: 'bundle'`). This works on any supported runtime, including for TypeScript configs.

If your runtime can import the config directly (Node.js 22.18+ (native TypeScript type stripping), Bun, Deno, or a loader registered via `--import` (e.g. `tsx`, `jiti`)), you can skip the bundling step with the `native` loader:

```shell
rolldown -c rolldown.config.ts --configLoader native
```

The `native` loader is more simple and is planned to be the default in the future.

### Config Intellisense

Since Rolldown ships with TypeScript typings, you can leverage your IDE's intellisense with JSDoc type hints:

```js [rolldown.config.js]
/** @type {import('rolldown').RolldownOptions} */
export default {
  // ...
};
```

Alternatively you can use the `defineConfig` helper, which provides intellisense without the need for JSDoc annotations:

```js [rolldown.config.js]
import { defineConfig } from 'rolldown';

export default defineConfig({
  // ...
});
```

### Configuration Arrays

To build different bundles from different inputs, you can supply an array of configuration objects:

```js [rolldown.config.js]
import { defineConfig } from 'rolldown';

export default defineConfig([
  {
    input: 'src/main.js',
    output: { format: 'esm', entryFileNames: 'bundle.esm.js' },
  },
  {
    input: 'src/main.js',
    output: { format: 'cjs', entryFileNames: 'bundle.cjs.js' },
  },
]);
```

::: tip Different outputs with same inputs

You can also supply an array for the `output` option to generate multiple outputs from the same input:

```js [rolldown.config.js]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.js',
  output: [
    { format: 'esm', entryFileNames: 'bundle.esm.js' },
    { format: 'cjs', entryFileNames: 'bundle.cjs.js' },
  ],
});
```

:::

## Command Line Flags

Flags can be passed as `--foo`, `--foo <value>`, or `--foo=<value>`. Boolean flags like `--minify` don't need a value, while key-value options like `--transform.define` use comma-separated syntax: `--transform.define key:value,key2:value2`. Many flags have short aliases (e.g., `-m` for `--minify`, `-f` for `--format`).

::: warning Disabling boolean flags

To turn a boolean flag _off_, prefix it with `--no-`, e.g. `--no-minify` or `--no-codeSplitting`. Passing `false` as a value—`--minify false` or `--codeSplitting=false`—is **not** supported and will error, because the value is read as the string `"false"` rather than a boolean. This matches [Rollup's CLI behavior](https://rollupjs.org/command-line-interface/) (`--no-treeshake`, etc.).

Some flags accept either a boolean or an object (e.g. `codeSplitting`). For those you can:

- enable with defaults: `--codeSplitting`
- disable: `--no-codeSplitting`
- set nested fields with dot-notation: `--codeSplitting.minSize 30000`

:::

::: info Integration into other tools

Note that your shell interprets arguments before Rolldown sees them—quotes and wildcards may behave unexpectedly. For advanced build processes or integration into other tools, consider using the [JavaScript API](/apis/bundler-api) instead. Key differences when switching from config files to the API:

- Configuration must be an object (not a Promise or function)
- Run [`rolldown.rolldown`](/reference/Function.rolldown) separately for each set of `inputOptions` (no config arrays)
- Use [`bundle.generate(outputOptions)`](/reference/Interface.RolldownBuild#generate) or [`bundle.write(outputOptions)`](/reference/Interface.RolldownBuild#write) instead of the `output` option

:::

Many options have command line flag equivalents.
See the [reference](/reference/) for details of those flags.
In those cases, any arguments passed here will override the config file, if you're using one.
This is a list of all supported flags:

<script setup>
import { data } from '../data-loading/cli-help.data'
</script>

```sh-vue
{{ data.help }}
```

The flags listed below are only available via the command line interface.

### `-c, --config <filename>`

Use the specified config file. If the argument is used but no filename is specified, Rolldown will look for a default config file. See [Configuration Files](#configuration-files) for more details.

### `--configLoader <loader>`

How to load the config file. One of:

- `bundle` (default): bundle the config with Rolldown before importing it.
- `native`: import the config directly, relying on the runtime for TypeScript and loader support. See [Config Loaders](#config-loaders).

### `-h` / `--help`

Show the help message.

### `-v` / `--version`

Show the installed version number.

### `-w` / `--watch`

Rebuild the bundle when source files change on disk.

::: info `ROLLDOWN_WATCH` env
While in watch mode, the `ROLLDOWN_WATCH` and `ROLLUP_WATCH` environment variable will be set to `true` by Rolldown's command line interface and can be checked by other processes. Plugins should instead check [`this.meta.watchMode`](/reference/Interface.PluginContextMeta#watchmode), which is independent of the command line interface.
:::

### `--silent`

Don't print warnings, logs or build summaries to the console, including the status messages of watch mode. Errors are still printed, and so is the bundle when it is written to stdout.

If your config file contains an [`onLog`](/reference/InputOptions.onLog) or [`onwarn`](/reference/InputOptions.onwarn) handler, it is still called. The same goes for plugins with an [`onLog`](/reference/Interface.Plugin#onlog) hook. To prevent that as well, also set [`logLevel`](/reference/InputOptions.logLevel) or pass `--logLevel silent`.

### `--environment <values>`

Pass additional settings to the config file via `process.env`.
Values are comma-separated key-value pairs, where a value of `true` can be omitted.

For example:

```shell
rolldown -c --environment INCLUDE_DEPS,BUILD:production
```

This will set `process.env.INCLUDE_DEPS = 'true'` and `process.env.BUILD = 'production'`.

You can invoke this option multiple times.
In that case, subsequently set variables will overwrite previous definitions.

::: tip Overwriting the values
If you have `package.json` scripts:

```json
{
  "scripts": {
    "build": "rolldown -c --environment BUILD:production"
  }
}
```

you can call this script with `npm run build -- --environment BUILD:development` to set `process.env.BUILD="development"`.

:::
