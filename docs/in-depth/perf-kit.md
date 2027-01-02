# Measuring Startup

A smaller bundle can still take longer to start. Use `@rolldown/perf-kit` to measure a production build’s startup against a fixed baseline.
It supports browser pages, Node.js or Deno servers, and Cloudflare Workers.

::: warning Experimental
Commands and reports can change between releases.
:::

## Configure the build

Use Node.js 22 or later.
Use Rolldown 1.3.0 or later to include the chunk graph in the build report.
For a browser measurement, install Chrome or Edge locally.
Set `CHROME_PATH` to select a particular executable.
Build the app with source maps and a [build report](./build-report).

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  devtools: { mode: 'report' },
  output: { dir: 'dist', sourcemap: true },
});
```

The page scan needs an HTML entry that loads the built JavaScript.
If Vite owns the build, set `build.sourcemap: true` and `build.rolldownOptions.devtools.mode: 'report'`.

## Compare two page builds

From the application directory, scan the routes you want to compare.

```sh
npx @rolldown/perf-kit scan --app . --pages /notes,/settings
```

The first scan pins a baseline in `.perf-kit/`. Change one import, rebuild, and run `npx @rolldown/perf-kit scan --no-early-stop`. If the change improves the measurement beyond noise and the app behaves correctly, run `scan --pin` with the same CLI. Finish with `scan --parity` and `verdict`. Use the same machine and throttle for both builds. The rendered-output comparison covers the measured routes. Use application tests for interactions and authenticated states.

## Find code that can load later

The graph commands use the build report and can run without a browser.

```sh
npx @rolldown/perf-kit graph
npx @rolldown/perf-kit why src/editor.ts
npx @rolldown/perf-kit what-if src/editor.ts
npx @rolldown/perf-kit cut src/editor.ts
```

`why` traces a module back to the entry. `what-if` estimates the bytes that can leave the initial load. `cut` identifies import statements to change when several paths reach the same module. Measure the first interaction that actually opens the editor as well as the initial page.

## Measure a server or Worker

```sh
npx @rolldown/perf-kit node-scan \
  --entry dist/server.js --ready port:3000
```

For Deno, write an executable script that runs `exec deno run -A "$@"` and pass its absolute path to `--exec`. With `--exec deno`, the server has no network permission.

For a Worker project using Wrangler and version 1 of the Cloudflare Vite plugin, install `@rolldown/perf-kit` as a dev dependency and run the following commands. perf-kit doesn’t support version 2 of the plugin yet.

```sh
npx perf-kit worker-config --app .
npx vite build --config perf-kit.vite.config.ts
npx perf-kit worker-scan --app . --request /
```

Run `npx @rolldown/perf-kit help` or see the [package README](https://github.com/rolldown/rolldown/blob/main/packages/perf-kit/README.md) for the commands.
To have an AI coding agent run the measurement, give it the prompt for a [browser page](https://github.com/rolldown/rolldown/blob/main/packages/perf-kit/PROMPTS.md#browser-page-load), a [Node or Deno server](https://github.com/rolldown/rolldown/blob/main/packages/perf-kit/PROMPTS.md#node-or-deno-server-startup), or a [Cloudflare Worker](https://github.com/rolldown/rolldown/blob/main/packages/perf-kit/PROMPTS.md#cloudflare-worker-startup).
