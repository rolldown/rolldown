# Tree Shaking

::: info About this page
- **Read this page when** the output still contains code you expected Rolldown to drop, or when you [publish a package](./libraries) and want bundlers to drop the parts that consumers don't use.
- **Go deeper:** [How Tree Shaking Works](/in-depth/dead-code-elimination), for how Rolldown decides what is safe to remove.
:::

Tree shaking leaves out code your app never uses, if removing it does not change what the app does.
Tree shaking is on by default in Rolldown.

Suppose a module exports two formatters and your app uses only one. Build the app and inspect the JavaScript it ships.

```ts [src/format.ts]
export const formatTitle = (title: string) => title.trim();
export const formatDate = (date: Date) => date.toISOString();
```

```ts [src/main.ts]
import { formatTitle } from './format';

console.log(formatTitle(' First note '));
```

```sh
npx rolldown src/main.ts --file dist/main.mjs
node dist/main.mjs
```

The bundle prints `First note`. Open `dist/main.mjs` and look for `toISOString`. Nothing uses `formatDate`, and defining the function has no side effects, so Rolldown leaves it out. Build `src/format.ts` as the entry instead. Both formatters now appear because a consumer can import either one.

<span id="keep-code-that-runs-on-import"></span>

## Rolldown keeps side effects on import {#code-that-runs-on-import-stays}

Code with side effects changes what the program does when it runs, for example by logging or by writing a global.
Rolldown keeps such code unless an [annotation](#mark-a-call-as-pure) or a [`sideEffects` setting](#describe-a-packages-side-effects) says otherwise.
Add `console.log('Formatters loaded')` at the top of `src/format.ts` and build `src/main.ts` again. This time the bundle prints the new message before the title. The log runs when the module loads, even though `formatDate` is still unused.

## Mark a call as pure

Rolldown also keeps code when it cannot tell whether running the code has side effects.
Calling a function or a constructor is the usual case, because the call could do anything.
A `/* @__PURE__ */` comment tells Rolldown that the call is safe to drop when its result is unused.

Add another formatter to `src/format.ts`.

```ts [src/format.ts]
const formatter = /* @__PURE__ */ new Intl.NumberFormat('en');

export function formatCount(count: number) {
  return formatter.format(count);
}
```

Rebuild `src/main.ts`. `NumberFormat` is gone because the annotation lets Rolldown drop the constructor call along with the unused `formatCount`.
Arguments with side effects still run, such as `readCounter()` in `/* @__PURE__ */ format(readCounter())`.

Put the comment directly before the call or `new` expression.
If the build reports `INVALID_ANNOTATION`, check the placement against `const x = /* @__PURE__ */ make()`.
The `/* #__PURE__ */` spelling also works.

## Mark a function's calls as pure {#mark-a-functions-calls-as-pure}

If you call the same function in many places, annotate the function once instead of each call.

```js
/* @__NO_SIDE_EFFECTS__ */
function makeTag(label) {
  return { label: label.trim() };
}

makeTag('draft');
```

Rolldown removes the unused `makeTag('draft')` call.
Use this annotation only if every call is safe to skip when its result is unused.
For example, leave it off functions that record metrics.
Set [`treeshake.annotations: false`](/reference/InputOptions.treeshake#annotations) to ignore annotations.

## Describe a package's side effects {#describe-a-packages-side-effects}

A package can also tell bundlers which of its files have side effects.
Bundlers can then drop the other files when a consumer does not use them.

Suppose a component library registers custom elements and uses a CSS plugin for styles imported by `Button` and `Modal`. List the registration module and stylesheets under `sideEffects` in the published `package.json`.

```json [package.json]
{
  "sideEffects": ["./dist/register.js", "*.css"]
}
```

If a consumer uses only `Button`, Rolldown keeps the CSS that `Button` imports and can drop `Modal` and its styles.
A pattern without `/`, such as `*.css`, matches files at any depth.
Set `"sideEffects": false` only when initialization can be skipped for every file.
See [which setting wins](/in-depth/dead-code-elimination#which-setting-wins) when the build or a plugin also sets module side effects.
