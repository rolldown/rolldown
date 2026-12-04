# Code Splitting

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

Serve `dist` over HTTP and open the page. In the browser’s Network panel, click **Edit note**. The browser requests the editor chunk, then the textarea appears.

When several entries use the same modules, Rolldown [shares chunks between entries](/in-depth/automatic-code-splitting).

## Produce a single script

With one input, set [`output.codeSplitting: false`](/reference/OutputOptions.codeSplitting) to bundle the editor into the entry.
In this example Rolldown replaces the bundled `import()` with a `Promise.resolve().then(...)` call that initializes the editor on click.
External imports still load at runtime.

## Put a dependency in its own chunk

If the editor uses `marked`, give the parser its own group so the browser can reuse the file across changes to the editor.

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
Import the parser from the lazy editor to delay fetching it.
A static import from the main entry would fetch it at startup even in its own file.

### Match overlapping groups

If a general vendor group also matches `marked`, give the Markdown group a higher [`priority`](/reference/TypeAlias.CodeSplittingGroup#priority).
Ties go to the earlier group.
Rolldown splits unclaimed modules automatically.

### Set sharing and size thresholds

Add this group under [`output.codeSplitting.groups`](/reference/OutputOptions.codeSplitting#groups) to select dependencies used by at least two entries and require 20,000 bytes of matching modules.

```ts
const sharedDependencies = {
  name: 'shared-dependencies',
  test: /[\\/]node_modules[\\/]/,
  minShareCount: 2,
  minSize: 20_000,
};
```

If the group misses `minSize`, another group can take the modules, or Rolldown can split them automatically.
[`maxSize`](/reference/TypeAlias.CodeSplittingGroup#maxsize) is a target in source bytes.
A single module can exceed it, and Rolldown can keep a larger chunk when splitting it would create one below `minSize`.

### Group by entry

With [`entriesAware: true`](/reference/TypeAlias.CodeSplittingGroup#entriesaware), Rolldown separates modules in a group by the entries that use them.
Use it to keep the list from downloading dependencies used only by the editor.
Check each entry’s chunks in the [build report](/in-depth/build-report).

### Group only startup dependencies

Add `tags: ['$initial']` to a group to select modules that a user-defined entry reaches through static imports.
Combine it with `test: /[\\/]node_modules[\\/]/` to select startup dependencies.
A dependency used only by a lazy route stays out of this group.
One shared by the initial screen and the lazy route still qualifies.

See [how chunk groups pull in dependencies](/in-depth/manual-code-splitting#why-is-an-unmatched-module-in-the-group) before changing which modules can join the group.

## Load code before evaluating it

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

```js
const [settings, translations] = await Promise.all([
  fetch('/settings.json').then((response) => response.json()),
  fetch('/translations.json').then((response) => response.json()),
]);
```

The two fetches start before the `await`.
Separate [top-level awaits](/in-depth/tla-in-rolldown) can run one after the other in bundled output.

## Support a CommonJS caller

For a library that also ships CommonJS, put asynchronous initialization inside an exported async function and let callers await it.

```js [src/settings.js]
export async function loadSettings(url) {
  const response = await fetch(url);
  return response.json();
}
```

Build with `npx rolldown src/settings.js --format cjs --file dist/settings.cjs`.
Call `require('./dist/settings.cjs').loadSettings(url)` and await the result.

## Compile a worker as a second entry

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
If a plugin needs a content-hashed URL, [emit the worker as a chunk](/apis/plugin-api/file-urls#emit-javascript-as-a-chunk) and reference its file ID.
