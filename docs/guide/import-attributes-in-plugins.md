# Import Attributes in Plugins

To let an app import the word count of a Markdown file, add this plugin and turn on [`experimental.importAttributes`](/reference/InputOptions.experimental#importattributes).

```js [note-count.mjs]
import { readFile } from 'node:fs/promises';

export function noteCount() {
  return {
    name: 'notes-word-count',
    load: {
      filter: { id: /\.md(?:\?.*)?$/ },
      async handler(id, { rawId, attributes }) {
        if (!rawId.endsWith('.md')) return;
        if (attributes.view !== 'count') return;
        this.addWatchFile(rawId);
        const text = await readFile(rawId, 'utf8');
        const count = text.trim().split(/\s+/u).filter(Boolean).length;
        return { code: `export default ${count}`, moduleType: 'js' };
      },
    },
  };
}
```

```js [src/main.js]
import count from './welcome.md' with { view: 'count' };

console.log(count);
```

With `First note` in `src/welcome.md`, the bundle prints `2`.
A `moduleType` returned by `load` takes precedence over the built-in `type` attribute.
With the option off, hooks receive empty attributes for bundled imports and Rolldown ignores attributes returned by a resolver.

## Module IDs

For a file on disk, use `rawId` in `load` and `transform` to read or watch it.
Key caches and look up modules with the full `id` so imports of the same file with different attributes get separate results.
In `resolveId`, use `options.importerRawId` for the importing file and [`stringifyModuleId(rawId, attributes)`](/reference/Function.stringifyModuleId) to build a cache key for the resolved variant.

Rolldown appends the encoded attributes as an `attributes` query parameter.
Choose another name for plugin queries because Rolldown can interpret a value in that format as import attributes.
Use [`parseModuleId(id)`](/reference/Function.parseModuleId) from `rolldown/utils` to recover `rawId` and `attributes` from IDs in `moduleParsed` (including `importedIds`), `log.id`, chunk group `test` callbacks, and output chunk fields such as `facadeModuleId` and `moduleIds`.

## Match the extension

The Markdown filter allows a query suffix so it matches IDs with attributes.
For a specifier such as `./icon.svg?raw`, check the original query on `rawId` because attributes can add another parameter to `id`.

To select JSON modules in a `transform` hook, use `filter: { moduleType: ['json'] }`.
When the attribute selects the module type, `type: 'bytes'` produces a `binary` module and skips `transform`.

## Forward and load a variant

Add this resolver to the same build and set [`moduleTypes: { '.md': 'text' }`](/reference/InputOptions.moduleTypes) for Markdown imports that have no custom loader.

```js [starter-note.mjs]
export function starterNote() {
  return {
    name: 'starter-note',
    resolveId(source, importer, options) {
      if (source !== '@starter' || !importer) return;
      return this.resolve('./welcome.md', importer, {
        ...options,
        skipSelf: true,
      });
    },
  };
}
```

Change the entry to import text from `'@starter'` and a count from `'@starter' with { view: 'count' }`.
The resolver passes on the attributes so the plain import returns Markdown and the second returns a number.

To load a variant returned by `this.resolve`, pass its raw ID and attributes together as the `id` of `this.load`.
Add `loadStarterVariant` alongside `starterNote` and `noteCount`.
A transform that waits for its own module to load can stall the build.

```js [load-starter-variant.mjs]
export const loadStarterVariant = {
  name: 'load-starter-variant',
  async transform(_code, id, { rawId }) {
    if (!/[\\/]src[\\/]main\.js$/.test(rawId)) return;

    const resolved = await this.resolve('@starter', id, {
      attributes: { view: 'count' },
    });
    if (resolved && !resolved.external) {
      await this.load({
        ...resolved,
        id: { rawId: resolved.id, attributes: resolved.attributes },
      });
    }
  },
};
```

## Add an attribute to an external import

To load an external JSON file in Node.js, add the required `type` attribute in a resolver.

```js
const externalSettings = {
  name: 'external-settings',
  resolveId(source, _importer, { attributes }) {
    if (source === './settings.json') {
      return {
        id: source,
        external: true,
        attributes: { ...attributes, type: 'json' },
      };
    }
  },
};
```

Keep the file next to the output that imports it.
Let the hook mark it as external because the top-level [`external`](/reference/InputOptions.external) option can match before `resolveId` runs.

## Compatibility with Rollup 5

The Rollup 5 prerelease uses the same composite ID format as Rolldown.
Rolldown gives `json`, `text`, and `bytes` built-in meanings.
In Rollup 5 a plugin must handle the file type.
Rollup 5 can omit external import attributes with `output.externalImportAttributes` or emit the old `assert` syntax with `output.importAttributesKey`.
Rolldown emits `with` in ES output.

For plugins that use Rollup’s deprecated `this.resolve` option `importerAttributes`, pass the importer as `{ rawId, attributes }` in the second argument.
The `attributes` in the third argument still describe the import being resolved.

| Rollup 5 API                                                                          | Using Rolldown                                                                      |
| ------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| `rawId` and `attributes` in `ModuleInfo` and `RenderedModule`                         | Parse the module ID.                                                                |
| `facadeModuleRawId` and `facadeModuleAttributes`                                      | Parse `facadeModuleId`.                                                             |
| Attributes passed to `external`, `output.globals`, and `output.paths` callbacks       | These callbacks receive the raw ID.                                                 |
| `AMBIGUOUS_GLOBAL_NAME` when variants share an object-form `output.globals` name      | Rolldown does not issue that warning.                                               |
| Object IDs in `this.getModuleInfo` and attributes on chunks passed to `this.emitFile` | Pass the full ID to `getModuleInfo`. The emitted chunk API has no attributes field. |
| `moduleRawId` and `moduleAttributes` in `resolveFileUrl`                              | Parse `moduleId`.                                                                   |
