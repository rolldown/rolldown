# Lazy Barrel Modules

An icon package might re-export hundreds of components from a single file, called a barrel. Lazy barrel optimization can skip loading and transforming unused icons during the build.

```ts [icons/index.ts]
export { default as Edit } from './Edit';
export { default as Search } from './Search';
export { default as Trash } from './Trash';
```

```ts [src/toolbar.ts]
import { Edit, Search } from '../icons';

export const toolbar = [Edit, Search];
```

Enable `experimental.lazyBarrel`. The icons in this example only define and re-export components, so the config can mark their index as [side-effect-free](./dead-code-elimination#marking-entire-modules-as-side-effect-free).

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/toolbar.ts',
  experimental: { lazyBarrel: true },
  treeshake: {
    moduleSideEffects: [
      {
        test: /[\\/]icons[\\/]index\.ts$/,
        sideEffects: false,
      },
    ],
  },
});
```

The build follows the `Edit` and `Search` re-exports and skips `Trash`. A plugin, `package.json`, or a build rule can mark the barrel as side-effect-free. Only do this if importing it can safely skip initialization.

## What Rolldown loads {#when-more-modules-are-needed}

| How the barrel is used                                                                       | What Rolldown needs to load                                                                                                                                                     |
| -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `export { default as Edit } from './Edit'`                                                   | The named path when a consumer imports `Edit`. Importing a binding and exporting it again also works.                                                                           |
| `export * from './icons'`                                                                    | If an explicit named export already matches, Rolldown can skip searching the star exports. Otherwise it may need to search all of them to find the binding or detect ambiguity. |
| `export * as icons from './icons'`                                                           | The target when the namespace export is requested.                                                                                                                              |
| A consumer uses an export the barrel defines locally                                         | All of the barrel’s imports may need to load, since its own code can read them.                                                                                                 |
| The barrel is an entry, or the consumer uses the whole namespace, `require()`, or `import()` | The complete set of exports may be needed. A nested barrel can still skip unused re-exports.                                                                                    |

CommonJS modules and modules that use direct `eval` are not optimized: all their imports are loaded.

Naming `Edit` in an import can cause its file to load even if the caller never uses it. Tree shaking can still remove it from the output.

In `import Edit from './Edit'; export default Edit;`, the barrel evaluates `Edit` to define its own default export.
Using that default can make Rolldown load all of the barrel’s imports during the build.
To forward the binding, use `export { default } from './Edit'`. See [Which exports can Rolldown follow?](./dead-code-elimination#exports-and-re-exports).

## Large barrel modules

Resolution still runs for re-exported paths. With lazy barrels enabled, Rolldown reports `LARGE_BARREL_MODULES` for barrels with more than 5,000 re-exports. If resolution dominates the [build report](./build-report), import the package’s supported public subpaths directly or configure [`@rolldown/plugin-transform-imports`](https://github.com/rolldown/plugins/tree/main/packages/transform-imports) to rewrite those imports. Set `checks.largeBarrelModules: false` to silence this advice.
