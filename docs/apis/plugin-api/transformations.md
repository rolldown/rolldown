# Source Maps in Plugins {#source-code-transformations}

A plugin that moves source code should return a map for its own edit. Rolldown combines it with the maps from earlier transforms so a stack frame or breakpoint can lead back to the original file.

## Edit a chunk before hashing

Install `magic-string` for this example. This plugin adds a header after modules have been bundled, keeping source positions mapped through the added line.

```js
import MagicString from 'magic-string';

export function chunkHeader() {
  return {
    name: 'notes-chunk-header',
    renderChunk(code) {
      const edited = new MagicString(code);
      edited.prepend('/* Notes */\n');
      return { code: edited.toString(), map: edited.generateMap({ hires: 'boundary' }) };
    },
  };
}
```

Use `transform` for edits to individual modules and `renderChunk` for edits to assembled chunks. A `generateBundle` edit runs after hashing and after the map asset was created. Changing `chunk.code` there can leave both the filename hash and `.map` file stale.

## Choose the map to return

- Return `null` from the hook when the plugin makes no change.
- Return `{ code, map: null }` when an edit preserves source positions and the previous mapping is still correct.
- Return `{ code, map: { mappings: '' } }` for generated code that has no meaningful source. Its output positions will be unmapped.
- Return a real map for edits that move existing code. For a single source Rolldown can fill in the module ID and source text. Multi-source maps should carry their own `sources` and `sourcesContent`.

Enable [`output.sourcemap`](/reference/OutputOptions.sourcemap) to inspect the composed result. A Rolldown-specific transform can also use [native MagicString](/in-depth/native-magic-string).
