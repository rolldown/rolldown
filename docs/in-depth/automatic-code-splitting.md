# How Rolldown Splits Code

Rolldown groups modules by the entries that need them. For a first dynamic import, start with the [click-to-load editor](/guide/code-splitting).

## What loads with an entry? {#entry-chunks}

Rolldown follows static imports and bundled `require()` calls to find the modules an entry needs. A bundled `import()` can create another entry whose code the runtime loads when that call runs. If the parent already loaded a dependency, the dynamic entry can reuse it.

For normal split output, [`output.entryFileNames`](/reference/OutputOptions.entryFileNames) names the entries from [`input`](/reference/InputOptions.input). [`output.chunkFileNames`](/reference/OutputOptions.chunkFileNames) names shared chunks, dynamic entries, and plugin-emitted chunks without an explicit filename. With [`output.preserveModules`](/reference/OutputOptions.preserveModules), the emitted modules use `entryFileNames`. [Filename patterns](/reference/OutputOptions.chunkFileNames)

## Why more than one shared chunk? {#common-chunks}

Consider the helpers used by three entries in a notes app.

| Helper             | Entries that need it  |
| ------------------ | --------------------- |
| Format a title     | List, editor, preview |
| Read the selection | Editor, preview       |
| Sort the notes     | List                  |

All three entries can share the formatter. Only the editor and preview need the selection helper. Putting both helpers in one chunk would make the list load selection code and run any top-level event listeners it registers.

The editor and preview see the same counter if the selection helper maintains state. [Chunk groups](./manual-code-splitting) control where modules live. [Inlining](./inline-common-chunks) can save a request by copying code.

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

If the shortcuts read settings during registration, that order matters. Rebuild with [`output.strictExecutionOrder`](/reference/OutputOptions.strictExecutionOrder) and run the same entry again.

```sh
npx rolldown src/edit.js src/preview.js --dir dist --strictExecutionOrder
node dist/edit.js
```

The editor now prints `Settings loaded` first. Rolldown wraps module initialization so it can run in source order across chunks. Those wrappers can increase output size.
