# Source Maps in Plugins {#source-code-transformations}

A plugin that moves source code should return a map for its own edit. Rolldown combines it with the maps from earlier transforms so a stack frame or breakpoint can lead back to the original file.

## Edit a chunk before hashing

Install `magic-string` for this example.

```js
import MagicString from 'magic-string';

export function chunkHeader() {
  return {
    name: 'notes-chunk-header',
    renderChunk(code) {
      const edited = new MagicString(code);
      edited.prepend('/* Notes */\n');
      const map = edited.generateMap({ hires: 'boundary' });
      return { code: edited.toString(), map };
    },
  };
}
```

Edit modules in `transform` and assembled chunks in `renderChunk`. Changing `chunk.code` in `generateBundle` happens after hashing and map generation. The filename and `.map` can then describe the old code.

If an edit in `generateBundle` moves code, compose a map for the edit with the existing map, for example with `@jridgewell/remapping`.
Write the composed map to the matching `.map` asset’s `source` in the bundle.
Updating `chunk.map` alone leaves that asset unchanged.

## Choose the map to return

- Return `null` from the hook when the plugin makes no change.
- Return `{ code, map: null }` when an edit preserves source positions and the previous mapping is still correct.
- Return `{ code, map: { mappings: '' } }` for generated code that has no meaningful source. Its output positions will be unmapped.
- Return a source map that records where the moved code came from.
  For a single source Rolldown can fill in the module ID and source text.
  Multi-source maps should carry their own `sources` and `sourcesContent`.

Enable [`output.sourcemap`](/reference/OutputOptions.sourcemap) to inspect the composed result. A Rolldown-specific transform can also use [native MagicString](/in-depth/native-magic-string).
