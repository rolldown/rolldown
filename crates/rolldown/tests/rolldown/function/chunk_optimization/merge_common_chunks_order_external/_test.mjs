import assert from 'node:assert/strict';

globalThis.mergeOrderLog = [];
await import('./dist/main.js');

assert.deepEqual(globalThis.mergeOrderLog, ['setup', 'ext']);
