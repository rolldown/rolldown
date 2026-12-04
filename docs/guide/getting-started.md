# Getting Started

Let’s build a word counter for a notes app. We'll write it in TypeScript, bundle it with Rolldown, and run the JavaScript output in Node.js.

## Install Rolldown {#installation}

Start in an empty project directory with a `package.json`. If you need one, run `npm init -y`. Rolldown supports Node.js 20.19 or newer within 20.x, and Node.js 22.12 or later.

::: code-group

```sh [npm]
npm install -D rolldown
```

```sh [pnpm]
pnpm add -D rolldown
```

```sh [Yarn]
yarn add -D rolldown
```

```sh [Bun]
bun add -D rolldown
```

```sh [Vite+]
vp add -D rolldown
```

:::

::: details Installing a preview or an alternative binary
For a fix that has not reached npm, choose a successful commit build from [the preview registry](https://pkg.pr.new/~/rolldown/rolldown) and install its `rolldown` URL as a dev dependency. With pnpm, preview packages that depend on URL-based binaries need `blockExoticSubdeps: false` in `pnpm-workspace.yaml`. For the portable WASI build, see [native binding installation](./troubleshooting#the-native-binding-is-missing).
:::

## Write the entry

Create a `src` directory with these two files. The entry reads a note and prints its word count.

```ts [src/words.ts]
export function countWords(text: string) {
  return text.trim().split(/\s+/u).filter(Boolean).length;
}
```

```ts [src/main.ts]
import { countWords } from './words';

console.log(countWords('Take a short note'));
```

## Build and run {#your-first-bundle}

```sh
npx rolldown src/main.ts --file dist/main.mjs
node dist/main.mjs
```

You should see `4`. Open `dist/main.mjs`. It contains the function and its caller. Rolldown resolved `./words` and removed the TypeScript annotation, so Node can run the bundle on its own.

## Save the build {#using-the-config-file}

Create a configuration file next to `package.json`.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  output: { file: 'dist/main.mjs' },
});
```

Merge these scripts into `package.json`.

```json
{
  "scripts": {
    "build": "rolldown -c",
    "dev": "rolldown -c --watch"
  }
}
```

Run `npm run build` to produce the same file. Or run `npm run dev`, change the note, and run `node dist/main.mjs` in a second terminal to see the new count.

## Next steps

Continue with [Core Concepts](./core-concepts) to see how a second entry changes the output, or try one of these tasks:

- <a id="using-plugins" href="/builtin-plugins/">Use a plugin</a> to load a file format such as YAML.
- <a id="using-the-api" href="/apis/bundler-api">Build from JavaScript</a> to inspect generated files in memory or write multiple formats.
- <a id="using-the-watcher" href="/guide/watch-mode">Watch for changes</a> and run code when a rebuild finishes.
