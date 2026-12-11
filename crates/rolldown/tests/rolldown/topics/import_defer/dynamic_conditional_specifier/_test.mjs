import assert from 'node:assert';
import { log, value } from './dist/main.js';

assert.strictEqual(value, 'q');
// Each branch of the condition is deferred, so `q.js` runs when `value` is read.
assert.deepStrictEqual(log, ['after import', 'q']);
