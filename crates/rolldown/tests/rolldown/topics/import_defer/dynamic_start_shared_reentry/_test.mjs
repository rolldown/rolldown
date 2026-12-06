import assert from 'node:assert/strict';
import { first, loaded, readSecond } from './dist/main.js';

assert.equal(first, 't1');
await loaded;
assert.deepEqual(globalThis.events, ['TypeError']);
assert.equal(readSecond(), 't2');
