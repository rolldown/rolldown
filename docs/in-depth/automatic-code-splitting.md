# How Rolldown Splits Code

Rolldown groups modules by the entries that need them.
Use [chunk groups](/guide/code-splitting#put-a-dependency-in-its-own-chunk) to choose which modules belong in a file.

## What loads with an entry? {#entry-chunks}

Rolldown follows static imports and bundled `require()` calls to find the modules an entry needs. A bundled `import()` can create another entry whose code the runtime loads when that call runs. If the parent already loaded a dependency, the dynamic entry can reuse it.

## Name the output files

For normal split output, [`output.entryFileNames`](/reference/OutputOptions.entryFileNames) names the entries from [`input`](/reference/InputOptions.input).
[`output.chunkFileNames`](/reference/OutputOptions.chunkFileNames) names shared chunks, dynamic entries, and plugin-emitted chunks without an explicit filename.
With [`output.preserveModules`](/reference/OutputOptions.preserveModules), the emitted modules use `entryFileNames`.

## Why more than one shared chunk? {#common-chunks}

Consider the helpers used by three entries in a notes app.

| Helper             | Entries that need it  |
| ------------------ | --------------------- |
| Format a title     | List, editor, preview |
| Read the selection | Editor, preview       |
| Sort the notes     | List                  |

Putting the title formatter and selection helper in one chunk would make the list load the selection helper and run its top-level code, including any event listener registration.

Automatic splitting keeps one copy of each module, even when putting a copy in each entry would reduce requests or preserve initialization order.
The editor and preview see the same counter if the selection helper maintains state.
[Inlining](./inline-common-chunks) can save a request by copying code.

## Preserve initialization order {#respecting-execution-order-doesn-t-take-precedence}

Suppose the editor imports its settings before registering keyboard shortcuts. A preview entry also uses the shortcuts. In a package with `"type": "module"`, create these four files.

```js [src/edit.js]
import './settings.js';
import './shortcuts.js';

console.log('Editor ready');
```

```js [src/preview.js]
import './shortcuts.js';

console.log('Preview ready');
```

```js [src/settings.js]
console.log('Settings loaded');
```

```js [src/shortcuts.js]
console.log('Shortcuts registered');
```

Run the source entry, then build both entries and run the bundled editor.

```sh
node src/edit.js
npx rolldown src/edit.js src/preview.js --dir dist
node dist/edit.js
```

| Output | Source entry         | Bundled entry        |
| ------ | -------------------- | -------------------- |
| First  | Settings loaded      | Shortcuts registered |
| Second | Shortcuts registered | Settings loaded      |
| Third  | Editor ready         | Editor ready         |

Rolldown puts the shortcuts in a shared chunk. The settings stay in the editor chunk. The ES module loader evaluates the shared dependency before the body of either entry runs.

```dot
digraph {
  bgcolor="transparent";
  rankdir=TB;
  node [shape=box, style=rounded, color="${#3c3c43|#dfdfd6}", fontcolor="${#3c3c43|#dfdfd6}"];
  edge [color="${#3c3c43|#dfdfd6}", fontcolor="${#3c3c43|#dfdfd6}"];
  edit [label="Editor chunk\nsettings.js + edit.js"];
  preview [label="Preview chunk\npreview.js"];
  shortcuts [label="Shared chunk\nshortcuts.js"];
  edit -> shortcuts [label="imports"];
  preview -> shortcuts [label="imports"];
}
```

Rolldown could keep the source order by moving `settings.js` into a shared chunk of its own. Doing that wherever the order changes would split the output into many small chunks, so Rolldown doesn't.

If the shortcuts read settings during registration, that order matters. Rebuild with [`output.strictExecutionOrder`](/reference/OutputOptions.strictExecutionOrder) and run the same entry again.

```sh
npx rolldown src/edit.js src/preview.js \
  --dir dist --strictExecutionOrder
node dist/edit.js
```

The editor now prints `Settings loaded` first. Rolldown wraps module initialization so it can run in source order across chunks. Those wrappers can increase output size.

For the same execution order problem in esbuild and Rollup, see [evanw/esbuild#399](https://github.com/evanw/esbuild/issues/399) and [rollup/rollup#4539](https://github.com/rollup/rollup/issues/4539).

## Initialization across a dynamic import

An entry that awaits a dynamic import can hit the same order problem even if there is only one configured entry.

```js [main.mjs]
import './setup.mjs';
import './show-message.mjs';

await import('./lazy.mjs');
```

```js [setup.mjs]
globalThis.message = 'hello, world';
```

```js [show-message.mjs]
console.log(globalThis.message);
```

```js [lazy.mjs]
import './show-message.mjs';

console.log('lazy');
```

```sh
node main.mjs
npx rolldown main.mjs --dir dist --entryFileNames '[name].mjs'
node dist/main.mjs
npx rolldown main.mjs --dir strict \
  --entryFileNames '[name].mjs' --strictExecutionOrder
node strict/main.mjs
```

The source prints `hello, world` followed by `lazy`.
In the default build, `setup.mjs` becomes part of the entry chunk, and Node runs the shared `show-message` chunk before it, so the build prints `undefined` followed by `lazy`.
The strict build prints the source order.

With `strictExecutionOrder`, an entry file can contain just an import of another chunk and a call to the initializer. The entry’s code lives in that chunk.
