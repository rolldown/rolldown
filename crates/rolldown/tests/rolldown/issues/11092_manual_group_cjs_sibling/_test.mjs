import assert from 'node:assert';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
globalThis.order = [];
require('./dist/e2.js');
assert.deepStrictEqual(globalThis.order, ['ext1']);

const e1 = require('./dist/e1.js');
assert.strictEqual(e1.e0, 'e0');
assert.deepStrictEqual(globalThis.order, ['ext1', 'ext0']);
