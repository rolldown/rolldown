import assert from 'node:assert/strict';

await import('./dist/main.js');
assert.equal(globalThis.reads, 1);
