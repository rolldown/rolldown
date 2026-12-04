# Chunk Groups

Start with [automatic code splitting](./automatic-code-splitting). Add a group when you know which modules should ship together. For example, a Markdown parser that changes infrequently can keep its own cached file when the editor UI changes.

```ts [rolldown.config.ts]
import { defineConfig } from 'rolldown';

export default defineConfig({
  input: 'src/main.ts',
  output: {
    dir: 'dist',
    chunkFileNames: '[name]-[hash].js',
    codeSplitting: {
      groups: [{ name: 'markdown', test: /[\\/]node_modules[\\/]marked[\\/]/ }],
    },
  },
});
```

`test` matches resolved module IDs. `name` supplies the chunk name. The group determines which file contains the parser. If the main entry statically imports it, the browser still downloads that file at startup. Use a [dynamic import](/guide/code-splitting) at the editor boundary to delay the download.

## Match overlapping groups

If a module matches more than one group, the higher `priority` wins. Ties go to the earlier group. Unclaimed modules follow automatic splitting. Here's a group for dependencies used by at least two entries.

```ts
const shared = {
  name: 'shared-dependencies',
  test: /[\\/]node_modules[\\/]/,
  minShareCount: 2,
  minSize: 20_000,
};
```

Put `shared` in `output.codeSplitting.groups`. If matching modules total less than 20,000 bytes, this rule doesn’t create a group. They can join another matching group or go through automatic splitting. `maxSize` is a target in source bytes: a 60 kB module stays intact even in a group with a 40 kB target. Rolldown can also keep a chunk larger than the target if splitting it would put a new chunk below `minSize`.

## Group by entry

Enable `entriesAware: true` on a group when grouping all matching dependencies would make one entry download modules used only by another. Rolldown subdivides the group according to which entries reach each module. Use the [build report](./build-report) to check the resulting entry and dynamic chunks.

## Group only startup dependencies

Use the `$initial` tag to match modules reachable through static imports from a user-defined entry. Combine it with `test` to keep dependencies used only by lazy routes out of a startup group.

```js
const startup = {
  name: 'startup-dependencies',
  tags: ['$initial'],
  test: /[\\/]node_modules[\\/]/,
};
```

Add this group to `output.codeSplitting.groups`. A dependency shared by an initial screen and a lazy route still qualifies because the initial screen needs it.

## Why is an unmatched module in the group?

Suppose `marked` imports a helper from another package. By default a group also captures dependencies of the matched modules, recursively. The helper can land in the `markdown` chunk even though its path never matched `test`.

Set `includeDependenciesRecursively: false` to capture just the matching modules. A dependency left in an entry chunk may then need an extra export so the manual chunk can import it. This requires `preserveEntrySignatures: 'allow-extension'` or `false`. Rolldown selects `'allow-extension'` if you leave the setting unspecified. Check the generated exports before using this in a published library.

## Why is there a runtime chunk?

Manual groups can introduce a cycle between output files. A separate runtime chunk lets each file import the initialization helpers before it uses them. Keep that file when deploying. If grouping moves a module’s top-level work earlier than expected, run the affected entries and compare their output with [strict execution order](./automatic-code-splitting#respecting-execution-order-doesn-t-take-precedence). [Chunk group options](/reference/TypeAlias.CodeSplittingGroup)
