import assert from 'node:assert/strict';
import { load } from './dist/main.js';

assert.deepEqual(globalThis.userResult, ['a', 'b', 'x']);
assert.equal(globalThis.otherResult, 'x');
assert.equal(await load(), 'a');
