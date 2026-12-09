import assert from 'node:assert/strict';
import { first } from './dist/main.js';

assert.equal(first, 'boom');
await globalThis.loaded;
assert.deepEqual(globalThis.events, ['boom']);
