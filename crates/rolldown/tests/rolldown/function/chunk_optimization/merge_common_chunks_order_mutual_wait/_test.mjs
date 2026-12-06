import assert from 'node:assert/strict';

globalThis.mergeOrderLog = [];
await import('./dist/main.js');

assert.deepEqual(globalThis.mergeOrderLog, ['first', 'middle', 'last']);
await globalThis.loads.left();
await globalThis.loads.right();
assert.deepEqual(globalThis.mergeOrderLog, ['first', 'middle', 'last']);
