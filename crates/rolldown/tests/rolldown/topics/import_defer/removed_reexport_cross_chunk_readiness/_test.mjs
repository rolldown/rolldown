import assert from 'node:assert/strict';
import './dist/main.js';

assert.deepEqual(globalThis.events, ['a', 'main D T']);
delete globalThis.events;
delete globalThis.cRan;
