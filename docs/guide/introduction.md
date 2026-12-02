# Why Rolldown?

Rolldown bundles JavaScript and TypeScript for browsers, Node.js, and libraries. Give it an entry file and it follows the imports, removes unused code, and writes the files your users will load.

Consider a notes app with a list of notes and a Markdown editor. Every reader needs the list. Only someone editing a note needs the parser. You can express that boundary in the app itself.

```ts
export async function editNote(text: string) {
  const { openEditor } = await import('./editor');
  return openEditor(text);
}
```

Rolldown puts the editor and the dependencies used only by the editor behind the dynamic import. A reader can open the list without downloading the parser. If another screen also opens the editor, both screens can use the same chunk.

For more about the tradeoffs between fewer requests and independent cache entries, see [Why Bundle JavaScript?](/in-depth/why-bundlers).

The same bundler can package the editor as a library. Choose which modules consumers can import, leave peer dependencies external, and publish ES modules or CommonJS. Rolldown includes TypeScript, JSX, package resolution, and minification. Plugins can extend how it loads modules or change what it emits.

[Build your first bundle](./getting-started), or try an example in the [Rolldown REPL](https://repl.rolldown.rs/). If you're building a web app with a development server and hot updates, [Vite](https://vite.dev/guide/) integrates Rolldown. For a library build with declaration generation, see [tsdown](https://tsdown.dev/).
