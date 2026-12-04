# Chunk Groups

Automatic splitting groups modules by which entries reach them, so code that changes often can share a file with a dependency that rarely changes.
A separate group can keep the dependency’s filename stable between releases.
A dynamic import can delay loading that chunk until the user needs it.

- <span id="match-overlapping-groups"></span>[Choose which group wins](/guide/code-splitting#match-overlapping-groups)
- <span id="set-sharing-and-size-thresholds"></span>[Set sharing and size thresholds](/guide/code-splitting#set-sharing-and-size-thresholds)
- <span id="group-by-entry"></span>[Group by entry](/guide/code-splitting#group-by-entry)
- <span id="group-only-startup-dependencies"></span>[Group only startup dependencies](/guide/code-splitting#group-only-startup-dependencies)

## Why is an unmatched module in the group?

By default, a group includes the dependencies of matched modules recursively.
If `marked` imports a helper from another package, the helper can land in the `markdown` chunk without matching [`test`](/reference/TypeAlias.CodeSplittingGroup#test).

Set [`includeDependenciesRecursively: false`](/reference/TypeAlias.CodeSplittingGroup#includedependenciesrecursively) to capture only matching modules.
A dependency left in an entry chunk may need an extra export so the manual chunk can import it.
Rolldown can shorten internal export names in non-entry chunks, while preserving public names at entries whose signatures it keeps.
Adding an export to an entry requires [`preserveEntrySignatures: 'allow-extension'`](/reference/InputOptions.preserveEntrySignatures) or `false`.
Rolldown selects `'allow-extension'` if you leave the setting unspecified.
Check the generated exports before using this in a published library.

## Why is there a runtime chunk?

Manual groups can introduce a cycle between output files. A separate runtime chunk lets each file import the initialization helpers before it uses them. Keep that file when deploying. If grouping moves a module’s top-level work earlier than expected, run the affected entries and compare their output with [strict execution order](./automatic-code-splitting#respecting-execution-order-doesn-t-take-precedence). [Chunk group options](/reference/TypeAlias.CodeSplittingGroup)
