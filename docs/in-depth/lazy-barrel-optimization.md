# Lazy Barrel Modules

A barrel module re-exports other modules from a single path. A package might expose hundreds of icons while a screen imports only two. Tree shaking can remove the others from the output. Lazy barrel optimization can also skip loading and transforming some of those files during the build.

```ts [icons/index.ts]
export { default as Edit } from './Edit';
export { default as Search } from './Search';
export { default as Trash } from './Trash';
```

```ts [src/toolbar.ts]
import { Edit, Search } from '../icons';

export const toolbar = [Edit, Search];
```

Enable the experimental option. The icons in this example only define and re-export components, so the build can safely mark their index as [side-effect-free](./dead-code-elimination#marking-entire-modules-as-side-effect-free).

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/toolbar.ts',
  experimental: { lazyBarrel: true },
  treeshake: { moduleSideEffects: [{ test: /[\\/]icons[\\/]index\.ts$/, sideEffects: false }] },
});
```

Rolldown can follow the named re-exports for `Edit` and `Search` while skipping the `Trash` implementation. A package’s `sideEffects` field, a `treeshake.moduleSideEffects` rule, or a plugin can describe the barrel’s side effects. A barrel that performs registration on import must keep that behavior.

## When more modules are needed

| How the barrel is used                                                                       | What Rolldown needs to load                                                                                                                                                     |
| -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `export { default as Edit } from './Edit'`                                                   | The named path when a consumer imports `Edit`. Importing a binding and exporting it again also works.                                                                           |
| `export * from './icons'`                                                                    | If an explicit named export already matches, Rolldown can skip searching the star exports. Otherwise it may need to search all of them to find the binding or detect ambiguity. |
| `export * as icons from './icons'`                                                           | The target when the namespace export is requested.                                                                                                                              |
| A consumer uses an export the barrel defines locally                                         | All of the barrel’s imports may need to load, since its own code can read them.                                                                                                 |
| The barrel is an entry, or the consumer uses the whole namespace, `require()`, or `import()` | The complete set of exports may be needed. A nested barrel can still skip unused re-exports.                                                                                    |

Loading a module during a build does not guarantee it appears in the output. For example, an import that names `Edit` can cause its file to be loaded even if the caller never uses the binding. Tree shaking can still remove the code later.

## Large barrel modules

Resolution still runs for re-exported paths. With lazy barrels enabled, Rolldown reports `LARGE_BARREL_MODULES` for barrels with more than 5,000 re-exports. If resolution dominates the [build report](./build-report), import the package’s supported public subpaths directly or configure [`@rolldown/plugin-transform-imports`](https://github.com/rolldown/plugins/tree/main/packages/transform-imports) to rewrite those imports. Set `checks.largeBarrelModules: false` to silence this advice.
