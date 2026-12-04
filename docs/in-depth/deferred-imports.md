# Deferred Imports

Sometimes a module is small enough to include up front but expensive to initialize. A deferred namespace import lets Rolldown postpone evaluation until code reads a property of that namespace.

This example uses `experimental.importDefer`, available in Rolldown 1.4.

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

With deferred evaluation, the bundle prints `Notes ready`, then `Preparing search`, then `draft`. A static deferred import controls when the module runs. Use regular [dynamic import](/guide/code-splitting) when the goal is to download code on demand.

## What if the target is external?

In ES module output, a deferred import of an external dependency keeps its deferred-import syntax. The consuming runtime must support that syntax. For a bundled dependency, Rolldown can implement deferred evaluation itself.

The option is off by default. If the build cannot preserve deferral, Rolldown warns and lowers deferred imports to ordinary imports for the build. One such combination is [inlining shared chunks](./inline-common-chunks). Check the warning before relying on a module to initialize late. [Supported build configurations](/reference/InputOptions.experimental#importdefer)
