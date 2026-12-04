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

## Produce a single script

With one input, set [`output.codeSplitting: false`](/reference/OutputOptions.codeSplitting) to bundle the editor into the entry. Clicking **Edit note** still calls `import()` asynchronously, but the browser has already downloaded the editor’s code. External imports still load from the runtime. To control the contents of individual chunks, use [chunk groups](/in-depth/manual-code-splitting).

For what happens when several entries import the same module, see [how Rolldown shares chunks](/in-depth/automatic-code-splitting).
