# Top-Level Await

A top-level `await` makes the module’s importers wait.
Combining several modules into one chunk can change when independent async work starts.

## When do sibling modules start?

In these files, `await Promise.resolve()` gives the module loader a chance to start another module.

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

In the source run, both `Start` messages appear before either `Finish`.
The single bundled chunk prints `Finish settings` before `Start translations` because it runs the awaits in sequence.
The `Ready` message comes last in both runs.
If the first module waits for work that only the second can start, the bundled entry can stop before it prints `Ready`.

<span id="start-independent-requests-together"></span>

See [how to start independent requests together](/guide/code-splitting#start-independent-requests-together) when the operations need to overlap.

<span id="support-a-commonjs-caller"></span>

When the bundled module graph contains top-level `await`, use ES module output.
A synchronous `require()` of a bundled module with top-level `await`, even through a dependency, is a build error.
To ship CommonJS, [put asynchronous setup in a function the caller awaits](/guide/code-splitting#support-a-commonjs-caller).

With a [top-level `await import()` inside a manual code splitting group](./manual-code-splitting.md#why-does-a-top-level-await-import-inside-a-group-never-finish), two chunks can wait on each other unless `strictExecutionOrder: true` is enabled.
