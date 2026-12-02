# Assets and Module Types

A module’s type determines what an import gives you. Import a JSON file to read its data, a text file to embed a string, or an image as an asset to ship it alongside the bundle.

## Import a file as text

Suppose the editor ships a starter note. Map the `.md` extension to the `text` module type.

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

For example, use `dataurl` for an icon you want in the JavaScript payload. Use `asset` for a cover image the browser should cache independently. For different representations of the same file, see [Import Attributes](./import-attributes).

## Import a stylesheet

Rolldown’s standalone bundler does not compile CSS. Use a CSS plugin or Vite for stylesheets with `@import` and `url()` dependencies. To ship a finished stylesheet as-is, map `'.css'` to `'asset'` and import its path. A stylesheet link resolves relative URLs against the **page** URL. If the page and bundle live in different directories, use the literal `new URL()` form below for a URL based on the importing chunk. Relative URLs inside the stylesheet must resolve from the emitted CSS file’s directory.

## Resolve a URL in source

With `experimental.resolveNewUrlToAsset: true`, Rolldown also emits the file in a literal `new URL('./cover.png', import.meta.url)` and updates the URL to include its output name. Files referenced this way are copied as assets. A `.ts` file referenced by URL still contains TypeScript. Use an [entry](/guide/core-concepts) to compile an independently loaded script.

A plugin can supply a module type from `load` or `transform`. For example, a parser for a custom data format can return `{ code: JSON.stringify(data), moduleType: 'json' }` and let Rolldown generate the exports.
