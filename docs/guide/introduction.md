# Introduction

<span id="why-rolldown"></span>

Rolldown bundles JavaScript and TypeScript.
Its Rust implementation runs build work in parallel.
Its plugin API is compatible with Rollup’s.
Vite uses Rolldown for production builds.

```ts
export async function editNote(text: string) {
  const { openEditor } = await import('./editor');
  return openEditor(text);
}
```

Opening the list downloads the entry. The first call to `editNote` loads the editor and the dependencies used only by it. See [Why Bundle JavaScript?](/in-depth/why-bundlers) for how splitting affects requests and caching.

[Build your first bundle](./getting-started) or try the [Rolldown REPL](https://repl.rolldown.rs/). For a web app with a dev server and hot updates, use [Vite](https://vite.dev/guide/). For library builds with TypeScript declaration generation, see [tsdown](https://tsdown.dev/).
