# Introduction

<span id="why-rolldown"></span>

Rolldown is a JavaScript and TypeScript bundler written in Rust. It runs build work in parallel and supports Rollup’s plugin API. Vite uses it for production builds.

Rolldown follows the imports in your code and combines the modules it finds into a small number of output files.
Code that your app loads only through `import()` goes into a separate file, so users who never trigger that import don’t download it.
In a notes app, everyone needs the list of notes. Only someone editing a note needs the Markdown parser.

```ts
export async function editNote(text: string) {
  const { openEditor } = await import('./editor');
  return openEditor(text);
}
```

Opening the list downloads the entry. The first call to `editNote` loads the editor and the dependencies used only by it. See [Why Bundle JavaScript?](/in-depth/why-bundlers) for how splitting affects requests and caching.

[Build your first bundle](./getting-started) or try the [Rolldown REPL](https://repl.rolldown.rs/). For a web app with a dev server and hot updates, use [Vite](https://vite.dev/guide/). For library builds with TypeScript declaration generation, see [tsdown](https://tsdown.dev/).

## Credits

Rolldown wouldn't exist without all the lessons we learned from other bundlers like [esbuild](https://esbuild.github.io/), [Rollup](https://rollupjs.org/), [webpack](https://webpack.js.org/), and [Parcel](https://parceljs.org/). We have the utmost respect and appreciation towards the authors and maintainers of these important projects.
