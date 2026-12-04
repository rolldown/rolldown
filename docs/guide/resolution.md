# Resolving Imports

For a shared name inside a package, start with the `imports` field in `package.json`. Use TypeScript paths for an existing TypeScript mapping, or a build alias when only one Rolldown configuration should substitute a module.

For dependencies you intend to leave in the output, use [external modules](/in-depth/external-modules).
The [resolve reference](/reference/InputOptions.resolve) lists extension, symlink, and package lookup options.

## Name an import inside a package

Add a private name starting with `#`. Targets beginning with `./` are relative to the `package.json` that declares the mapping.

```json [package.json]
{
  "imports": {
    "#notes/words": "./src/words.ts"
  }
}
```

```ts [src/main.ts]
import { countWords } from '#notes/words';

console.log(countWords('A short note'));
```

Build this entry with the [word counter from Getting Started](./getting-started).
It prints `3`.
Use a TypeScript [`moduleResolution`](https://www.typescriptlang.org/tsconfig/moduleResolution.html) mode that reads package imports, such as `'bundler'`, `'node16'`, or `'nodenext'`.
If an unbundled import reaches Node, its target must be a file you ship in a format that runtime can load.
See Node’s [package imports documentation](https://nodejs.org/api/packages.html#subpath-imports).

## <span id="use-a-path-from-tsconfig">Use an existing TypeScript path mapping</span> {#use-an-existing-typescript-path-mapping}

TypeScript leaves the original specifier in emitted JavaScript.
Any runtime that receives it must understand the mapping.

```json [tsconfig.json]
{
  "compilerOptions": {
    "paths": {
      "@notes/*": ["./src/*"]
    }
  },
  "include": ["src"]
}
```

```ts [src/main.ts]
import { countWords } from '@notes/words';

console.log(countWords('A note with an alias'));
```

Rolldown discovers the applicable `tsconfig.json` for each module by default. In a project with references, the first referenced config that includes the file takes precedence. Set [`tsconfig`](/reference/InputOptions.tsconfig) to a path such as `'./tsconfig.build.json'` to select a config, or to `false` to disable discovery.

## Substitute a module for one build

Resolve an alias to an absolute path so the replacement works from nested directories.

```ts [rolldown.config.ts]
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'rolldown';

const path = './src/browser-storage.ts';
const storage = fileURLToPath(new URL(path, import.meta.url));

export default defineConfig({
  input: 'src/main.ts',
  resolve: {
    alias: {
      'notes-storage': storage,
    },
  },
});
```

An `import { save } from 'notes-storage'` now reads `save` from `src/browser-storage.ts`.

## Select a package export

If the wrong package entry loads, check its `package.json` `exports` map. Rolldown uses the first key that matches the platform, the import kind, or an enabled condition.

For example, [`resolve: { conditionNames: ['module', 'development'] }`](/reference/InputOptions.resolve#conditionnames) enables a development entry and keeps the usual `module` condition for browser and Node builds.

## An import stopped resolving

Check the target [platform](./configuration#choose-a-platform) and the package’s conditions.
Make sure the importer belongs to the expected [`tsconfig.json`](#use-an-existing-typescript-path-mapping).
An [`external`](/reference/InputOptions.external) rule can match the raw specifier before the resolver runs.

If a config file lives in a symlinked directory, Node.js normally resolves its dependencies from the directory’s real path.
Move the config into the project or use `NODE_OPTIONS=--preserve-symlinks` to keep the symlink path.
With pnpm’s isolated layout, moving the config avoids breaking dependencies that rely on pnpm’s symlinks.
