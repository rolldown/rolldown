import assert from 'node:assert';

import { factResult, later, log } from './dist/main.js';
assert.strictEqual(factResult, 120);
assert.deepStrictEqual(log, ['first', 'second']);
assert.strictEqual(await later, 'later');
