# Deferred Imports

Enable [`experimental.importDefer`](/reference/InputOptions.experimental#importdefer) (Rolldown 1.4+) when you want to load a module now and run its top-level code on first use.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.js',
  experimental: { importDefer: true },
});
```

```js [src/search.js]
console.log('Preparing search');
export const normalize = (text) => text.toLowerCase();
```

```js [src/main.js]
import defer * as search from './search.js';

console.log('Notes ready');
console.log(search.normalize('Draft'));
```

The bundle prints `Notes ready`, `Preparing search`, then `draft`. Reading `search.normalize` triggers evaluation.

## Load a chunk before evaluating it

Use `import.defer()` to choose when to fetch the search chunk as well. Try this version of `src/main.js`.

```js
const search = await import.defer('./search.js');
console.log('Search loaded');
console.log(search.normalize('Draft'));
```

You’ll see `Search loaded` before `Preparing search`. A regular [`await import()`](/guide/code-splitting) finishes evaluating the module before it returns the namespace.

## What if the target is external?

In ES module output, a deferred import of an external dependency keeps its deferred-import syntax. The consuming runtime must support that syntax. For a bundled dependency, Rolldown can implement deferred evaluation itself.

## When does Rolldown fall back to eager imports?

The option is off by default. If the build cannot preserve deferral, Rolldown warns and lowers deferred imports to ordinary imports for the build. One such combination is [inlining shared chunks](./inline-common-chunks). Check the warning before relying on a module to initialize late. [Supported build configurations](/reference/InputOptions.experimental#importdefer)
