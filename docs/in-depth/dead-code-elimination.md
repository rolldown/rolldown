# How Tree Shaking Works

Rolldown starts at each entry and follows the exports it needs. It can remove an unused value when computing that value has no observable effect. A call can register a component, a property read can call a getter, and reading an unknown global can throw. When Rolldown can’t rule out an effect, it generally keeps the operation. To inspect a first bundle, follow the [tree-shaking guide](/guide/tree-shaking).

## Mark a call as pure {#pure}

Place `/* @__PURE__ */` immediately before a call or a `new` expression when it is safe to skip the call if its result is unused.

```js
const formatter = /* @__PURE__ */ new Intl.NumberFormat('en');

export function formatCount(count) {
  return formatter.format(count);
}
```

If no entry uses `formatCount`, Rolldown can drop the formatter too. Arguments are evaluated separately. In `/* @__PURE__ */ format(readCounter())`, dropping `format` can still leave a call to `readCounter()`.

If you see `INVALID_ANNOTATION`, check where the comment landed. For instance, write `const x = /* @__PURE__ */ make()`. Putting the comment before `const` or between `x` and `=` doesn’t annotate the call. The `/* #__PURE__ */` spelling also works.

## Mark a function’s calls as pure {#no-side-effects}

Use `/* @__NO_SIDE_EFFECTS__ */` on the function declaration when the same promise holds for every call.

```js
/* @__NO_SIDE_EFFECTS__ */
export function makeTag(label) {
  return { label: label.trim() };
}
```

Callers can now write `makeTag('draft')` without annotating each call site. A call whose result is used still runs. A function that records a metric or updates a registry should keep that work even when the caller ignores its return value. Leave the annotation off such a function.

Rolldown honors annotations by default. Set [`treeshake.annotations`](/reference/InputOptions.treeshake#annotations) to `false` to ignore them. The [tree-shaking options](/reference/InputOptions.treeshake) also cover property reads and unknown globals.

## Mark side-effect-free modules {#marking-entire-modules-as-side-effect-free}

Marking a module as side-effect-free gives Rolldown permission to skip its initialization. That includes imports needed only to run that module. A dependency with side effects can therefore disappear when the only path to it goes through a skipped module.

### Which entry runs the barrel? {#re-exports-and-code-splitting}

Consider a module that forwards one function and defines another. The log below makes it easy to see when the module runs. Try this in a directory with no package-level `sideEffects` setting. The build rule below marks only `tools.js` as safe to skip despite its log.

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
export default {
  input: { list: 'list.js', edit: 'edit.js' },
  treeshake: { moduleSideEffects: [{ test: /[\\/]tools\.js$/, sideEffects: false }] },
  output: { dir: 'dist', entryFileNames: '[name].mjs', chunkFileNames: '[name]-[hash].mjs' },
};
```

Run `npx rolldown -c` once, then run each entry separately.

| Command              | What it prints, in order  | Why                                                                |
| -------------------- | ------------------------- | ------------------------------------------------------------------ |
| `node dist/list.mjs` | `Draft`                   | Rolldown can follow `title` to its definition and skip `tools.js`. |
| `node dist/edit.mjs` | `Tools loaded`, `[Draft]` | `label` is defined in `tools.js`, so this entry runs the module.   |

Now add `console.log('Titles loaded')` at the top of `title.js` and rebuild. **Both** entries print it. The list needs `title`. The editor runs `tools.js`, whose re-export makes `title.js` a static dependency. Only `tools.js` was marked side-effect-free.

A bare import follows the same rule. If `tools.js` imports `./register.js` just to run its setup, the editor runs that setup. The list skips it along with `tools.js`, even if `register.js` itself has side effects.

Remove the `treeshake` rule and rebuild once more. Both entries now also print `Tools loaded` because Rolldown sees its top-level log.

### Which exports can Rolldown follow? {#exports-and-re-exports}

A named re-export, `export *`, or an imported binding exported again can lead directly to the original definition. These two default exports look similar but give different results when the forwarding module has initialization code.

| Source in the forwarding module                                    | What the consumer needs                                                        |
| ------------------------------------------------------------------ | ------------------------------------------------------------------------------ |
| `import { title } from './title.js'; export { title as default };` | The original binding in `title.js`.                                            |
| `import { title } from './title.js'; export default title;`        | A default export defined by evaluating an expression in the forwarding module. |

Namespace imports follow the same principle. With `import * as tools from './tools.js'`, Rolldown can trace `tools.title` to one export. Passing `tools` to `Object.keys` uses the namespace object itself and keeps the module’s initialization.

::: details What happens to a top-level dynamic import?
Consider `import('./register.js');` at the top of an entry. If `register.js` is marked side-effect-free and nothing uses the resolved value, Rolldown can omit that module. The import resolves to an empty namespace object. Even an exported `then` function in the skipped module never runs. Using the result, moving the import into a function that runs, or removing the side-effect-free marking changes the conditions for this optimization.
:::

### Describe a package’s side effects {#sideeffects-in-package-json}

Use `sideEffects` in `package.json` to describe the files you distribute. For example, a component package might register custom elements in one file and load styles through a CSS plugin.

```json [package.json]
{
  "sideEffects": ["./dist/register.js", "**/*.css"]
}
```

Other files in the package can be skipped when their exports are unused. If a consumer imports only `Button`, the button module and its imported CSS can stay. An unused `Modal` module and the CSS reached only through it can disappear. A pattern without a slash, such as `*.css`, matches that filename pattern at any depth. Use `"sideEffects": false` only when **every** file can safely be skipped.

### Which setting wins?

For a bundled module, Rolldown checks these sources in order.

1. A plugin’s [`moduleSideEffects` result](/reference/Interface.SourceDescription#modulesideeffects). A `transform` result takes precedence over `load`, then the `resolveId` result that first loaded the module.
2. [`treeshake.moduleSideEffects`](/reference/InputOptions.treeshake#modulesideeffects) when a rule or callback decides the value. The default `true`, an unmatched rule, or a callback returning `undefined` leaves the decision to the next source.
3. The package’s `sideEffects` field if Rolldown’s resolver found the module. A plugin can delegate to `this.resolve` and return that result to carry the package metadata through. A plugin that supplies its own ID can return `moduleSideEffects` itself.
4. Analysis of the module’s code. For [external modules](./external-modules), Rolldown generally assumes that running the import can have side effects.

A plugin returning `moduleSideEffects: true` sends a bundled module directly to code analysis, bypassing the build setting and package metadata. This is why changing `package.json` can appear to have no effect in a build with a custom loader.
