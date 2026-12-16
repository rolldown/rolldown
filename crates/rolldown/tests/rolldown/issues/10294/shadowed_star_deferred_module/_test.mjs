import assert from 'node:assert/strict';

await import('./dist/entry.js');

// `foo` resolves to the local export, so the deferred module runs only at the `deferred.foo` access.
assert.deepEqual(globalThis.result, ['local', 'CJS', false]);
assert.deepEqual(globalThis.deferredResult, ['def', true]);
