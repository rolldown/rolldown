import assert from 'node:assert/strict';
import { events, read } from './lib.js';

assert.deepEqual(events, [1, 2, 3]);
assert.equal(read(), 5);
assert.deepEqual(events, [1, 2, 3, 4]);
