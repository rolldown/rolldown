# Configuring a Build

The `input` and `output` options describe different parts of a build. Input options apply when Rolldown finds and transforms modules. Output options describe how to package those modules for a runtime.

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

The platform affects package resolution. The Node preset recognizes Node built-ins and the browser preset prefers browser package entries. Browser builds need browser implementations of any Node APIs they use. The neutral preset omits platform-specific export conditions. The default platform is `node` for CommonJS output and `browser` otherwise. On the browser platform, Rolldown also replaces `process.env.NODE_ENV` with `'production'` for full minification and `'development'` by default. Set `transform.define['process.env.NODE_ENV']` explicitly if build mode and minification are independent in your project.

## Change an option while watching

Export a function to read CLI arguments. Here, development builds include source maps and production builds turn on minification.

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

Run `npx rolldown -c -w` to select the development settings. You can override individual config values on the command line. For example, `npx rolldown -c --no-minify` produces a readable one-off build.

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
