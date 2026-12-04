# Building a Library

A library build has a contract with its consumers. Choose the entry points they can import, which dependencies they must install, and which module formats they can load.

## Publish ES modules and CommonJS

Suppose a package exposes the word counter from the quickstart. Give both outputs an explicit extension so Node can identify their formats regardless of the consuming project’s settings.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/words.ts',
  platform: 'neutral',
  output: [
    { file: 'dist/words.mjs', format: 'esm' },
    { file: 'dist/words.cjs', format: 'cjs' },
  ],
});
```

Point the package’s `exports` field at the two files.

```json [package.json]
{
  "name": "note-words",
  "files": ["dist"],
  "exports": {
    ".": {
      "import": "./dist/words.mjs",
      "require": "./dist/words.cjs"
    }
  }
}
```

Both `import { countWords } from 'note-words'` and `require('note-words').countWords` now reach the same source function. Generate TypeScript declarations separately if the package ships types.

## Add a public subpath

To also expose `note-words/reading`, name both entries and write to a directory. This example publishes ES modules only.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: { index: 'src/words.ts', reading: 'src/reading-time.ts' },
  output: { dir: 'dist', entryFileNames: '[name].mjs', chunkFileNames: '[name]-[hash].mjs' },
});
```

```json [package.json]
{
  "exports": {
    ".": "./dist/index.mjs",
    "./reading": "./dist/reading.mjs"
  }
}
```

Declare each public module as an entry to preserve its exports. `output.preserveModules` can retain the layout of included source modules, but tree shaking still removes unused exports from internal modules.

## Preserve registration and styles

List any distributed files that need to run when imported in the package’s `sideEffects` field. A barrel can forward a component without running its own initialization. See [which entry runs the barrel](/in-depth/dead-code-elimination#re-exports-and-code-splitting) before marking a package as side-effect-free.

## Keep a peer dependency external

If the package exposes a React component, declare `react` as a peer dependency and tell Rolldown to keep React imports in the output.

```ts
export default {
  input: 'src/WordCount.tsx',
  external: /^react(?:\/|$)/,
  output: { file: 'dist/WordCount.mjs' },
};
```

The pattern includes `react/jsx-runtime`, which the JSX transform can import. The app provides one copy of React for itself and the component. See [External Modules](/in-depth/external-modules) for how specifiers are matched.
