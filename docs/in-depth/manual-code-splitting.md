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

`test` matches resolved module IDs. `name` supplies the chunk name. A group changes where bytes live. To postpone loading the parser until the editor opens, the app still needs a dynamic import boundary.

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

Put `shared` in `output.codeSplitting.groups`. A group below `minSize` can fall back to automatic splitting. `maxSize` is a target in source bytes. A module stays intact even when it alone exceeds the target, and `minSize` can prevent a further split.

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

## Account for dependencies and side effects

Groups include matched modules’ dependencies recursively by default, so a chunk can contain a module that did not match `test`. Disabling `includeDependenciesRecursively` gives finer control but increases the chance of cycles between chunks. It requires compatible [entry signatures](/reference/InputOptions.preserveEntrySignatures).

Rolldown can emit a separate runtime chunk so initialization helpers are available before grouped modules run. If a dependency performs work when imported, changing the group can change when that work runs. Check startup behavior and use [strict execution order](/reference/OutputOptions.strictExecutionOrder) where needed. [Chunk group options](/reference/TypeAlias.CodeSplittingGroup)
