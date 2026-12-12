import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
// `x` is ambiguous between `left.js` and `right.js`, so it is not an export.
assert.deepStrictEqual(Object.keys(require('./dist/main.js')), ['a']);
