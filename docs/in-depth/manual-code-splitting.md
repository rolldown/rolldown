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

Manual groups can introduce a cycle between output files. A separate runtime chunk lets each file import the initialization helpers before it uses them. Keep that file when deploying. If grouping moves a module’s top-level work earlier than expected, run the affected entries and compare their output with [strict execution order](./automatic-code-splitting#respecting-execution-order-doesn-t-take-precedence). [Chunk group options](/reference/TypeAlias.CodeSplittingGroup)
