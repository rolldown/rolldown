import assert from 'node:assert/strict';
import { after, before, check, repeated, update, written } from './dist/main.js';

assert.deepEqual(check(), [true, false, false, 0, 1]);
update();
assert.deepEqual(check(), [true, false, 'default', 0, 1]);

assert.equal(written, 1);
assert.equal(repeated, 1);
assert.equal(before, 2);
assert.equal(after, 1);
