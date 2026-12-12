import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
// Only one branch of `index.cjs` runs, so `a` is not ambiguous.
assert.deepStrictEqual(Object.keys(require('./dist/main.js')), ['a']);
