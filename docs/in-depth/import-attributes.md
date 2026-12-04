# Import Attributes

Import attributes describe how to load a particular import. With [`experimental.importAttributes`](/reference/InputOptions.experimental#importattributes) enabled, you can read the same file as parsed data in one module and display its original text in another.

This option applies to standalone Rolldown builds. Vite and Rolldown’s development mode do not support it.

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

## What reaches the runtime?

With `{"title":"Draft"}` in `settings.json`, the bundle prints `Draft` and the text `{"title":"Draft"}`. Rolldown includes both values in the bundle. The runtime doesn’t have to load the JSON file.

For bundled imports, `type: 'json'` parses JSON, `'text'` exports a string, and `'bytes'` exports a `Uint8Array`. These types take precedence over [`moduleTypes`](./module-types). Static imports and re-exports can carry attributes. In a dynamic import, write the options inline, for example `import('./settings.json', { with: { type: 'text' } })`, so Rolldown can read them at build time. The older `assert` spelling is deprecated.

An external ES import keeps its attributes for the runtime, even when [`experimental.importAttributes`](/reference/InputOptions.experimental#importattributes) is off. A dynamic external import can also pass an options variable through. See [import attributes in non-ESM output](./non-esm-output-formats#import-attributes) for CommonJS and classic scripts.

## Writing a plugin that reads attributes

Enable [`experimental.importAttributes`](/reference/InputOptions.experimental#importattributes) to inspect attributes in hooks or change them during resolution. With the option off, hooks receive empty attributes and Rolldown ignores attributes returned by a resolver. A `load` hook can override the inferred type by returning `moduleType`.

### Module IDs

The two imports of `settings.json` share a file on disk. In `load` and `transform`, `rawId` is its resolved ID and `id` identifies the variant with its attributes.

| Plugin operation                                       | ID to use                                                     |
| ------------------------------------------------------ | ------------------------------------------------------------- |
| Read or watch the underlying file                      | `rawId` for a filesystem-backed module                        |
| Cache transformed code or call `this.getModuleInfo()`  | The full `id`                                                 |
| Identify the file that issued an import in `resolveId` | `options.importerRawId`                                       |
| Delegate resolution on behalf of that importer         | Pass the original `importer` so its attributes travel with it |

Key a plugin cache by full ID so the text and JSON variants cannot overwrite each other. In `resolveId`, create the key with [`stringifyModuleId(rawId, attributes)`](/reference/Function.stringifyModuleId). To recover the parts, use [`parseModuleId(id)`](/reference/Function.parseModuleId).

### Match the extension

A `load` or `transform` filter sees the whole ID, including a possible query suffix. Check particular attributes in the handler. For example, this plugin counts words in a note imported `with { view: 'count' }`.

```js
import { readFile } from 'node:fs/promises';

export function noteCount() {
  return {
    name: 'notes-word-count',
    load: {
      filter: { id: /\.md(?:\?.*)?$/ },
      async handler(id, { rawId, attributes }) {
        if (!rawId.endsWith('.md') || attributes.view !== 'count') return;
        this.addWatchFile(rawId);
        const text = await readFile(rawId, 'utf8');
        const count = text.trim().split(/\s+/u).filter(Boolean).length;
        return { code: `export default ${count}`, moduleType: 'js' };
      },
    },
  };
}
```

For `./icon.svg?raw` with attributes, `id.endsWith('?raw')` misses the extra parameter. Check the original query on `rawId` and inspect `attributes` for the variant.

### Forward a resolution

A resolver can change attributes unless the top-level [`external`](/reference/InputOptions.external) option matches the import first and skips resolution. To forward the original attributes, pass the hook options to `this.resolve`.

This plugin lets an entry import a neighboring note as `@starter`. Install the following resolver alongside `noteCount()` and set [`moduleTypes: { '.md': 'text' }`](/reference/InputOptions.moduleTypes) for plain Markdown imports.

```js [starter-note.mjs]
export function starterNote() {
  return {
    name: 'starter-note',
    resolveId(source, importer, options) {
      if (source !== '@starter' || !importer) return;
      return this.resolve('./welcome.md', importer, { ...options, skipSelf: true });
    },
  };
}
```

```js [src/main.js]
import text from '@starter';
import count from '@starter' with { view: 'count' };

console.log(text.trim(), count);
```

With `First note` in `src/welcome.md`, the bundle prints `First note 2`. The resolver forwards the import attributes along with the new specifier. Dropping them would make both imports select the plain text module.

### Load a resolved variant

When passing a `this.resolve` result to `this.load`, put the raw ID and attributes **inside `id`** to load the same variant.

```js
// Inside an async transform(code, id, { rawId }) hook.
if (!/[\\/]main\.js$/.test(rawId)) return;
const resolved = await this.resolve('@starter', id, { attributes: { view: 'count' } });
if (resolved && !resolved.external) {
  const info = await this.load({
    ...resolved,
    id: { rawId: resolved.id, attributes: resolved.attributes },
  });
  this.debug(`Loaded note variant: ${info.id}`);
}
```

### <span id="using-a-rollup-plugin">Port a plugin from Rollup</span> {#port-a-plugin-from-rollup}

Rolldown and Rollup 5 use the same composite ID format. Rolldown interprets the three built-in types above and leaves other attributes to plugins.

Use `parseModuleId` to inspect the IDs in `moduleParsed` or a chunk’s `moduleIds`. Pass the full ID to `getModuleInfo`. The [`external`](/reference/InputOptions.external), [`output.globals`](/reference/OutputOptions.globals), and [`output.paths`](/reference/OutputOptions.paths) callbacks receive no separate attributes argument. A chunk passed to `emitFile` likewise has no attributes field.
