import assert from 'node:assert/strict';

globalThis.mergeOrderLog = [];
await import('./dist/e0.js');

assert.deepEqual(globalThis.mergeOrderLog, ['setup', 'forward', 'b0']);
await Promise.all(globalThis.load());
assert.deepEqual(globalThis.mergeOrderLog, ['setup', 'forward', 'b0']);
