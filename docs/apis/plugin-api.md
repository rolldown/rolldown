# Plugin API

## Overview

Rolldown's plugin interface is almost fully compatible with Rollup's (detailed tracking [here](https://github.com/rolldown/rolldown/issues/819)), so if you have written a Rollup plugin before, you already know how to write a Rolldown plugin!

A Rolldown plugin is an object that satisfies the [plugin interface](#plugin-interface) described below.
A plugin should be distributed as a package which exports a function that can be called with plugin specific options and returns such an object.

Plugins allow you to customize Rolldown's behavior by, for example, transpiling code before bundling, or shimming a built-in module that is not available.

<!-- TODO: add a link to a guide on how to use plugins & how to find plugins -->

### Example

The following example shows a Rolldown plugin that intercepts import requests to `virtual:example` and returns a custom content for it.

::: code-group

```js [rolldown-plugin-example.js]
const id = 'virtual:example';
const resolvedId = '\0' + id;

export default function examplePlugin() {
  return {
    name: 'example-plugin', // this name will show up in logs and errors
    resolveId(source) {
      if (source === id) {
        // this signals to Rolldown that this import should resolve to a module named `\0virtual:example`
        return resolvedId;
      }
      return null; // other ids should be handled as usual
    },
    load(id) {
      if (id === resolvedId) {
        // the source code for `\0virtual:example`
        return `export default 'Hello from ${id}';`;
      }
      return null; // other ids should be handled as usual
    },
  };
}
```

```js [rolldown.config.js]
import { defineConfig } from 'rolldown';
import examplePlugin from './rolldown-plugin-example.js';

export default defineConfig({
  plugins: [examplePlugin()],
});
```

:::

::: warning Hook Filters

This example plugin does not use [Hook Filters](/apis/plugin-api/hook-filters) for simplicity.
To improve performance, it is recommended to use them when possible.

:::

## Conventions

- Plugins should have a clear name with `rolldown-plugin-` prefix.
- Include `rolldown-plugin` keyword in the package.json `keywords` field.
- Make sure your plugin outputs correct source mappings if appropriate.
- If your plugin uses [virtual modules](#virtual-modules), follow the [Virtual Modules Convention](#virtual-modules).
- (recommended) Plugins should be tested.
- (recommended) Plugins should be documented in English.

<!-- TODO: add a guide how to test a plugin -->

### Virtual Modules Convention {#virtual-modules}

Virtual modules are a useful scheme that allows you to pass build time information or helper functions to source files using normal ESM import syntax. A virtual module is a module that does not exist on the file system and is instead resolved and provided by a plugin, as shown in the [example above](#example).

Once such a plugin is registered, the virtual module can be imported in JavaScript through its user-facing id:

```js
import msg from 'virtual:example';

console.log(msg);
```

Virtual modules in Rolldown are prefixed with `virtual:` for the user-facing path by convention. If possible the plugin name should be used as a namespace to avoid collisions with other plugins in the ecosystem. For example, a `rolldown-plugin-posts` could ask users to import a `virtual:posts` or `virtual:posts/helpers` virtual module to get build time information. Internally, plugins that use virtual modules should prefix the module ID with `\0` while resolving the id, a convention from the Rollup ecosystem. This prevents other plugins from trying to process the id (like node resolution), and core features like sourcemaps can use this info to differentiate between virtual modules and regular files.

Note that modules directly derived from a real file, as in the case of a script module in a Single File Component (like a `.vue` or `.svelte` SFC), don't need to follow this convention. SFCs generally generate a set of submodules when processed, but the code in these can be mapped back to the filesystem. Using `\0` for these submodules would prevent sourcemaps from working correctly.

## Plugin Interface

The [`Plugin`](/reference/Interface.Plugin) interface has a required `name` property and multiple optional properties and hooks.

Hooks are methods defined on the plugin that can be used to interact with the build process. They are called at various stages of the build. Hooks can affect how a build is run, provide information about a build, or modify a build once complete. There are different kinds of hooks:

- `async`: The hook may also return a Promise resolving to the same type of value; otherwise, the hook is marked as `sync`.
- `first`: If several plugins implement this hook, the hooks are run sequentially until a hook returns a value other than `null` or `undefined`.
- `sequential`: If several plugins implement this hook, all of them will be run in the specified plugin order. If a hook is `async`, subsequent hooks of this kind will wait until the current hook is resolved.
- `parallel`: If several plugins implement this hook, all of them will be run in the specified plugin order. If a hook is `async`, subsequent hooks of this kind will be run in parallel and not wait for the current hook.

Instead of a method, hooks can also be objects with a `handler` property. In this case, the `handler` property is the actual hook method. This allows you to provide additional optional properties to control the behavior of the hook. See the [`ObjectHook`](/reference/TypeAlias.ObjectHook) type for more information.

There are two types of hooks: [build hooks](#build-hooks) and [output generation hooks](#output-generation-hooks).

### Build Hooks

Build hooks are run during the build phase. They are mainly concerned with locating, providing and transforming input files before they are processed by Rolldown.

The first hook of the build phase is [`options`](/reference/Interface.Plugin#options), the last one is always [`buildEnd`](/reference/Interface.Plugin#buildend). If there is a build error, [`closeBundle`](/reference/Interface.Plugin#closebundle) will be called after that.

```dot+hooks-graph
# styles
sequential: fillcolor="#ffe8cc", dark$fillcolor="#9d4f1a"
parallel: fillcolor="#ffcccc", dark$fillcolor="#8a2a2a"
first: fillcolor="#fff4cc", dark$fillcolor="#9d7a1a"
internal: fillcolor="#f0f0f0", dark$fillcolor="#3a3a3a"
sync: color="#3c3c43", dark$color="#dfdfd6"
async: color="#ff7e17", dark$color="#cc5f1a", penwidth=1

# nodes
watchChange(/reference/Interface.Plugin#watchchange): parallel, async
closeWatcher(/reference/Interface.Plugin#closewatcher): parallel, async
options(/reference/Interface.Plugin#options): sequential, async
outputOptions(/reference/Interface.Plugin#outputoptions): sequential, sync
buildStart(/reference/Interface.Plugin#buildstart): parallel, async
resolveId(/reference/Interface.Plugin#resolveid): first, async
load(/reference/Interface.Plugin#load): first, async
transform(/reference/Interface.Plugin#transform): sequential, async
moduleParsed(/reference/Interface.Plugin#moduleparsed): parallel, async
internalTransform: internal
resolveDynamicImport(/reference/Interface.Plugin#resolvedynamicimport): first, async
buildEnd(/reference/Interface.Plugin#buildend): parallel, async

# edges
options -> outputOptions
outputOptions -> buildStart
buildStart -> resolveId: each entry
resolveId .-> buildEnd: external
resolveId -> load: non-external
load -> transform
transform -> internalTransform
internalTransform -> moduleParsed
moduleParsed .-> buildEnd: no imports
moduleParsed -> resolveDynamicImport: each import()
resolveDynamicImport -> load: non-external
moduleParsed -> resolveId: each import
resolveDynamicImport .-> buildEnd: external
resolveDynamicImport -> resolveId: unresolved
```

Note that `internalTransform` in the graph above is not a plugin hook, it is the step where Rolldown transforms non-JS code to JS.

Additionally, in watch mode the [`watchChange`](/reference/Interface.Plugin#watchchange) hook can be triggered at any time to notify a new run will be triggered once the current run has generated its outputs. Also, when watcher closes, the [`closeWatcher`](/reference/Interface.Plugin#closewatcher) hook will be triggered.

::: warning Unsupported Hooks

The following Build Hooks are supported by Rollup, but not by Rolldown:

- `shouldTransformCachedModule` ([#4389](https://github.com/rolldown/rolldown/issues/4389))

:::

### Output Generation Hooks

Output generation hooks can provide information about a generated bundle and modify a build once complete. Plugins that only use output generation hooks can also be passed in via the output options and therefore run only for certain outputs.

The first hook of the output generation phase is [`renderStart`](/reference/Interface.Plugin#renderstart), the last one is either [`generateBundle`](/reference/Interface.Plugin#generatebundle) if the output was successfully generated via [`bundle.generate(...)`](/reference/Interface.RolldownBuild#generate), [`writeBundle`](/reference/Interface.Plugin#writebundle) if the output was successfully generated via [`bundle.write(...)`](/reference/Interface.RolldownBuild#write), or [`renderError`](/reference/Interface.Plugin#rendererror) if an error occurred at any time during the output generation.

Additionally, [`closeBundle`](/reference/Interface.Plugin#closebundle) can be called as the very last hook, but it is the responsibility of the User to manually call [`bundle.close()`](/reference/Interface.RolldownBuild#close) to trigger this. The CLI will always make sure this is the case.

`renderBundle` runs once per output, after `renderChunk` has finished for every chunk.

```dot+hooks-graph
# config
margin=150,0

# styles
sequential: fillcolor="#ffe8cc", dark$fillcolor="#9d4f1a"
parallel: fillcolor="#ffcccc", dark$fillcolor="#8a2a2a"
first: fillcolor="#fff4cc", dark$fillcolor="#9d7a1a"
internal: fillcolor="#f0f0f0", dark$fillcolor="#3a3a3a"
sync: color="#3c3c43", dark$color="#dfdfd6"
async: color="#ff7e17", dark$color="#cc5f1a", penwidth=1
!option: fillcolor="transparent"
!invisible: label="", shape=circle, fixedsize=true, width=0.2, height=0.2, style=filled, fillcolor="#ffffff"

# nodes
renderStart(/reference/Interface.Plugin#renderstart): parallel, async
resolveFileUrl(/reference/Interface.Plugin#resolvefileurl): first, sync
banner(/reference/Interface.Plugin#banner): sequential, async
footer(/reference/Interface.Plugin#footer): sequential, async
intro(/reference/Interface.Plugin#intro): sequential, async
outro(/reference/Interface.Plugin#outro): sequential, async
renderChunk(/reference/Interface.Plugin#renderchunk): sequential, async
renderBundle(/reference/Interface.Plugin#renderbundle): sequential, async
minify: internal
postBanner: option, async
postFooter: option, async
augmentChunkHash(/reference/Interface.Plugin#augmentchunkhash): sequential, sync
generateBundle(/reference/Interface.Plugin#generatebundle): sequential, async
writeBundle(/reference/Interface.Plugin#writebundle): parallel, async
renderError(/reference/Interface.Plugin#rendererror): parallel, async
closeBundle(/reference/Interface.Plugin#closebundle): parallel, async
beforeImportMeta: invisible
beforeAddons: invisible
afterAddons: invisible

# groups
Render each chunk: beforeAddons, banner, footer, intro, outro, afterAddons, renderChunk
Finalize each chunk: minify, augmentChunkHash, postBanner, postFooter

# edges
renderStart -> beforeImportMeta
beforeImportMeta -> resolveFileUrl: per file URL reference
resolveFileUrl -> beforeImportMeta
beforeImportMeta -> beforeAddons
generateBundle -> writeBundle
writeBundle .-> closeBundle
beforeAddons -> banner
beforeAddons -> footer
beforeAddons -> intro
beforeAddons -> outro
banner -> afterAddons
footer -> afterAddons
intro -> afterAddons
outro -> afterAddons
afterAddons -> renderChunk
renderChunk -> renderBundle: after all chunks
renderBundle -> minify
minify -> augmentChunkHash
augmentChunkHash -> postBanner
augmentChunkHash -> postFooter
postBanner -> generateBundle
postFooter -> generateBundle
renderError .-> closeBundle
```

Note that `minify` in the graph above is not a plugin hook and is the step where Rolldown runs the minifier. Also note that `postBanner` and `postFooter` are not plugin hooks, these are output options and do not have corresponding hooks, unlike `banner` and `footer`.

::: warning Unsupported Hooks

The following Output Generation Hooks are supported by Rollup, but not by Rolldown:

- `resolveImportMeta` ([#1010](https://github.com/rolldown/rolldown/issues/1010))
- `renderDynamicImport` ([#4532](https://github.com/rolldown/rolldown/issues/4532))

:::

## Plugin Context

A number of utility functions and informational bits can be accessed from within most hooks via `this`. See the [`PluginContext`](/reference/Interface.PluginContext) type for more information.

## Supporting TypeScript and JSX

To achieve optimal performance, Rolldown runs the internal transform which transforms TypeScript and JSX to JavaScript after the [`transform`](/reference/Interface.Plugin#transform) hooks are called. This means the plugins using `transform` hook need to support TypeScript and JSX. Basically, there are two ways to achieve this.

### Handling TypeScript and JSX Syntax

[`this.parse`](/reference/Interface.PluginContext#parse) supports parsing TypeScript and JSX by passing the `lang` option. This should allow the plugin to process TypeScript and JSX easily.

Rolldown doesn't print a changed AST back to code. Instead, edit the source at the `start` and `end` of the nodes, and return the [`RolldownMagicString`](/in-depth/native-magic-string) as `code`. Rolldown then generates the source map from the edits.

For example, this plugin removes `debugger` statements from `.ts` and `.tsx` files:

```js
import { RolldownMagicString } from 'rolldown';
import { Visitor } from 'rolldown/utils';

export default function removeDebugger() {
  return {
    name: 'remove-debugger',
    transform: {
      filter: { id: /\.tsx?$/, code: 'debugger' },
      handler(code, id) {
        const ast = this.parse(code, { lang: id.endsWith('x') ? 'tsx' : 'ts' });
        const s = new RolldownMagicString(code);
        new Visitor({
          DebuggerStatement(node) {
            // Leave a `;`, because `if (x) debugger;` still needs a statement.
            s.update(node.start, node.end, ';');
          },
        }).visit(ast);
        return { code: s };
      },
    },
  };
}
```

### Transforming TypeScript and JSX beforehand

If processing TypeScript and JSX AST is not an option, you can still transform them to JavaScript by using the `transform` function exposed from `rolldown/utils`. Note that this has an additional overhead.

## Notable Differences from Rollup

While Rolldown's plugin interface is largely compatible with Rollup's, there are some important behavioral differences to be aware of:

### Output Generation Handling

In Rollup, all outputs are generated together in a single process. However, Rolldown handles each output generation separately. This means that if you have multiple output configurations, Rolldown will process each output independently, which can affect how certain plugins behave, especially those that maintain state across the entire build process.

These are the concrete differences:

- [`outputOptions`](/reference/Interface.FunctionPluginHooks#outputoptions) hook is called **before** the build hooks in Rolldown, whereas Rollup calls them **after** the build hooks
- Build hooks are called for each output separately, whereas Rollup calls them once for all outputs
- [`closeBundle`](/reference/Interface.FunctionPluginHooks#closebundle) hook is called **only** when you called [`generate()`](/reference/Interface.RolldownBuild#generate) or [`write()`](/reference/Interface.RolldownBuild#write) at least once, whereas Rollup calls it regardless of whether you called `generate()` or `write()`

### Watch Mode Hook Behavior

In Rollup, the [`options`](/reference/Interface.Plugin#options) hook is called on every rebuild in watch mode. In Rolldown, the `options` hook is only called once when the watcher is created, and is not called again on subsequent rebuilds.

### Sequential Hook Execution

In Rollup, certain hooks like [`writeBundle`](/reference/Interface.FunctionPluginHooks#writebundle) are "parallel" by default, meaning they run concurrently across multiple plugins. This requires plugins to explicitly set `sequential: true` if they need their hooks to run one after another.

In Rolldown, the [`writeBundle`](/reference/Interface.FunctionPluginHooks#writebundle) hook is already sequential by default, so plugins do not need to specify `sequential: true` for this hook.

### Sourcemap Validation

Rollup does not check a plugin's sourcemap against its own `sources` and `names`. A mapping that points at a missing source is dropped. A mapping that points at a missing name is kept without the name. Rolldown checks every index while converting the map to the internal representation. So an invalid map that Rollup accepts can fail the build here. For example:

```
Failed to convert json sourcemap to struct
Reference to non-existing source at position 1
```

### Import Attributes

Rollup 4 passes import attributes to plugin hooks. Rolldown only does this when `experimental.importAttributes` is on, and then follows Rollup 5. The option is off by default, so hooks get `{}` and the attributes that `resolveId` returns are ignored. See [Import Attributes](/in-depth/import-attributes).
