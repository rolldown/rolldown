import assert from 'node:assert/strict';

const { log } = await import('./dist/main.js');
assert.deepEqual(log, ['w', 'slow', 'z']);
