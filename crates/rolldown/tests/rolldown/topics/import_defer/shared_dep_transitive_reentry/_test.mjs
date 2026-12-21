import assert from 'node:assert/strict';
import { first, second } from './dist/main.js';

assert.deepEqual(globalThis.events, ['TypeError']);
assert.deepEqual([first, second], ['a', 'b']);
