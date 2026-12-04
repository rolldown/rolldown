# Native MagicString

Rolldown passes a native MagicString to `transform` as `meta.magicString`. Return the edited object as `code` to keep source mappings.

The native implementation uses Rust for faster string operations and more efficient memory use on large codebases.

## Add an export to a generated module

If a generator marks its modules with a leading `/* generated */` comment, replace the marker with a named export.
The rest of the module keeps its original source positions in the map.

```js
export function generatedHeader() {
  const marker = '/* generated */';
  const header = "export const generatedBy = 'notes';";
  return {
    name: 'notes-generated-header',
    transform: {
      filter: { code: marker },
      handler(code, id, meta) {
        if (!code.startsWith(marker)) return;
        const edits = meta.magicString;
        if (!edits) return;
        edits.overwrite(0, marker.length, header);
        return { code: edits };
      },
    },
  };
}
```

Use the object supplied for this hook invocation. Returning `edits.toString()` would discard the edit history. Turn on [`output.sourcemap`](/reference/OutputOptions.sourcemap) to emit maps in the final bundle.

With output source maps enabled, return the edited object without `map` so Rolldown can generate the map in the background.
Calling `edits.generateMap()` yourself blocks until the map is ready.

## Support other plugin hosts

The API is experimental. If the edit is required in hosts that omit `meta.magicString`, use the JavaScript `magic-string` package as a fallback and return both its generated code and map. Check the [supported native methods](/reference/Interface.RolldownMagicString) before porting an existing transform. For chunk transforms, see [Source Maps in Plugins](/apis/plugin-api/transformations).
