# Code Splitting

::: info About this page
- **Read this page when** you want to load a feature on demand or produce a single script.
- **Read first:** [Core Concepts](./core-concepts), for entries and chunks.
- **Go deeper:** [How Rolldown Splits Code](/in-depth/automatic-code-splitting), for the chunks Rolldown creates by default.
:::

Code splitting divides the output into several files, called chunks, so a page can download each part of its code when that part is needed instead of all at once.
Rolldown can put a module loaded with `import()` in a separate chunk that loads when the call runs.
Rolldown can also put modules that several entries need into a shared chunk.

Use `import()` when a feature can load after the rest of the app. A notes app can show a list immediately and load its editor when the user opens a note.

```ts [src/main.ts]
const edit = document.querySelector<HTMLButtonElement>('#edit');

edit?.addEventListener('click', async () => {
  const { openEditor } = await import('./editor');
  openEditor();
});
```

```ts [src/editor.ts]
export function openEditor() {
  const editor = document.createElement('textarea');
  document.body.append(editor);
  editor.focus();
}
```

Build the entry and put this page in `dist/index.html`.

```sh
npx rolldown src/main.ts --dir dist
```

```html [dist/index.html]
<button id="edit">Edit note</button>
<script type="module" src="./main.js"></script>
```

Serve `dist` over HTTP and open the page. Open the browser’s Network panel, then click **Edit note** on the page. The browser requests the editor chunk, then the textarea appears.

When several entries use the same modules, Rolldown [shares chunks between entries](/in-depth/automatic-code-splitting).

## Produce a single script

If you need one output file instead of several, turn code splitting off.
With one input, set [`output.codeSplitting: false`](/reference/OutputOptions.codeSplitting) to bundle the editor into the entry.
Clicking **Edit note** still opens the editor asynchronously. The browser already has its code.
External imports still load at runtime.

## Put a dependency in its own chunk

By default, Rolldown decides which modules go into each chunk.
[Chunk groups](/in-depth/manual-code-splitting) let you choose.
For example, if the editor uses `marked`, put the parser in its own group so browsers can reuse the cached file when only the editor changes.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

const markdownId = /[\\/]node_modules[\\/]marked[\\/]/;

export default defineConfig({
  input: 'src/main.ts',
  output: {
    dir: 'dist',
    chunkFileNames: '[name]-[hash].js',
    codeSplitting: {
      groups: [{ name: 'markdown', test: markdownId }],
    },
  },
});
```

[`test`](/reference/TypeAlias.CodeSplittingGroup#test) matches resolved module IDs.
A static import from the main entry still fetches the separate parser chunk at startup. Import `marked` from the lazy editor to delay that download.

### When two groups match a module {#match-overlapping-groups}

If a general vendor group also matches `marked`, give the Markdown group a higher [`priority`](/reference/TypeAlias.CodeSplittingGroup#priority).
Ties go to the earlier group.
Rolldown splits modules left out of all groups automatically.

### Set sharing and size thresholds

Besides matching module IDs, a group can check how many entries share a module and how large its modules are in total.
Add this group under [`output.codeSplitting.groups`](/reference/OutputOptions.codeSplitting#groups). It selects dependencies used by at least two entries and needs at least 20,000 bytes of modules, including the dependencies they pull in.

```ts
const sharedDependencies = {
  name: 'shared-dependencies',
  test: /[\\/]node_modules[\\/]/,
  minShareCount: 2,
  minSize: 20_000,
};
```

If the group misses `minSize`, another group can take the modules, or Rolldown can split them automatically.
Use [`maxSize`](/reference/TypeAlias.CodeSplittingGroup#maxsize) to set a target chunk size in source bytes.
A single module can exceed the target. Rolldown can also keep a larger chunk when splitting it would produce one smaller than `minSize`.

### Group by entry

With [`entriesAware: true`](/reference/TypeAlias.CodeSplittingGroup#entriesaware), Rolldown splits a group’s modules by the entries that use them.
The lazy editor counts as an entry, so the list can skip downloading dependencies that only the editor uses.
Check each entry’s chunks in the [build report](/in-depth/build-report).

### Group only startup dependencies

Add `tags: ['$initial']` to a group to select modules that an [`input`](/reference/InputOptions.input) entry reaches through static imports or bundled `require()` calls.
Combine it with `test: /[\\/]node_modules[\\/]/` to select startup dependencies.
A dependency used only by the lazy editor stays out of this group.
A dependency used by both the list and the editor still qualifies.

See [how chunk groups pull in dependencies](/in-depth/manual-code-splitting#why-is-an-unmatched-module-in-the-group) before changing which modules can join the group.

## Run a module on first use {#load-code-before-evaluating-it}

Some modules do setup work at the top level that the app does not need right away.
Normally, a module runs before any code can read its exports.

Use `import defer` to load a module and delay its evaluation until code reads one of its exports.
Turn on [`experimental.importDefer`](/reference/InputOptions.experimental#importdefer) in Rolldown 1.4 or later.

```js [rolldown.config.mjs]
export default {
  input: 'src/main.js',
  experimental: { importDefer: true },
  output: {
    dir: 'dist',
    entryFileNames: '[name].mjs',
    chunkFileNames: '[name]-[hash].mjs',
  },
};
```

```js [src/search.js]
console.log('Preparing search');
export const normalize = (text) => text.toLowerCase();
```

```js [src/main.js]
import defer * as search from './search.js';

console.log('Notes ready');
console.log(search.normalize('Draft'));
```

The `.mjs` filenames let Node load every generated chunk as an ES module.

```sh
npx rolldown -c
node dist/main.mjs
```

The bundle prints `Notes ready`, `Preparing search`, then `draft` because reading `search.normalize` triggers evaluation.

Use `import.defer()` to control when to fetch the chunk as well.

```js [src/main.js]
const search = await import.defer('./search.js');
console.log('Search loaded');
console.log(search.normalize('Draft'));
```

Rebuild and rerun `dist/main.mjs`.
`Search loaded` appears before `Preparing search`.
A regular `await import()` evaluates the target module before it returns the namespace.
See [when deferral is available](/in-depth/deferred-imports).

## Start independent requests together

Bundling can also change when code runs.
When Rolldown combines separate modules into one chunk, their top-level `await`s can run in sequence. To overlap independent requests, start them in one module and await them together.

```js
const [settings, translations] = await Promise.all([
  fetch('/settings.json').then((response) => response.json()),
  fetch('/translations.json').then((response) => response.json()),
]);
```

Both fetches start before the `await`. See [Top-Level Await](/in-depth/tla-in-rolldown).

## Support a CommonJS caller

CommonJS output cannot contain top-level `await`.
For a library that also ships CommonJS, put asynchronous setup in an exported async function and let callers await it.

```js [src/settings.js]
export async function loadSettings(url) {
  const response = await fetch(url);
  return response.json();
}
```

Build with `npx rolldown src/settings.js --format cjs --file dist/settings.cjs`.
Call `require('./dist/settings.cjs').loadSettings(url)` and await the result.

## Compile a worker as a second entry

A web worker loads its script from its own URL instead of through `import`.
Give the worker its own entry so Rolldown compiles its TypeScript and bundles its imports.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: {
    main: 'src/start-worker.ts',
    worker: 'src/worker.ts',
  },
  output: { dir: 'dist', entryFileNames: '[name].js' },
});
```

```ts [src/start-worker.ts]
const url = new URL('./worker.js', import.meta.url);
const worker = new Worker(url, { type: 'module' });
worker.onmessage = ({ data }) => console.log(data);
worker.postMessage('Take a short note');
```

```ts [src/worker.ts]
import { countWords } from './words';

self.onmessage = ({ data }: MessageEvent<string>) => {
  self.postMessage(countWords(data));
};
```

Use `src/words.ts` from [Getting Started](/guide/getting-started) and build with `npx rolldown -c`.
In a page served from `dist`, load `<script type="module" src="./main.js"></script>`.
The browser requests `worker.js` and prints `4`.
If a plugin needs a content-hashed URL, [emit the worker as a chunk](/apis/plugin-api/file-urls#emit-javascript-as-a-chunk) and use the returned reference in its file URL.
