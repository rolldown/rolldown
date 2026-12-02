# Deferred Imports

Sometimes a module is small enough to include up front but expensive to initialize. A deferred namespace import lets Rolldown postpone evaluation until code reads a property of that namespace.

This example requires a build with `experimental.importDefer`. The option was added after 1.3.4. If your installed version does not recognize it, use a [preview build](/guide/getting-started#installation) to try the feature.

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

With deferred evaluation, the bundle prints `Notes ready`, then `Preparing search`, then `draft`. A static deferred import controls when the module runs. Use regular [dynamic import](./automatic-code-splitting) when the goal is to download code on demand.

This option is experimental and off by default. Rolldown warns when it lowers deferred imports to ordinary imports. That can happen with unsupported combinations of CommonJS, external dependencies, top-level await, or chunk groups. Check the diagnostic before relying on initialization timing. [Deferred import constraints](/reference/InputOptions.experimental#importdefer)
