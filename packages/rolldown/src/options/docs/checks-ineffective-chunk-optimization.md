::: code-group

```js [rolldown.config.js]
export default {
  input: 'main.js',
  preserveEntrySignatures: 'allow-extension',
};
```

```js [main.js]
import { service } from './barrel.js';

export const value = service;
export const loadSplash = () => import('./splash.js').then((m) => m.splash);
export const loadBarrel = () => import('./barrel.js').then((m) => m.service);
```

```js [barrel.js]
export { slug } from './slug.js';
export const service = 'service';
```

```js [splash.js]
import { service } from './barrel.js';
import { slug } from './slug.js';

export const splash = service + slug;
```

```js [slug.js]
export const slug = 'slug';
```

:::

`barrel.js` is dynamically imported, so its chunk keeps every export, including the re-export of `slug.js` that nothing reads through it. Only `splash.js` uses `slug.js`, so `slug.js` belongs to the chunk of `splash.js`, which the chunk of `barrel.js` then imports for the re-export. `splash.js` imports `barrel.js` back, so the chunk graph that `avoidRedundantChunkLoads` plans on starts with a cycle, and the optimization folds nothing in this build:

```text
[INEFFECTIVE_CHUNK_OPTIMIZATION] `avoidRedundantChunkLoads` cannot fold modules into the chunks that already load them: the chunk graph it plans on has 1 import cycle(s) before any fold. ...
  Cycle 1:
    barrel.js re-exports from slug.js
    splash.js imports barrel.js
```

Removing the unused re-export from `barrel.js` breaks the cycle. So does dynamically importing the module that declares the value instead of the barrel, which keeps the barrel from being an entry.

The warning is emitted only when the cycle keeps the optimization from folding at least one module. A build whose chunk graph has such a cycle but nothing to fold gets no warning.
