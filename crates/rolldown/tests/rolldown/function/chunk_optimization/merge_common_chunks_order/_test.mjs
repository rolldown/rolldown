import assert from 'node:assert/strict';

globalThis.mergeOrderLog = [];
await import('./dist/main.js');

assert.deepEqual(globalThis.mergeOrderLog, ['setup', 'read']);
await globalThis.loadSetup();
assert.deepEqual(globalThis.mergeOrderLog, ['setup', 'read']);
