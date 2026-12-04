# Assets and Module Types

Import JSON as data, embed text in JavaScript, or emit a file alongside the bundle. Use [`moduleTypes`](/reference/InputOptions.moduleTypes) to choose how to handle an extension.

## <span id="import-a-file-as-text">Embed text and emit an image</span> {#embed-text-and-emit-an-image}

Map `.md` to `text` to embed the starter note. Map `.png` to `asset` to ship its cover image as a separate file.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  moduleTypes: { '.md': 'text', '.png': 'asset' },
  output: {
    dir: 'dist',
    assetFileNames: 'assets/[name]-[hash][extname]',
  },
});
```

```ts [src/main.ts]
import starter from './welcome.md';
import cover from './cover.png';

console.log(starter, cover);
```

The bundle contains the text of `welcome.md`. Rolldown emits the PNG under `dist/assets` and exports a path relative to the chunk containing the asset reference. Changing the image changes its content hash.

## Choose the representation

| Module type | What the importer receives                                                   |
| ----------- | ---------------------------------------------------------------------------- |
| `json`      | The parsed value as a default export. Object keys can also be named exports. |
| `text`      | A string containing the file contents.                                       |
| `binary`    | A `Uint8Array` containing the bytes.                                         |
| `base64`    | A Base64 string without a URL prefix.                                        |
| `dataurl`   | An inline `data:` URL, ready to use as an image source.                      |
| `asset`     | A path to a separate emitted file.                                           |
| `copy`      | An import pointing to the copied file. The runtime loads it.                 |
| `empty`     | An empty module, useful for dropping a side-effect-only import in one build. |

For example, use `dataurl` for an icon you want in the JavaScript payload. Use `asset` for a cover image the browser should cache independently. For different representations of one file, see [Import Attributes](./import-attributes). A plugin can also return a `moduleType` from `load` or `transform`, for example `{ code: JSON.stringify(data), moduleType: 'json' }` for a parsed data file.

## Import a stylesheet

Use Vite or a CSS plugin to compile stylesheets and resolve their dependencies. For an already-built stylesheet, map `'.css'` to `'asset'`. A link element resolves its `href` relative to the page. If the page and chunk live in different directories, use the URL form below. Relative references inside the CSS must resolve from the emitted stylesheet.

## Resolve a URL in source

Enable [`experimental.resolveNewUrlToAsset`](/reference/InputOptions.experimental#resolvenewurltoasset) to emit the image in `new URL('./cover.png', import.meta.url)` and rewrite the URL relative to the importing chunk. A script referenced only this way is copied as an asset, including any TypeScript syntax.

## Compile a worker

Give a worker its own entry so Rolldown compiles its TypeScript and bundles its imports. Use a stable filename that matches the URL in the main entry.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: { main: 'src/start-worker.ts', worker: 'src/worker.ts' },
  output: { dir: 'dist', entryFileNames: '[name].js' },
});
```

```ts [src/start-worker.ts]
const worker = new Worker(new URL('./worker.js', import.meta.url), { type: 'module' });
worker.onmessage = ({ data }) => console.log(data);
worker.postMessage('Take a short note');
```

```ts [src/worker.ts]
import { countWords } from './words';

self.onmessage = ({ data }: MessageEvent<string>) => self.postMessage(countWords(data));
```

Use `src/words.ts` from [Getting Started](/guide/getting-started) and build with `npx rolldown -c`. In an HTML page served from `dist`, load `<script type="module" src="./main.js"></script>`. The browser fetches `worker.js` and prints `4` in the console. If a plugin needs a content-hashed worker URL, [emit the worker as a chunk](/apis/plugin-api/file-urls#emit-javascript-as-a-chunk) and reference its file ID.
