# Native MagicString

A transform that edits a few positions in a module can use Rolldown’s native MagicString. Returning the edited object lets Rolldown carry the edits and their mappings into the next stage.

## Add an export to a generated module

Suppose a generator marks its modules with a leading `/* generated */` comment. Turn that marker into a named export so an importer can check where the data came from. The rest of the module keeps its original source positions in the map.

```js
export function generatedHeader() {
  const marker = '/* generated */';
  return {
    name: 'notes-generated-header',
    transform: {
      filter: { code: marker },
      handler(code, id, meta) {
        if (!code.startsWith(marker)) return;
        const edits = meta.magicString;
        if (!edits) return;
        edits.overwrite(0, marker.length, "export const generatedBy = 'notes';");
        return { code: edits };
      },
    },
  };
}
```

Use the object supplied for this hook invocation. Returning `edits.toString()` would discard the edit history. Turn on [`output.sourcemap`](/reference/OutputOptions.sourcemap) to emit maps in the final bundle.

## Support other plugin hosts

The API is experimental. If the edit is required in hosts that omit `meta.magicString`, use the JavaScript `magic-string` package as a fallback and return both its generated code and map. Check the [supported native methods](/reference/Interface.RolldownMagicString) before porting an existing transform. For chunk transforms, see [Source Maps in Plugins](/apis/plugin-api/transformations).
