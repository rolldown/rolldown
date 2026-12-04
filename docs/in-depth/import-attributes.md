# Import Attributes

Import attributes describe how to load a particular import. With `experimental.importAttributes` enabled, you can read the same file as parsed data in one module and display its original text in another.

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

`type: 'json'` parses JSON, `'text'` exports a string, and `'bytes'` exports a `Uint8Array`. These built-in types take precedence over [`moduleTypes`](./module-types). A `load` hook can override the inferred type by returning `moduleType`. Other attributes are available for plugins to interpret. Static imports, re-exports, and dynamic imports with an inline `{ with: { ... } }` object can carry attributes. Rolldown cannot extract a dynamic options object supplied in a variable.

## Module IDs

The two imports above share a file on disk but produce different modules. In `load` and `transform`, `rawId` is the resolved ID before Rolldown adds the attributes. The full `id` identifies the variant.

| Plugin operation                                       | ID to use                                                     |
| ------------------------------------------------------ | ------------------------------------------------------------- |
| Read or watch the underlying file                      | `rawId` for a filesystem-backed module                        |
| Cache transformed code or call `this.getModuleInfo()`  | The full `id`                                                 |
| Identify the file that issued an import in `resolveId` | `options.importerRawId`                                       |
| Delegate resolution on behalf of that importer         | Pass the original `importer` so its attributes travel with it |

A cache keyed by the filename alone can return parsed JSON to the importer that asked for text. If your plugin creates a cache entry during `resolveId`, use [`stringifyModuleId(rawId, attributes)`](/reference/Function.stringifyModuleId) with the attributes your resolver returns. A later `load(id)` can look up that exact key. Hooks that receive only the full ID can recover its parts with [`parseModuleId(id)`](/reference/Function.parseModuleId).

## Match the extension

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

A raw ID can already contain a query added by another plugin. For example, adding an attribute to `./icon.svg?raw` puts another parameter after `raw` in the full ID. A check like `id.endsWith('?raw')` would miss it. Match the query in `rawId` and read the import attributes from `attributes`.

## Forward a resolution

Suppose a plugin lets readers import the note next to their entry as `@starter`. Install the following resolver alongside `noteCount()` and set `moduleTypes: { '.md': 'text' }` for plain Markdown imports.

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

A plugin inspecting a module can call `this.resolve` and then `this.load`. The resolution result stores the raw ID and attributes in separate fields. Pass both **inside `id`** when loading, or Rolldown will inspect the unqualified module.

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

## What reaches the runtime?

With the option off, hooks receive empty attributes and Rolldown ignores attributes returned by a resolver. An external ES import still keeps the attributes written in source. With the option on, a resolver can change them. An import matched by the top-level `external` option before resolution bypasses that resolver. See [Output Formats](./non-esm-output-formats#import-attributes) for CommonJS and classic scripts.

A dynamic external import whose options come from a variable keeps that expression at runtime. For a bundled import, write the `with` object directly in the call so Rolldown can read its values. The older `assert` spelling is deprecated.

## Using a Rollup plugin

Rolldown and Rollup 5 use the same composite ID format. Rolldown gives `type: 'json'`, `'text'`, and `'bytes'` built-in meanings; other attributes are available to plugins. External static ES imports use `with`.

Use `parseModuleId` to inspect the IDs in `moduleParsed` or a chunk’s `moduleIds`. Pass the full ID to `getModuleInfo`. The `external`, `output.globals`, and `output.paths` callbacks receive no separate attributes argument. A chunk passed to `emitFile` likewise has no attributes field.

Hook filters can match the full ID. Check individual attribute values in the handler. The option currently applies to Rolldown builds; Vite and Rolldown’s development mode do not support it.
