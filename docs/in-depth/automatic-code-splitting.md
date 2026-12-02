# Code Splitting

Use `import()` when a feature can load after the rest of the app. A notes app can show a list immediately and load its editor when the user opens a note.

```ts [src/main.ts]
const edit = document.querySelector<HTMLButtonElement>('#edit');

edit?.addEventListener('click', async () => {
  const { openEditor } = await import('./editor');
  openEditor();
});
```

```ts [src/editor.ts]
export function openEditor() {
  const editor = document.createElement('textarea');
  document.body.append(editor);
  editor.focus();
}
```

Build the entry and put this page in `dist/index.html`.

```sh
npx rolldown src/main.ts --dir dist
```

```html [dist/index.html]
<button id="edit">Edit note</button>
<script type="module" src="./main.js"></script>
```

Serve `dist` over HTTP and open the page. In the browser’s Network panel, click **Edit note**. The browser requests the editor chunk, then the textarea appears.

## Share code between entries

If the list and editor both import a stateful module, they need the same instance. Rolldown can place that module in a **common chunk** imported by both. Modules used together by the same set of entries can share a chunk. Dependencies already available to the entry need no additional download when the editor opens.

When naming output files, `output.entryFileNames` applies to entries supplied through `input`. Use `output.chunkFileNames` for shared chunks, dynamic entries, and entries emitted by plugins without an explicit filename. With `output.preserveModules`, the emitted modules use `entryFileNames`. [File name options](/reference/OutputOptions.chunkFileNames)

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

## Produce a single script

With one input, set `output.codeSplitting: false` to bundle the editor into the entry. Clicking **Edit note** still calls `import()` asynchronously, but the browser has already downloaded the editor’s code. External imports still load from the runtime. To control the contents of individual chunks, use [chunk groups](./manual-code-splitting).
