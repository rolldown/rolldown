# Resolving Imports

Use a TypeScript path alias to share an import name across directories, or a build alias to substitute a different implementation.

## Use a path from tsconfig

Map `@notes/*` to the source directory.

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

Rolldown discovers the applicable `tsconfig.json` for each module by default. In a project with references, the first referenced config that includes the file takes precedence. To select a config explicitly, set `tsconfig: './tsconfig.build.json'`. Use `tsconfig: false` to disable discovery.

## Substitute a module for one build

A browser build can replace an implementation without changing the imports in your app. Resolve an alias to an absolute path so the replacement works from nested directories.

```ts [rolldown.config.ts]
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  resolve: {
    alias: {
      'notes-storage': fileURLToPath(new URL('./src/browser-storage.ts', import.meta.url)),
    },
  },
});
```

An `import { save } from 'notes-storage'` now reads `save` from `src/browser-storage.ts`.

## Select a package export

If the wrong package entry loads, check its `package.json` `exports` map. Rolldown uses the first key that matches the platform, the import kind, or an enabled condition.

For example, `resolve: { conditionNames: ['module', 'development'] }` enables a development entry and keeps the usual `module` condition for browser and Node builds.

For dependencies you intend to leave in the output, use [external modules](/in-depth/external-modules). The [resolve reference](/reference/InputOptions.resolve) lists extension, symlink, and package lookup options.
