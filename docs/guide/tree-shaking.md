# Tree Shaking

Suppose a package exports two formatters and your app only uses one. Build the app and inspect the JavaScript it ships.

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

## Code that runs on import stays

Add `console.log('Formatters loaded')` at the top of `src/format.ts` and build `src/main.ts` again. This time the bundle prints the new message before the title. The log runs when the module loads, even though `formatDate` is still unused.

## Mark a call as pure

Add another formatter to `src/format.ts`.

```js [src/format.ts]
const formatter = /* @__PURE__ */ new Intl.NumberFormat('en');

export function formatCount(count) {
  return formatter.format(count);
}
```

Rebuild `src/main.ts` and look for `NumberFormat`.
Because the constructor call is marked safe to skip, Rolldown can drop it along with the unused `formatCount`.
Arguments with side effects still run, such as `readCounter()` in `/* @__PURE__ */ format(readCounter())`.

Put the comment directly before the call or `new` expression.
If the build reports `INVALID_ANNOTATION`, check the placement against `const x = /* @__PURE__ */ make()`.
The `/* #__PURE__ */` spelling also works.

## Mark a function's calls as pure {#mark-a-functions-calls-as-pure}

```js
/* @__NO_SIDE_EFFECTS__ */
function makeTag(label) {
  return { label: label.trim() };
}

makeTag('draft');
```

The unused call can disappear.
Use this annotation only if every call is safe to skip when its result is unused.
For example, leave it off functions that record metrics.
Set [`treeshake.annotations: false`](/reference/InputOptions.treeshake#annotations) to ignore annotations.

## Describe a package's side effects {#describe-a-packages-side-effects}

In a component library that registers custom elements and loads styles through a CSS plugin, list the registration module and stylesheets in the published package.

```json [package.json]
{
  "sideEffects": ["./dist/register.js", "**/*.css"]
}
```

If a consumer imports only `Button`, its CSS can stay while `Modal` and the styles imported only by `Modal` can disappear.
A pattern such as `*.css` matches CSS filenames at any depth.
Set `"sideEffects": false` only when initialization can be skipped for every file.
See [which setting wins](/in-depth/dead-code-elimination#which-setting-wins) when the build or a plugin also sets module side effects.
