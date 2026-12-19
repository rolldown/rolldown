import assert from 'node:assert/strict';

await assert.rejects(import('./dist/main.js'), /importer failed/);
const ns = await globalThis.pending;
assert.equal(ns[Symbol.toStringTag], 'Module');
