import assert from 'node:assert';
import { getDeferred, getRequired } from './c.js';

assert.strictEqual(getDeferred().value, 'a');
assert.strictEqual(getRequired().value, 'b');
