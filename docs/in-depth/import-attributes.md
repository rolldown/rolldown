# Import Attributes

With [`experimental.importAttributes`](/reference/InputOptions.experimental#importattributes) enabled, you can import the same file as parsed JSON and as text.

::: warning Experimental
Enabling this option adds attributes to the IDs of modules imported with them.
Plugins that use IDs as file paths may need to [read the raw ID](/guide/import-attributes-in-plugins#module-ids).
:::

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.js',
  experimental: { importAttributes: true },
});
```

```js [src/main.js]
import settings from './settings.json' with { type: 'json' };
import source from './settings.json' with { type: 'text' };

console.log(settings.title, source);
```

## What reaches the runtime? {#what-reaches-the-runtime}

With `{"title":"Draft"}` in `settings.json`, the bundle prints `Draft` and the text `{"title":"Draft"}`.
Rolldown includes both values in the bundle.

An external ES import keeps its attributes for the runtime, even when [`experimental.importAttributes`](/reference/InputOptions.experimental#importattributes) is off.
A dynamic external import can also pass an options variable through.
See [import attributes in non-ESM output](./non-esm-output-formats#import-attributes) for CommonJS and classic scripts.

## Supported types and syntax

For bundled imports, `type: 'json'` parses JSON, `'text'` exports a string, and `'bytes'` exports a `Uint8Array`.
These types take precedence over [`moduleTypes`](./module-types).
Static imports and re-exports can carry attributes.
Write the options inline in a dynamic import, as in `import('./settings.json', { with: { type: 'text' } })`, so Rolldown can read them at build time.
The older `assert` spelling is deprecated.

## Development and production builds

In Vite 8.4, set `build.rolldownOptions.experimental.importAttributes: true` for production builds.
The Vite 8.4 dev server sends both imports in the example to the same `?import` URL, so `source` is the parsed JSON object.
Standalone Rolldown distinguishes the two imports in development mode when `experimental.importAttributes` is enabled.

## Import attributes in plugins {#writing-a-plugin-that-reads-attributes}

### Module IDs

Use the [full module ID](/guide/import-attributes-in-plugins#module-ids) to distinguish variants of the same file.

### Match the extension

Filters on `load` and `transform` see the full ID, including the attribute suffix.
See [how to write a filter that allows the suffix](/guide/import-attributes-in-plugins#match-the-extension).

### Forward and load a variant

<span id="forward-a-resolution"></span>
<span id="load-a-resolved-variant"></span>

See [Forward and load a variant](/guide/import-attributes-in-plugins#forward-and-load-a-variant) to call `this.resolve` and `this.load` with attributes.

<span id="using-a-rollup-plugin"></span>
<span id="port-a-plugin-from-rollup"></span>

### Compatibility with Rollup 5

Rolldown and the Rollup 5 prerelease use the same composite ID format.
Check the [API differences](/guide/import-attributes-in-plugins#compatibility-with-rollup-5) when using a plugin across both bundlers.
