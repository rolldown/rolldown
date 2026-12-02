# Tree Shaking

Rolldown follows each used export back to its definition. Code that cannot affect a reachable result can disappear from the bundle. This matters for libraries with several independently useful exports.

```ts [src/format.ts]
export const formatTitle = (title: string) => title.trim();
export const formatDate = (date: Date) => date.toISOString();
```

```ts [src/main.ts]
import { formatTitle } from './format';

console.log(formatTitle(' First note '));
```

Build `main.ts` and inspect the output. It needs `formatTitle` and has no use for `formatDate`. An entry that exports both functions would keep both available to consumers.

## Preserve observable work

An import can do work even when no one uses its exports. Registering an element, installing a polyfill, and writing a log all change what happens when the module loads. Rolldown preserves potentially observable work. It cannot assume that an arbitrary function call is harmless.

A pure-call annotation says a particular call or constructor can be dropped when the result is unused.

```ts
const formatter = /* @__PURE__ */ new Intl.NumberFormat('en', { notation: 'compact' });

export function formatCount(value: number) {
  return formatter.format(value);
}
```

If no one uses `formatCount`, the unused formatter can go too. The annotation applies to the call itself. Arguments with side effects still run. Use `/* @__NO_SIDE_EFFECTS__ */` on a function declaration when every call meets the same contract.

## Mark side-effect-free modules {#marking-entire-modules-as-side-effect-free}

A package can list files that must run when imported. Patterns refer to files as distributed in the package.

```json [package.json]
{
  "sideEffects": ["./dist/register.js", "**/*.css"]
}
```

Other files in this package can be skipped when their exports are unused. Use `"sideEffects": false` only when that holds for every file. A module that merely re-exports another module’s bindings may be bypassed entirely. List a barrel that also performs registration if importing it must run that registration.

## Override metadata for a build

A plugin can return `moduleSideEffects` from `resolveId`, `load`, or `transform`. The later hook takes precedence. Next Rolldown consults [`treeshake.moduleSideEffects`](/reference/InputOptions.treeshake#modulesideeffects), followed by package metadata for modules resolved by its resolver. Otherwise it analyzes the module’s statements. A plugin that supplies a virtual module can describe its side effects directly.
