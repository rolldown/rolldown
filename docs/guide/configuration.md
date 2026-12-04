# Configuring a Build

Set [`input`](/reference/InputOptions.input) to the files where the build starts. Use [`output`](/reference/Interface.OutputOptions) to choose the format, location, and filenames of the bundle. Run `npx rolldown -c` to load the config. See the [CLI reference](/apis/cli#configuration-files) for config file discovery and loaders.

## Choose a platform

Set [`platform`](/reference/InputOptions.platform) to choose how imports resolve and [`output.format`](/reference/OutputOptions.format) to choose the module syntax. Here, the Node platform leaves imports such as `node:fs` external. The `esm` format writes ES module imports and exports to `dist/notes.mjs`.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  platform: 'node',
  output: { file: 'dist/notes.mjs', format: 'esm' },
});
```

Rolldown defaults to `node` for CommonJS output and `browser` otherwise. Choose `neutral` for a library that needs neither platform’s package conditions. Browser builds need browser implementations of any Node APIs they use.

On the browser platform, Rolldown replaces `process.env.NODE_ENV` with `'production'` when [`output.minify`](/reference/OutputOptions.minify) is `true` or an options object. With `false`, `'dce-only'`, or the default, it uses `'development'`. An explicit [`transform.define`](/reference/InputOptions.transform#define) for that key takes precedence.

## <span id="change-an-option-while-watching">Choose options for watch mode</span> {#choose-options-for-watch-mode}

Export a function to choose the options when the CLI loads the config. Here, `--watch` enables source maps and a one-off build enables minification.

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

## Build more than one target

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
