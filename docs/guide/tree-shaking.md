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

## Keep code that runs on import

Add `console.log('Formatters loaded')` at the top of `src/format.ts` and build `src/main.ts` again. This time the bundle prints the new message before the title. The log runs when the module loads, even though `formatDate` is still unused.

If a library relies on initialization like this, its `package.json` needs to describe it accurately. See [how Rolldown decides which modules run](/in-depth/dead-code-elimination#marking-entire-modules-as-side-effect-free) before setting `sideEffects`.
