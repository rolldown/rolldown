# Top-Level Await

A module with top-level `await` waits for a value before its importers run. Use ES module output for this graph. Requiring a module that depends on top-level `await` is a build error.

```js [src/settings.js]
export const settings = await fetch('/settings.json').then((response) => response.json());
```

```js [src/main.js]
import { settings } from './settings.js';

document.title = settings.title;
```

## Start independent work together

Native ES modules can start independent async dependencies concurrently. When Rolldown combines those modules into the same chunk, their top-level awaits can execute in sequence. Express required concurrency directly at the point where the work starts.

```js
const [settings, translations] = await Promise.all([
  fetch('/settings.json').then((response) => response.json()),
  fetch('/translations.json').then((response) => response.json()),
]);
```

Both requests now start before either result is awaited. If an entry must also support CommonJS, move asynchronous initialization into an exported async function and have the caller await it.
