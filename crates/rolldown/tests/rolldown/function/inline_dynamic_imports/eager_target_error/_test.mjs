import assert from 'node:assert/strict';

globalThis.failure = new Error('evaluation failed');
await assert.rejects(import('./dist/main.js'), (error) => error === globalThis.failure);
assert.equal(await globalThis.pending, globalThis.failure);
