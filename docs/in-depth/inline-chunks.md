# Inline Chunks

Rolldown can copy small [common chunks](./automatic-code-splitting.md#common-chunks) into the files that use them.
The common code then loads in the same request as the importing file.
A shared runtime gives the copies the same module state and exports.

## Usage

```js [rolldown.config.mjs]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: ['src/a.js', 'src/b.js', 'src/c.js'],
  preserveEntrySignatures: false,
  output: {
    dir: 'dist',
    format: 'es',
    codeSplitting: {
      inlineChunks: {
        maxSize: 10 * 1024,
      },
    },
  },
});
```

This example inlines eligible common chunks under 10 KiB.

[`maxSize`](/reference/TypeAlias.InlineChunksOptions#maxsize) applies to the sum of a common chunk's module sizes before rendering and minification.
Rolldown uses `declaredModuleSize` if a `load` or `transform` hook returns it for the module.
Otherwise, Rolldown counts the UTF-8 bytes in the transformed source.
The default `0` disables inlining.
Use `Infinity` to remove the size limit.

::: tip
The [Configure Inline Chunks prompt](/prompts/inline-chunks) asks a coding agent to build your project at several `maxSize` values and pick a value from the measurements.
:::

Configured entries, plugin-emitted entries and manual chunks are never inlined.
A common chunk [loaded with `import()`](#modules-loaded-with-import) can also be inlined.
An [`exclude`](/reference/TypeAlias.InlineChunksOptions#exclude) match for any module keeps its entire common chunk separate.

When `maxSize` is greater than `0`, the build fails unless all of these conditions hold.

- ESM output ([`output.format: 'es'`](/reference/OutputOptions.format)).
- [`preserveEntrySignatures`](/reference/InputOptions.preserveEntrySignatures) explicitly set to `false`, which lets Rolldown remove unused entry exports, or to `'exports-only'`, which keeps them.
- [`output.preserveModules`](/reference/OutputOptions.preserveModules) and `experimental.onDemandWrapping` both off.

Inlining turns on [`strictExecutionOrder`](/reference/OutputOptions.strictExecutionOrder) when you leave it unset.
An explicit `false` selects the restricted mode described under [Without strict execution order](#without-strict-execution-order).

::: info Extra files from strict execution order
`strictExecutionOrder` can add files, whether or not inlining is on.
When another chunk imports an entry's chunk, the entry becomes a small facade file and its code moves to a separate chunk.
For configured and plugin-emitted entries, inlining never removes that chunk.
The Rolldown runtime can also get its own file.
A build can therefore have more files and more initial requests than with `strictExecutionOrder` off.
The Rolldown team is working on reducing these extra files in `strictExecutionOrder`.
:::

While inlining is on, Rolldown never merges the runtime into another chunk, even in a build where `strictExecutionOrder` alone would.

Under strict execution order, a static import cycle that reaches a module with top-level `await` can get stuck during initialization. [#9548](https://github.com/rolldown/rolldown/issues/9548)

With `'exports-only'`, a common chunk keeps its own file if an entry exports a binding declared in it, so `false` lets Rolldown inline more chunks.
React Router framework mode uses `'exports-only'`, which works with inlining.

## Migration

Rename `output.codeSplitting.experimentalInlineCommonChunks` to `output.codeSplitting.inlineChunks`.

If you set both names to objects, Rolldown uses the entire `inlineChunks` object and prints this warning.

> `output.codeSplitting.experimentalInlineCommonChunks` option is ignored because `output.codeSplitting.inlineChunks` is set.

If you set the old option and leave `inlineChunks` undefined, Rolldown uses the old object and prints this warning.

> `output.codeSplitting.experimentalInlineCommonChunks` is deprecated. Use `output.codeSplitting.inlineChunks`.

## How it works

Automatic code splitting follows two rules inherited from Rollup's output model:

1. A module's code appears in only one output chunk.
2. An entry only loads application modules that are reachable from that entry.

Entries A, B and C from [Usage](#usage) all import the same large library.
A and B also import a small helper with a counter:

::: code-group

```js [src/a.js and src/b.js]
import './library.js';
import { inc } from './helper.js';

console.log(inc());
```

```js [src/c.js]
import './library.js';
```

```js [src/helper.js]
console.log('helper initialized');
let count = 0;
export function inc() {
  return ++count;
}
```

:::

The library and helper go into different common chunks because they have different sets of importing entries, regardless of size. Dynamic import targets count as entries too, so the same situation arises between lazy routes.

[Manual code splitting](./manual-code-splitting.md) could merge them, but then C would load the helper. Inlining copies the helper into A and B. With the helper below `maxSize` and the library above it:

```dot
digraph {
    bgcolor="transparent";
    rankdir=TB;
    node [shape=box, style="filled,rounded", fontname="Arial", fontsize=12, margin="0.2,0.1", color="${#3c3c43|#dfdfd6}", fontcolor="${#3c3c43|#dfdfd6}"];
    edge [color="${#3c3c43|#dfdfd6}"];

    subgraph cluster_before {
        label="Separate common chunks";
        fontname="Arial";
        fontcolor="${#3c3c43|#dfdfd6}";
        color="${#3c3c43|#dfdfd6}";
        a [label="A", fillcolor="${#fff0e0|#4a2a0a}"];
        b [label="B", fillcolor="${#fff0e0|#4a2a0a}"];
        c [label="C", fillcolor="${#fff0e0|#4a2a0a}"];
        helper [label="helper", fillcolor="${#dcfce7|#14532d}"];
        library [label="library", fillcolor="${#dbeafe|#1e3a5f}"];
        a -> helper;
        b -> helper;
        { a b c } -> library;
    }

    subgraph cluster_after {
        label="Helper inlined";
        fontname="Arial";
        fontcolor="${#3c3c43|#dfdfd6}";
        color="${#3c3c43|#dfdfd6}";
        a_inline [label="A + helper", fillcolor="${#fff0e0|#4a2a0a}"];
        b_inline [label="B + helper", fillcolor="${#fff0e0|#4a2a0a}"];
        c_inline [label="C", fillcolor="${#fff0e0|#4a2a0a}"];
        library_inline [label="library", fillcolor="${#dbeafe|#1e3a5f}"];
        { a_inline b_inline c_inline } -> library_inline;
    }
}
```

The diagram omits the shared runtime.

### Sharing state between copies

Loading A and then B in the same JavaScript environment produces:

```text
helper initialized
1
2
```

Pasting the helper's body into both files would create two counters, both starting at `0`. Each file would log `helper initialized` and `1`. Exported objects and functions would also have different identities.

Rolldown wraps the common chunk in a _factory_ function and registers each copy with a shared runtime. Both A and B contain this code (names simplified; library import and entry wrappers omitted):

<!-- prettier-ignore -->
```js
import {
  __share,
  __share_require,
  __share_export,
  __esmMin,
} from './rolldown-runtime.js';

__share('helper', (exports) => {
  let count;
  function inc() {
    return ++count;
  }
  const init_helper = __esmMin(() => {
    console.log('helper initialized');
    count = 0;
  });
  __share_export(exports, {
    inc: () => inc,
    init_helper: () => init_helper,
  });
});

const helper = __share_require('helper');
helper.init_helper();
console.log((0, helper.inc)());
```

| Runtime helper    | Behavior                                                                               |
| ----------------- | -------------------------------------------------------------------------------------- |
| `__share`         | Registers a factory without calling it. The first registration for an identifier wins. |
| `__share_require` | Runs the factory on first use and caches its exports object.                           |
| `__esmMin`        | Makes the module initializer run once.                                                 |
| `__share_export`  | Exposes exports through getters, preserving live bindings.                             |

A's call to `init_helper` initializes the shared `count`, and `inc()` returns `1`.
B gets the same functions, so its initializer does nothing and `inc()` returns `2`.

Separating registration from module initialization makes factories available before consumers run, while `strictExecutionOrder` controls when the module's top-level code executes.

All copies must import the same runtime chunk to share state.

### Loading and caching

| Loading scenario                                  | Separate helper chunk        | Helper inlined into A and B              |
| ------------------------------------------------- | ---------------------------- | ---------------------------------------- |
| Cold load of A                                    | Fetch the helper separately. | Fetch the helper inside A.               |
| Then load B                                       | Reuse the loaded helper.     | Fetch another copy inside B.             |
| Load an updated A; the unchanged helper is cached | Reuse the cached helper.     | Fetch the helper again inside the new A. |

Saving a request may justify duplicating a small helper.

With `maxSize: Infinity`, the same tradeoff applies to the large library shared by A, B and C: if it is eligible for inlining, loading all three entries transfers three copies of the library. The runtime also adds a shared file and execution overhead.

Several files can carry copies of a chunk that fits `maxSize`.
Rolldown keeps the chunk separate if the total source size of its copies beyond the first reaches [`maxDuplicatedSize`](/reference/TypeAlias.InlineChunksOptions#maxduplicatedsize).
That limit defaults to 50 KiB, and `Infinity` removes it.
Inlining does not guarantee fewer chunks or faster loading.
Compare initial loads and later navigation with and without inlining before choosing `maxSize` and `maxDuplicatedSize`.

## Optimizations

### Avoiding unnecessary copies

A and B each need a factory because either entry can load first. In the next example, both dynamically import `detail.js`, which also uses the helper. By the time either import starts, A or B has already registered the factory, so `detail.js` does not need another copy:

```dot
digraph {
    bgcolor="transparent";
    rankdir=TB;
    node [shape=box, style="filled,rounded", fontname="Arial", fontsize=12, margin="0.2,0.1", color="${#3c3c43|#dfdfd6}", fontcolor="${#3c3c43|#dfdfd6}"];
    edge [fontname="Arial", fontsize=10, color="${#3c3c43|#dfdfd6}", fontcolor="${#3c3c43|#dfdfd6}"];

    a [label="A + helper factory", fillcolor="${#fff0e0|#4a2a0a}"];
    b [label="B + helper factory", fillcolor="${#fff0e0|#4a2a0a}"];
    detail [label="detail.js\nuses the registered factory", fillcolor="${#dcfce7|#14532d}"];
    { rank=same; a; b; }
    a -> detail [label="import()"];
    b -> detail [label="import()"];
}
```

```js [detail.js]
import { __share_require } from './rolldown-runtime.js';

const helper = __share_require('helper');
helper.init_helper();
console.log((0, helper.inc)());
```

Rolldown omits a copy only when every known path from a configured or plugin-emitted entry supplies the factory first. An earlier static dependency can supply it too.

### Modules loaded with `import()`

A module can be imported statically by one entry and loaded with `import()` by another:

::: code-group

```js [src/a.js]
import { inc } from './helper.js';

console.log(inc());
```

```js [src/d.js]
button.onclick = () => import('./helper.js').then((helper) => helper.inc());
```

:::

The helper's code goes into a common chunk that both A and the `import()` load. When that chunk is inlined, A carries a copy of the helper, and the `import()` loads a file that registers the helper and exports nothing. The call site then reads the helper from the shared runtime (names simplified):

```js [d.js]
import { __share_require } from './rolldown-runtime.js';

button.onclick = () =>
  import('./helper.js')
    .then((n) => ((n = __share_require('helper')), n.init_helper(), n.helper_namespace))
    .then((helper) => helper.inc());
```

Whichever copy registers first is the one every caller uses, so the helper runs once and its namespace object is shared. A does not request the helper's file; D requests it only when the `import()` runs, even if A has already registered the helper. When every file that calls the `import()` already has the helper registered, Rolldown emits no file for it.

This applies when the `import()` target can merge into the common chunk.
A target that is also a configured or plugin-emitted entry keeps its own file.
If any bundled module uses top-level `await`, each bundled `import()` target keeps its own file.
If the target's code is in a common chunk, the target file re-exports its bindings.
The re-export keeps the common chunk separate.

### Keeping modules in the same scope

Rolldown wraps the whole common chunk in one factory, so its modules can refer to each other directly. A minifier can rename and inline code within that scope. References from outside the factory go through its exports object, which limits optimization across the boundary.

## Compatibility

### Chunk selection

A common chunk is not inlined, even below `maxSize`, if:

- It contains top-level await or statically depends on a module that does.
- It contains the target of an `import.defer()` call.
- It contains `import.meta` that remains after tree shaking, other than `import.meta.ROLLDOWN_FILE_URL_referenceId`.
- It contains an unresolved dynamic import or imports an external module.
- Another output chunk re-exports one of its bindings.
- It contains declaration modules or builtin `asset` or `copy` modules.

Direct `eval` and static cycles involving a chunk that is not inlined can also prevent inlining.

An eager entry and an entry that uses static `import defer` can share an inlined module.
The module evaluates once, when the eager entry loads or the deferred entry first reads an export, whichever comes first.

### Without strict execution order

An explicit [`strictExecutionOrder: false`](/reference/OutputOptions.strictExecutionOrder) keeps the option on but narrows which chunks qualify.
A factory runs when its first reader starts, after that reader's earlier imports and, unlike the file it replaces, after its later ones too.
Without strict order nothing wraps a module's top-level code, so a common chunk is inlined only when each of its modules is either wrapped (CommonJS, or ESM that is required) or has top-level statements that do no more than initialize the bindings it declares or imports, such as `const subject = new Subject()` or a bound import of a wrapped module.
Those run once, when the first reader starts, which is the reordering the non-strict chunk graph already allows between independent modules.
A statement that binds nothing, such as a bare `import './styles.css'`, a registration call or an `export * from`, runs for its effect alone and keeps the chunk a file.
Only a module's own statements count: a dependency outside the chunk still runs before the chunk's reader.
Chunks in any static import cycle stay files in this mode.

### Plugins

- An inlined module appears in the [`moduleIds`](/reference/Interface.RenderedChunk#moduleids) and [`modules`](/reference/Interface.RenderedChunk#modules) of every chunk containing a copy. CSS extraction and SSR manifest plugins must account for a module belonging to multiple chunks.

  ::: tip Vite
  Vite enables `build.cssCodeSplit` by default for app builds.
  With CSS splitting on, Vite puts an inlined common chunk's CSS in the stylesheet of each chunk that carries its code.
  The copies replace the common chunk's own stylesheet.
  Vite 8.4.1 and later count this CSS toward `maxSize`.

  Make sure your styles do not depend on rule order.
  A later copy of a shared rule can override an equally specific rule in an earlier stylesheet.
  Use a more specific selector for any rule that should override the shared style.

  If your styles depend on rule order, use `exclude` in `inlineChunks` to keep common chunks that contain styles separate.
  Match every style extension Vite handles, including preprocessor files.

  ```js
  exclude: /\.(css|scss|sass|less|styl|stylus|pcss|postcss|sss)(\?|$)/,
  ```

  :::

- Rolldown calls [`resolveFileUrl`](/reference/Interface.Plugin#resolvefileurl) once for each copy, with the `chunkId` and `relativePath` of the chunk that contains it.

- If a `renderChunk` or `resolveFileUrl` hook gives copies different values, the first registered copy determines the value for all consumers.
  Use [`exclude`](/reference/TypeAlias.InlineChunksOptions#exclude) for affected modules.

For more background, see the [design RFC](https://github.com/rolldown/rolldown/discussions/10693). Application results and bug reports are welcome in the [feedback issue](https://github.com/rolldown/rolldown/issues/11040).
