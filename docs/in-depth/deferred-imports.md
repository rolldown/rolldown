# Deferred Imports

Deferred imports let the runtime load a module before running its top-level code.

<span id="load-a-chunk-before-evaluating-it"></span>

See the [`import defer` and `import.defer()` examples](/guide/code-splitting#load-code-before-evaluating-it).

## What if the target is external?

In ES module output, a deferred import of an external dependency keeps its deferred-import syntax. The consuming runtime must support that syntax. For a bundled dependency, Rolldown can implement deferred evaluation itself.

## When does Rolldown fall back to eager imports?

[`experimental.importDefer`](/reference/InputOptions.experimental#importdefer) is off by default.
If the build cannot preserve deferral, Rolldown warns and lowers deferred imports to ordinary imports.
One such case is a chunk group with [`includeDependenciesRecursively: false`](/reference/TypeAlias.CodeSplittingGroup#includedependenciesrecursively).
See [supported build configurations](/reference/InputOptions.experimental#importdefer).
