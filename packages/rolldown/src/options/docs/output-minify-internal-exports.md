#### In-depth

For example, if you have the following code:

```js
// main.js
import './lib.js';

// lib.js
import('./dynamic.js');
export const importantValue = { answer: 42 };

// dynamic.js
import { importantValue } from './lib.js';
console.log(importantValue);
```

The output with `minifyInternalExports: false` will be:

```js
// main.js
import('./dynamic-CCJ-yTfk.js');
const importantValue = { answer: 42 };

export { importantValue };

// dynamic-CCJ-yTfk.js
import { importantValue } from './main.js';

console.log(importantValue);
```

On the other hand, the output with `minifyInternalExports: true` will be:

```js
// main.js
import('./dynamic-CCJ-yTfk.js');
const importantValue = { answer: 42 };

export { importantValue as t };

// dynamic-CCJ-yTfk.js
import { t as importantValue } from './main.js';

console.log(importantValue);
```

Even though it appears that setting this option to `true` makes the output larger, it actually makes it smaller if a minifier is used. In this case, `export { importantValue as t }` can become e.g., `export{t as e}` or even `export{t}`, while otherwise it would produce `export{ a as importantValue }` because a minifier usually will not change export signatures.

#### With `experimental.chunkImportMap`

By default, the names are handed out in order. Adding or removing one export of a chunk can rename the others, which changes every chunk that imports them.

With [`experimental.chunkImportMap`](/reference/InputOptions.experimental), each name comes from a hash of the export instead, so a chunk does not change when another export of a chunk it imports is added or removed. These names are up to 3 characters long in most cases, so the output is slightly larger.
