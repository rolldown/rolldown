# Top-Level Await

A top-level `await` makes the module’s importers wait. It can also change when independent work starts once Rolldown combines several modules in a chunk.

## When do sibling modules start?

Try these three files. The resolved promise is enough to give the module loader a chance to start another module.

```js [settings.mjs]
console.log('Start settings');
await Promise.resolve();
console.log('Finish settings');
```

```js [translations.mjs]
console.log('Start translations');
await Promise.resolve();
console.log('Finish translations');
```

```js [main.mjs]
import './settings.mjs';
import './translations.mjs';

console.log('Ready');
```

```sh
node main.mjs
npx rolldown main.mjs --file dist/main.mjs
node dist/main.mjs
```

In the source run, both `Start` messages appear before either `Finish` message. In the single bundled chunk, `Finish settings` can appear before `Start translations`. The `Ready` message comes last in both runs. If those promises represented network requests, the second request could start later after bundling.

## Start independent requests together

When two requests should overlap, start them together explicitly.

```js
const [settings, translations] = await Promise.all([
  fetch('/settings.json').then((response) => response.json()),
  fetch('/translations.json').then((response) => response.json()),
]);
```

## Support a CommonJS caller

Use ES module output for a graph containing top-level `await`. A synchronous `require()` of a bundled module with top-level `await`, even through a dependency, is a build error. For a library that must also support CommonJS, move asynchronous initialization into an exported async function and let the caller await it.
