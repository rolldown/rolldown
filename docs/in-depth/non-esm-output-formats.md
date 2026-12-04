# <span id="output-formats">Non-ESM Output Formats</span> {#non-esm-output-formats}

Use ES modules when the consumer can load `import` and `export`. Choose CommonJS for a Node `require()` entry, IIFE for a classic browser script, or UMD for a library that also needs CommonJS or AMD consumers.

## Expose a browser global

Turn the [word counter](/guide/getting-started) into a script that a page can load without a module loader.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/words.ts',
  output: {
    file: 'dist/words.js',
    format: 'iife',
    name: 'NoteWords',
  },
});
```

```html
<script src="./dist/words.js"></script>
<script>
  console.log(NoteWords.countWords('A short note'));
</script>
```

[`output.name`](/reference/OutputOptions.name) gives the entry’s exports a global name. For IIFE or UMD output with external dependencies, [`output.globals`](/reference/OutputOptions.globals) maps package names to the globals supplied by the page. Load those dependencies first. IIFE and UMD builds require a single input and inline bundled dynamic imports. Use separate configurations for independent classic scripts.

## Top-level await {#top-level-await}

A bundled module that uses top-level `await` requires ES module output. If you need a CommonJS entry, move the async work into a function the caller can await. [Top-Level Await](./tla-in-rolldown)

## `import.meta` {#import-meta}

Non-ESM output needs runtime equivalents for `import.meta`.

<span id="well-known-import-meta-properties"></span>

CommonJS output supplies equivalents for `import.meta.url`, `import.meta.dirname`, and `import.meta.filename`. In other non-ESM formats those properties have no built-in equivalent. Other uses of `import.meta` can become an empty object with a warning.

For an IIFE loaded through a classic browser script tag, capture `document.currentScript.src` while the script runs.
Replace `import.meta.url` with the captured URL in the bundle.

```ts [rolldown.config.ts]
export default {
  input: 'src/main.ts',
  transform: {
    define: { 'import.meta.url': 'scriptUrl' },
  },
  output: {
    file: 'dist/main.js',
    format: 'iife',
    intro: 'const scriptUrl = document.currentScript.src;',
  },
};
```

For assets emitted by a plugin, customize [`resolveFileUrl`](/apis/plugin-api/file-urls).

## Import attributes

A static external import converted to `require()` or a global cannot carry attributes. Rolldown warns when it drops them, except for `type: 'json'`, which `require()` can load directly. A dynamic external import with options stays an `import()` so it can pass those options through.
