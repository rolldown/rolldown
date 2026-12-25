# Lazy Barrel Optimization

Lazy barrel is an optimization feature that enhances build performance by avoiding compilation of unused re-export modules in side-effect-free [barrel modules](/glossary/barrel-module).

## Why use Lazy Barrel

Large component libraries like [Ant Design](https://ant.design/) use barrel modules extensively. When you import just one component, the bundler traditionally compiles thousands of modules, most of which are unused.

Here's a real-world example importing only `Button` from antd:

```js
import { Button } from 'antd';
Button;
```

| Metric               | Without lazy barrel | With lazy barrel |
| -------------------- | ------------------- | ---------------- |
| Modules compiled     | 2986                | 250              |
| Build time (macOS)   | ~65ms               | ~28ms            |
| Build time (Windows) | ~210ms              | ~50ms            |

By enabling lazy barrel, Rolldown reduces the number of compiled modules by **92%** and speeds up the build by **2-4x**.

::: tip
You can reproduce this benchmark using the [lazy-barrel example](https://github.com/rolldown/benchmarks/tree/main/examples/lazy-barrel).
:::

## How Lazy Barrel works

When enabled, Rolldown analyzes which exports are actually used and only compiles those modules. The unused re-export modules are skipped, significantly improving build performance for large codebases with many barrel modules.

### Basic example

```js
// barrel/index.js
export { a } from './a';
export { b } from './b';

// main.js
import { a } from './barrel';
console.log(a);
```

With lazy barrel optimization:

- `barrel/index.js` is loaded and analyzed
- Only `a.js` is compiled since `a` is imported
- `b.js` is **not** compiled since `b` is not used

## Supported export patterns

Lazy barrel optimization works with various export patterns:

### Star re-exports

```js
export * from './components';
```

### Named re-exports

```js
export { Component } from './Component';
export { helper as utils } from './helper';
export { default as Button } from './Button';
export { Button as default } from './Button';
```

### Namespace re-exports

```js
export * as ns from './module';
```

### Import-then-export patterns

```js
// Equivalent to `export { a } from './a'`
import { a } from './a';
export { a };

// Equivalent to `export { a as default } from './a'`
import { a } from './a';
export { a as default };

// Equivalent to `export * as ns from './module'`
import * as ns from './module';
export { ns };

// Equivalent to `export { default as b } from './b'`
import b from './b';
export { b };
```

### Mixed exports

```js
export { a } from './a';
export * as ns from './b';
export * from './others';
export * from './more';
```

When an import can be found in named exports, star exports are not searched, avoiding unnecessary module loading.

However, if the import is not found in named exports, all star re-exports will be loaded to resolve it. If those star re-exported modules are also barrel modules, only the specific import specifier will be loaded from them.

:::: warning Re-export vs Own export for default
`export { Button as default } from './Button.js'` and `import { Button } from './Button.js'; export default Button` are **not equivalent**.

In the former case, the value exported is synced with the value in `Button.js`. This is because it points to the same variable.

In the latter case, the value exported is not synced with the value in `Button.js`. This is because `export default ...` creates a new variable.

This example shows the difference:

::: code-group

```js [main.js]
import { Button, increment } from './Button.js';
import ExportDefaultButton, { ReExportedButton } from './re-exporter.js';

console.log(Button); // 1
console.log(ReExportedButton); // 1
console.log(ExportDefaultButton); // 1

increment();

console.log(Button); // 2
console.log(ReExportedButton); // 2
console.log(ExportDefaultButton); // 1
```

```js [re-exporter.js]
import { Button } from './Button.js';
export default Button;

export { Button as ReExportedButton } from './Button.js';
```

```js [Button.js]
export let Button = 1;
export const increment = () => {
  Button++;
};
```

:::

For this reason, `export default ...` is considered an own export and may prevent the optimization (see [Own exports](#own-exports-non-pure-re-export-barrels)).
::::

## Advanced scenarios

### Self re-export

Lazy barrel correctly handles barrel modules that re-export from themselves:

```js
// barrel/index.js
export { a } from './a';
export { a as b } from './index'; // self re-export
```

### Circular exports

Lazy barrel correctly handles circular export relationships between barrel modules:

```js
// barrel-a/index.js
export { a } from './a';
export * from '../barrel-b';

// barrel-b/index.js
export { b } from './b';
export { a as c } from '../barrel-a'; // circular reference
```

### Dynamic import entry

When a barrel module is dynamically imported, it becomes an entry point and all its exports must be available:

```js
// barrel/a.js
export const a = 'a';
import('./index.js'); // makes barrel an entry point

// barrel/index.js
export { a } from './a';
export { b } from './b'; // b.js will be loaded
```

However, if `b.js` is also a barrel module, its unused exports will still be optimized.

### Unused import specifiers

By default, even if an imported specifier is not used, its corresponding module will still be loaded:

```js
// barrel/index.js
export { a } from './a';
export { b } from './b';

// main.js
import { a } from './barrel'; // a.js is loaded even if `a` is never used
```

### Own exports (non-pure re-export barrels)

When a barrel module has its own exports (not just re-exports), all its import records must be loaded when any own export is used:

```js
// barrel/index.js
import './a';
import { b } from './b';
import { e } from './e';
export { c } from './c';
export { d } from './d';
export { e };

console.log(b);

export const index = 'index'; // own export
export default b; // `default` is an own export

// main.js
import { index, c } from './barrel';
// or import b, { c } from './barrel';
```

In this case, when `index` is imported: `a.js`, `b.js`, `c.js`, `d.js`, and `e.js` are all loaded:

- `import './a'` - `a.js` is loaded with no specifier requested
- `import { b } from './b'` - `b.js` is loaded with `b` requested (used by the barrel's own code)
- `import { e } from './e'; export { e }` (import-then-export) - `e.js` is loaded with `e` requested, because Rolldown cannot statically determine whether the barrel's own code also uses `e`
- `export { c } from './c'` (dedicated re-export) - `c.js` is loaded with `c` requested (because main.js imports `c`)
- `export { d } from './d'` (dedicated re-export) - `d.js` is loaded with no specifier requested (like `import './d'`, since `d` is not imported in main.js)

Note the distinction between a dedicated re-export record (`export { .. } from '..'`, `export * as ns from '..'`) and a shared import record produced by the import-then-export pattern. When the barrel's own exports are loaded by main.js and the barrel must execute, dedicated re-export records can still fall back to an empty specifier set if their binding is not requested by main.js. Shared import records, by contrast, always keep their full specifiers, since their bindings may be referenced by the barrel's own code.

This happens because `moduleSideEffects` can only be determined after the transform hook, but lazy barrel decisions are made at the load stage. When the barrel must execute (due to own exports being used), all its imports must be loaded to ensure correct behavior.

If the loaded modules (`a.js`, `b.js`, etc.) are also barrel modules, lazy barrel optimization still applies to them recursively based on whether specifiers are requested.

## Configuration

Lazy barrel optimization is currently disabled by default. You can enable it in your Rolldown configuration:

```js
// rolldown.config.js
export default {
  experimental: {
    lazyBarrel: true,
  },
};
```

::: warning
This option is planned to be removed in the future. If you need to opt out, please [open an issue](https://github.com/rolldown/rolldown/issues) describing your use case so we can address it before the option is gone.
:::

## Requirements

For lazy barrel optimization to work, barrel modules need to be marked as side-effect-free explicitly:

1. **Package declaration**: Adding `"sideEffects": false` to `package.json`

2. **Rolldown plugin hooks**: Returning `moduleSideEffects: false` from `resolveId`, `load`, or `transform` hooks

```js
// rolldown.config.js
export default {
  plugins: [
    {
      name: 'mark-barrel-side-effect-free',
      transform(code, id) {
        if (id.includes('/barrel/')) {
          return { moduleSideEffects: false };
        }
      },
    },
  ],
};
```

3. **Rolldown configuration**: Using the `treeshake.moduleSideEffects` option

```js
// rolldown.config.js
export default {
  treeshake: {
    moduleSideEffects: [
      // Mark barrel modules as side-effect-free using regex
      { test: /\/barrel\//, sideEffects: false },
      // Or mark specific paths
      { test: /\/components\/index\.js$/, sideEffects: false },
    ],
  },
};
```

You can also use a function for more complex logic:

```js
// rolldown.config.js
export default {
  treeshake: {
    moduleSideEffects: (id) => {
      // Mark all index.js files as side-effect-free
      if (id.endsWith('/index.js')) return false;
      return true;
    },
  },
};
```

## When to use

Lazy barrel optimization is particularly beneficial when:

- Your codebase has many barrel modules (common in component libraries)
- Barrel modules re-export many modules but consumers typically use only a few

## Large barrel modules

Lazy barrel skips loading, parsing, and transforming unused re-exports, but the **resolve** step still runs for every entry. The resolver invokes `resolveId` plugin hooks for each import record, so a barrel with thousands of re-exports can dominate build time even when only a handful of them are actually used.

A typical example is `@mui/icons-material/esm/index.js`, which contains more than 10,000 re-export entries. When such a file is loaded, Rolldown still issues a resolve for every one of them, even though lazy barrel ensures only the requested icons are loaded and transformed afterwards.

When `experimental.lazyBarrel` is enabled and a barrel module contains more than 5,000 re-exports, Rolldown emits an info-level advice with the code `LARGE_BARREL_MODULES`:

```
advice[LARGE_BARREL_MODULES]: node_modules/@mui/icons-material/esm/index.js has 10611 re-exports. Eagerly resolving every entry can significantly slow down the build. Consider using `@rolldown/plugin-transform-imports` to rewrite imports at the source level so the barrel file is never loaded.
```

[`@rolldown/plugin-transform-imports`](https://github.com/rolldown/plugins/tree/main/packages/transform-imports) sidesteps the resolve cost by rewriting the imports at the source level so the barrel file is never loaded:

```js
// Before
import { Home, Search } from '@mui/icons-material';

// After (rewritten by the plugin)
import Home from '@mui/icons-material/esm/Home';
import Search from '@mui/icons-material/esm/Search';
```

To silence the advice, set `checks.largeBarrelModules` to `false` or pass `--no-checks.large-barrel-modules` on the CLI.

::: info Why is this a plugin instead of built-in behavior?
Deferring the resolve step inside Rolldown would change when `moduleParsed` fires and when `ModuleInfo` is fully populated — a visible departure from Rollup-compatible plugin semantics. To keep the plugin contract stable through Rolldown's 1.0 release, we prefer to solve this at the source level for the cases where it actually matters. Outside of outliers like icon packs, the resolve cost on typical barrels (tens to low hundreds of re-exports) is negligible.
:::

## Limitations

- Barrel modules with side effects cannot be optimized
- CommonJS modules and modules that use direct `eval` are not optimized: all their imports are loaded
- Unmatched named imports require loading all star re-exports to resolve
- A namespace can load just the exports read through static properties, such as `ns.Button`. This applies to `import * as ns from './barrel'` and to a namespace that another barrel re-exports, such as `import { ns } from './index'` with `export * as ns from './barrel'` in `index.js`. All exports are loaded if:
  - the namespace is passed to another function, or read with a dynamic key such as `ns[key]`
  - a member is called directly, as in `ns.method()`
  - the property cannot be resolved statically, for example because an `export * from` leads to an external or CommonJS module
  - `experimental.incrementalBuild` is enabled and the barrel contains `export * from`, or the namespace is re-exported by another barrel
- Entry files, `import('..')` and `require('..')` cause the barrel module to load all its exports
- When a barrel has its own exports (not just re-exports), using any own export causes all its import records to be loaded
