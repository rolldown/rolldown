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

Enable the experimental option and make sure the barrel is known to be [side-effect-free](./dead-code-elimination#marking-entire-modules-as-side-effect-free).

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/toolbar.ts',
  experimental: { lazyBarrel: true },
});
```

Rolldown can follow the named re-exports for `Edit` and `Search` while skipping the `Trash` implementation. A package’s `sideEffects` field, a `treeshake.moduleSideEffects` rule, or a plugin can describe the barrel’s side effects. A barrel that performs registration on import must keep that behavior.

## When more modules are needed

A namespace import, dynamic import, `require()`, or barrel used as an entry can need all exports. Unmatched names can require searching every `export *`. If a barrel defines its own exports, using one can cause all its imports to load. Explicit named re-exports give the bundler a direct path to each implementation.

## Large barrel modules

Resolution still runs for re-exported paths. With lazy barrels enabled, Rolldown reports `LARGE_BARREL_MODULES` for barrels with more than 5,000 re-exports. If resolution dominates the [build report](./build-report), import the package’s supported public subpaths directly or configure [`@rolldown/plugin-transform-imports`](https://github.com/rolldown/plugins/tree/main/packages/transform-imports) to rewrite those imports. Set `checks.largeBarrelModules: false` to silence this advice.
