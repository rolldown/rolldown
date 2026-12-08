import assert from 'node:assert/strict';
import { first } from './dist/main.js';

assert.equal(first, 'boom');
assert.deepEqual(globalThis.events, ['TypeError']);
