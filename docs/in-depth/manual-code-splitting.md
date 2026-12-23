# Chunk Groups

For a working config, see [Put a dependency in its own chunk](/guide/code-splitting#put-a-dependency-in-its-own-chunk).
A chunk group selects modules to put in their own chunks. Putting a rarely changed dependency in its own chunk can give it a stable filename across releases. Import the dependency from a feature that loads on demand to delay downloading the chunk.

- <span id="match-overlapping-groups"></span>[Choose which group wins](/guide/code-splitting#match-overlapping-groups)
- <span id="set-sharing-and-size-thresholds"></span>[Set sharing and size thresholds](/guide/code-splitting#set-sharing-and-size-thresholds)
- <span id="group-by-entry"></span>[Group by entry](/guide/code-splitting#group-by-entry)
- <span id="group-only-startup-dependencies"></span>[Group only startup dependencies](/guide/code-splitting#group-only-startup-dependencies)

## Why is an unmatched module in the group?

By default, a group includes the dependencies of matched modules recursively.
If a group matches `marked` and `marked` imports a helper from another package, the helper can land in the group’s chunk without matching [`test`](/reference/TypeAlias.CodeSplittingGroup#test).

Set [`includeDependenciesRecursively: false`](/reference/TypeAlias.CodeSplittingGroup#includedependenciesrecursively) to capture only matching modules.
A dependency left in an entry chunk may need an extra export so the manual chunk can import it.
Non-recursive groups support [`preserveEntrySignatures`](/reference/InputOptions.preserveEntrySignatures) `false` and `'allow-extension'`. If you omit it, Rolldown warns and uses `'allow-extension'`.
To use `'strict'`, enable [`strictExecutionOrder`](/reference/OutputOptions.strictExecutionOrder). Rolldown rejects `'exports-only'` with non-recursive groups.
Check the generated exports before using this in a published library.

## Why is there a runtime chunk?

Manual groups can introduce a cycle between output files. A separate runtime chunk lets each file import the initialization helpers before it uses them. Keep that file when deploying.

Rolldown puts its runtime code in another chunk when it can, and otherwise in a `rolldown-runtime.js` chunk. With the default `chunkFileNames`, the file name also has a hash.

With `rolldown-runtime.js`, every chunk that uses runtime code loads that file before it runs. This only covers chunks that use runtime code themselves. When two chunks import each other, one of them runs first. If it calls a function of the other chunk, and that function uses runtime code, the runtime code may not have run yet. This fails with an error like `__require is not a function`. The same can happen when one of the two chunks holds the runtime code. Without `strictExecutionOrder`, Rolldown doesn't promise an execution order between chunks that import each other. Enable [`strictExecutionOrder`](/reference/OutputOptions.strictExecutionOrder) if your chunks import each other.

If grouping moves a module’s top-level work earlier than expected, run the affected entries and compare their output with [strict execution order](./automatic-code-splitting#respecting-execution-order-doesn-t-take-precedence). [Chunk group options](/reference/TypeAlias.CodeSplittingGroup)

## Why does a top-level `await import()` inside a group never finish?

A circular wait can happen when a group contains a module with a top-level `await import()`.
This occurs when the dynamically imported module stays outside the group, yet needs code from the group chunk.
The two chunks wait on each other, and the program never finishes.

For example:

```js
// main.js
import { dep } from './dep.js';
const { lazy } = await import('./lazy.js');
console.log('main', dep.name, lazy);

// dep.js
export const dep = { name: 'dep' };

// lazy.js
import { dep } from './dep.js';
export const lazy = 'lazy:' + dep.name;
```

With this group configuration:

```js [rolldown.config.js]
export default {
  input: 'main.js',
  output: {
    format: 'esm',
    codeSplitting: {
      groups: [{ name: 'app', test: /main\.js|dep\.js/ }],
    },
  },
};
```

Rolldown puts `main.js` and `dep.js` into the `app` chunk, while `lazy.js` stays in its own chunk.
Because `lazy.js` needs `dep`, its chunk statically imports the `app` chunk.
At runtime, the `app` chunk pauses at its top-level `await import()`.
Meanwhile, the `lazy` chunk waits for the `app` chunk to finish evaluating.
Neither chunk finishes.
In Node.js, the process exits with code 13 and prints `Detected unsettled top-level await`.

Set [`strictExecutionOrder: true`](/reference/OutputOptions.strictExecutionOrder) to fix this.
With `strictExecutionOrder: true`, the group chunk finishes evaluating before the dynamic import runs, so both chunks complete.
