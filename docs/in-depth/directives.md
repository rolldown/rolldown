# Directives

A directive such as `'use client'` applies to the file or function where it appears. Bundling several modules into one file can erase an internal module boundary.

## Keep a client boundary

Make a client-facing module an entry if its consumers need to see the directive at the top of the output.

```js [src/client.js]
'use client';

export { Editor } from './Editor.js';
```

Rolldown keeps top-level directives on entry modules and when `output.preserveModules` retains the module boundary. Function-level directives stay with their function. If every file in an output needs the same directive, use `output.banner`, for example `banner: "'use client';"`. That applies to every chunk, including shared chunks.

## Emit strict mode

ES modules always run in strict mode. For CommonJS, IIFE, and UMD output, `output.strict` controls the generated `'use strict'` directive. `true` adds it to the output and `false` suppresses it. The default, `'auto'`, respects directives at retained module boundaries and in nested scopes where needed. [Strict mode options](/reference/OutputOptions.strict)
