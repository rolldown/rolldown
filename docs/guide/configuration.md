# Configuring a Build

Set `input` to the files where the build starts. Set `output` to choose the format, location, and filenames of the bundle.

## Choose a platform

For a command-line tool that uses Node built-ins, set `platform: 'node'`. You can still emit ES modules.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  platform: 'node',
  output: { file: 'dist/notes.mjs', format: 'esm' },
});
```

Rolldown defaults to `node` for CommonJS output and `browser` otherwise. Choose `neutral` for a library that needs neither platform’s package conditions. Browser builds need browser implementations of any Node APIs they use.

On the browser platform, full minification sets `process.env.NODE_ENV` to `'production'`. The default build uses `'development'`. To choose independently of minification, [define the value explicitly](./transforms#replace-a-build-time-constant).

## Change an option while watching

Export a function to select build options from the CLI arguments.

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

For several formats of the same entry, use an [array of outputs](./libraries). The [CLI reference](/apis/cli) covers config discovery, loaders, and environment variables.
