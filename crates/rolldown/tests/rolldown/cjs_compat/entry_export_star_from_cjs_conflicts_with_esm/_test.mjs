import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
// `a` comes from both `cjs.cjs` and `other.js`, so it is ambiguous and not an export.
assert.deepStrictEqual(Object.keys(require('./dist/main.js')), []);
