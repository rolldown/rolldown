import assert from 'node:assert/strict';
import { loaded, read } from './dist/main.js';

assert.deepEqual(await loaded, ['TypeError']);
assert.equal(read(), 't');
