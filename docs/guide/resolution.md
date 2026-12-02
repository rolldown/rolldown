# Resolving Imports

An import names a module. Rolldown resolves that name relative to the importer, using the file system, package metadata, and your TypeScript configuration.

## Use a path from tsconfig

A notes app might import `@notes/words` from several directories. Map the name to its source once.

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

A package can publish different entry points under its `exports` conditions. Set `platform` to match the consumer. For example, `resolve: { conditionNames: ['module', 'development'] }` enables a package’s `development` condition and retains the default `module` condition for browser and Node builds. The platform and import-kind conditions still apply. Check the order of the keys in the package’s `exports` map when more than one condition matches.

For dependencies you intend to leave in the output, use [external modules](/in-depth/external-modules). The [resolve reference](/reference/InputOptions.resolve) lists extension, symlink, and package lookup options.
