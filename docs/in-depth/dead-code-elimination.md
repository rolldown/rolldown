# How Tree Shaking Works

Rolldown follows the exports each entry uses and checks what the modules do when they load.

## How Rolldown detects side effects

Unused code can go when evaluating it has no observable effect.
A function declaration can disappear with its unused export, but a top-level assignment to `globalThis` can change what other modules read.
Rolldown keeps operations that may run other code or throw, such as an unknown function call or a read that may invoke a getter.
See [the tree-shaking options](/reference/InputOptions.treeshake) for the assumptions you can set.

## Pure calls {#pure}

`/* @__PURE__ */` tells Rolldown it can skip a call whose result is unused, while still evaluating arguments with side effects.
See [where to put the annotation](/guide/tree-shaking#mark-a-call-as-pure).

## Functions without side effects {#no-side-effects}

`/* @__NO_SIDE_EFFECTS__ */` on a function declaration gives Rolldown the same permission for every call to the function.
See [how to annotate a function](/guide/tree-shaking#mark-a-functions-calls-as-pure).

## When a module can skip initialization {#marking-entire-modules-as-side-effect-free}

A side-effect-free module can skip initialization. Dependencies imported only for that initialization can disappear too, even if those dependencies have side effects.

### Which entry runs the barrel? {#re-exports-and-code-splitting}

Create these files in a directory without a package-level `sideEffects` setting.
The config marks only `tools.js` as safe to skip.

```js [title.js]
export function title(text) {
  return text.trim();
}
```

```js [tools.js]
export { title } from './title.js';

console.log('Tools loaded');

export function label(text) {
  return '[' + text + ']';
}
```

```js [list.js]
import { title } from './tools.js';

console.log(title(' Draft '));
```

```js [edit.js]
import { label } from './tools.js';

console.log(label('Draft'));
```

```js [rolldown.config.mjs]
const barrel = /[\\/]tools\.js$/;
const moduleSideEffects = [{ test: barrel, sideEffects: false }];
const entryFileNames = '[name].mjs';
const chunkFileNames = '[name]-[hash].mjs';

export default {
  input: { list: 'list.js', edit: 'edit.js' },
  treeshake: { moduleSideEffects },
  output: { dir: 'dist', entryFileNames, chunkFileNames },
};
```

Build with `npx rolldown -c`, then run `node dist/list.mjs` and `node dist/edit.mjs`.

| Entry  | Prints                    | Why                                                           |
| ------ | ------------------------- | ------------------------------------------------------------- |
| List   | `Draft`                   | Rolldown follows `title` to `title.js` and skips `tools.js`.  |
| Editor | `Tools loaded`, `[Draft]` | The entry runs `tools.js` because it uses the `label` export. |

Now add `console.log('Titles loaded')` at the top of `title.js` and rebuild.
**Both** entries print it.
The list needs `title`.
The editor runs `tools.js`, whose re-export makes `title.js` a static dependency.

A bare import follows the same rule. If `tools.js` imports `./register.js` just to run its setup, the editor runs that setup. The list skips it along with `tools.js`, even if `register.js` itself has side effects.

Remove the [`treeshake`](/reference/InputOptions.treeshake) rule and rebuild once more. Both entries now also print `Tools loaded` because Rolldown sees its top-level log.

::: details What happens to a top-level dynamic import?
Consider `import('./register.js');` at the top of an entry.
If `register.js` is marked side-effect-free and nothing uses the resolved value, Rolldown can omit that module.
The import resolves to a frozen empty object with a null prototype.
Even an exported `then` function in the skipped module never runs.
Using the result, moving the import into a function that runs, or removing the side-effect-free marking changes the conditions for this optimization.
:::

### Which exports can Rolldown follow? {#exports-and-re-exports}

Named re-exports, `export *`, and re-exported imports can lead straight to the original binding. Compare these two default exports.

| Source in the forwarding module                                    | What the consumer needs                                                        |
| ------------------------------------------------------------------ | ------------------------------------------------------------------------------ |
| `import { title } from './title.js'; export { title as default };` | The original binding in `title.js`.                                            |
| `import { title } from './title.js'; export default title;`        | A default export defined by evaluating an expression in the forwarding module. |

With `import * as tools from './tools.js'`, Rolldown can trace `tools.title` to one export.
Passing `tools` to `Object.keys` uses the namespace object itself and keeps the module’s initialization.

### Package side effects {#sideeffects-in-package-json}

Rolldown can skip initialization for package files outside the `sideEffects` list when their exports are unused.
See [what to list in `package.json`](/guide/tree-shaking#describe-a-packages-side-effects).

### Which setting wins?

For a bundled module, Rolldown checks these sources in order.

1. A plugin’s [`moduleSideEffects` result](/reference/Interface.SourceDescription#modulesideeffects). A `transform` result takes precedence over `load`, then the `resolveId` result that first loaded the module.
2. [`treeshake.moduleSideEffects`](/reference/InputOptions.treeshake#modulesideeffects) when a rule or callback decides the value. The default `true`, an unmatched rule, or a callback returning `undefined` leaves the decision to the next source.
3. The package’s `sideEffects` field if Rolldown’s resolver found the module. A plugin can delegate to `this.resolve` and return that result to carry the package metadata through. A plugin that supplies its own ID can return `moduleSideEffects` itself.
4. Analysis of the module’s code. For [external modules](./external-modules), Rolldown generally assumes that running the import can have side effects.

A plugin returning `moduleSideEffects: true` sends a bundled module directly to code analysis, bypassing the build setting and package metadata. This is why changing `package.json` can appear to have no effect in a build with a custom loader.
