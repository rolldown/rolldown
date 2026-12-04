# Directives

A directive such as `'use client'` applies to the file or function where it appears. Bundling several modules into one file can erase an internal module boundary.

## Keep a client boundary {#other-directives}

Make a client-facing module an entry if its consumers need to see the directive at the top of the output.

```js [src/client.js]
'use client';

export { Editor } from './Editor.js';
```

Rolldown warns about module-level directives other than `'use strict'`, even when the output keeps the directive. Check the generated file when the framework needs the directive.
If Rolldown combines `src/client.js` with another entry that imports it, the directive can disappear. If that entry imports the file only for the re-export, even `output.preserveModules` can drop the file and its directive.

| Where the framework expects the directive | How to keep it there                                                                                        |
| ----------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| One public client entry                   | Put the directive at the top of that entry.                                                                 |
| Every chunk in one output                 | Set [`output.banner`](/reference/OutputOptions.banner) to `"'use client';"`. This also marks shared chunks. |

A directive inside a function stays with that function.

## Emit strict mode {#use-strict}

ES modules are always strict. For CommonJS, IIFE, and UMD output, the default [`output.strict: 'auto'`](/reference/OutputOptions.strict) preserves a strict directive on an entry or a preserved module, and retains a nested directive where the enclosing scope needs it. A top-level directive in a module merged with others can lose its original boundary. Set [`output.strict: true`](/reference/OutputOptions.strict) to emit a strict directive for the whole output or `false` to suppress the output-level directive.

Preserving the behavior of a top-level `'use strict'` directive when bundling modules can make the output larger.
