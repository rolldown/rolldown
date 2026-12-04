# Getting Started

Write a TypeScript word counter, bundle it, and run the JavaScript in Node.js.

## Install Rolldown {#installation}

In an empty directory, run `npm init -y`. Use Node.js 20.19+ within 20.x, or 22.12 or later.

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

<span id="release-channels"></span>Need a [preview build](./troubleshooting#try-an-unreleased-fix) or a [WASI binary](./troubleshooting#the-native-binding-is-missing)?

## Write the entry

Create these two files in a new `src` directory.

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

Node prints `4`. Open `dist/main.mjs` to see the word counter and its caller in one file, with the type annotation removed.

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

Run `npm run build`. To try watch mode, run `npm run dev`, edit the note, and rerun `node dist/main.mjs` in another terminal.

## Next steps

Continue with [Core Concepts](./core-concepts) to see how a second entry changes the output, or try one of these tasks:

- <a id="using-plugins" href="/builtin-plugins/">Use a plugin</a> to load a file format such as YAML.
- <a id="using-the-api" href="/apis/bundler-api">Build from JavaScript</a> to inspect generated files in memory or write multiple formats.
- <a id="using-the-watcher" href="/guide/watch-mode">Watch for changes</a> and run code when a rebuild finishes.
