# Source Code Transformations

If a plugin transforms source code, it should generate a sourcemap automatically, unless there's a specific `sourceMap: false` option. For a map with one source, Rolldown only needs the `mappings` property: that source is the module itself, so Rolldown names it with the module id and fills a missing or empty `sourcesContent` with the code the hook received. [magic-string](https://github.com/Rich-Harris/magic-string) provides a simple way to generate such a map for elementary transformations like adding or removing code snippets.

A map with more than one source keeps its own `sources` and `sourcesContent`, including `''` and `null` entries. Rolldown fills missing, `null`, or empty content only for sources that name the module. A source names the module if it is the module id, or an absolute path that equals the id when both are normalized. A relative path names the module if it resolves to the normalized id from the module's directory and `sourceRoot`.

If it doesn't make sense to generate a sourcemap, return an empty sourcemap:

```js
return {
  code: transformedCode,
  map: { mappings: '' },
};
```

No output mapping then reaches the module's earlier code, so the output sourcemap leaves that code out of `sources`, `sourcesContent` and `names`.

If the transformation does not move code, you can preserve existing sourcemaps by returning `null`:

```js
return {
  code: transformedCode,
  map: null,
};
```

## Changing the AST

To change the AST and turn it back into code, use a printer such as [`esrap`](https://npmx.dev/package/esrap). Rolldown doesn't include one.

For example, this plugin removes `debugger` statements from `.ts` and `.tsx` files:

```js
import { print } from 'esrap';
import tsx from 'esrap/languages/tsx';
import { walk } from 'oxc-walker';
import { parseSync } from 'rolldown/utils';

export default function removeDebugger() {
  return {
    name: 'remove-debugger',
    transform: {
      filter: { id: /\.tsx?$/, code: 'debugger' },
      handler(code, id) {
        // Unlike `this.parse`, `parseSync` also returns the comments.
        const { program, comments, errors } = parseSync(id, code);
        // Leave the code as is, so that Rolldown reports the syntax errors.
        if (errors.length > 0) return;

        // The AST only has offsets. esrap needs lines and columns for the comments and the sourcemap.
        const lines = code.split('\n');
        const positions = lines.flatMap((text, i) =>
          Array.from({ length: text.length + 1 }, (_, column) => ({ line: i + 1, column })),
        );

        walk(program, {
          enter(node) {
            const loc = { start: positions[node.start], end: positions[node.end] };
            Object.assign(node, { loc });
            if (node.type === 'DebuggerStatement') {
              this.replace({ ...node, type: 'EmptyStatement' });
            }
          },
        });

        const commentsWithLoc = comments.map((comment) => ({
          ...comment,
          loc: { start: positions[comment.start], end: positions[comment.end] },
        }));
        return print(program, tsx({ comments: commentsWithLoc }));
      },
    },
  };
}
```

`esrap` doesn't print a `#!` line, so this example removes it.

## Transforming a Chunk

To transform a chunk, you can use [`renderChunk`](/reference/Interface.Plugin#renderchunk). If you return the sourcemap for the transform you applied, Rolldown composes that map with the previous transforms and rebuilds `x_google_ignoreList` field based on the options:

```js
import MagicString from 'magic-string';

export default function myPlugin() {
  return {
    name: 'example',
    renderChunk(code) {
      const s = new MagicString(code);
      s.prepend('/* banner */\n');
      return { code: s.toString(), map: s.generateMap({ hires: 'boundary' }) };
    },
  };
}
```

If the transform changes how the chunk will run, return `sourceType` with the transformed code. For example, a plugin that converts ES modules to SystemJS can return `{ code, map, sourceType: 'script' }`. The supported values are `'script'`, `'module'`, and `'commonjs'`. Each returned `sourceType` takes effect for later hooks on that chunk, and the minifier uses the final value. A hook that omits it keeps the current value. Read the effective source type from the hook's `chunk` argument.

We discourage transforming in [`generateBundle`](/reference/Interface.Plugin#generatebundle). It runs after hashing, so the emitted filename keeps the hash of the untransformed code. It also runs after the `.map` asset is built, so editing `chunk.map` does not change that file. That said, if you have to transform there, compose the maps and write the asset yourself:

```js
import remapping from '@jridgewell/remapping';
import MagicString from 'magic-string';

export default function myPlugin() {
  return {
    name: 'example',
    generateBundle(options, bundle) {
      for (const chunk of Object.values(bundle)) {
        if (chunk.type !== 'chunk') continue;

        const s = new MagicString(chunk.code);
        // ...your transform...
        if (!s.hasChanged()) continue;

        // A low-resolution map can compose down to nothing, so keep the mappings at the boundaries.
        const step = s.generateMap({ source: chunk.fileName, hires: 'boundary' });
        chunk.code = s.toString();

        if (chunk.map) {
          // compose the sourcemap
          chunk.map = remapping([step, chunk.map], () => null);

          // The emitted file comes from this asset, not from `chunk.map`.
          const asset = bundle[`${chunk.fileName}.map`];
          if (asset) asset.source = chunk.map.toString();
        }
      }
    },
  };
}
```
