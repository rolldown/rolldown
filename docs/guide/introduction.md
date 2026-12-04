# Why Rolldown?

Rolldown bundles JavaScript and TypeScript for browsers and Node.js. Give it an entry file and it follows the imports, removes unused code, and writes the files your app or library needs.

In a notes app, everyone needs the list of notes. Only someone editing a note needs the Markdown parser. A dynamic import lets you express that in the app itself.

```ts
export async function editNote(text: string) {
  const { openEditor } = await import('./editor');
  return openEditor(text);
}
```

Opening the list downloads the entry. The first call to `editNote` loads the editor and the dependencies used only by it. See [Why Bundle JavaScript?](/in-depth/why-bundlers) for how splitting affects requests and caching.

[Build your first bundle](./getting-started) or try the [Rolldown REPL](https://repl.rolldown.rs/). For a web app with a dev server and hot updates, use [Vite](https://vite.dev/guide/). For library builds with TypeScript declaration generation, see [tsdown](https://tsdown.dev/).
