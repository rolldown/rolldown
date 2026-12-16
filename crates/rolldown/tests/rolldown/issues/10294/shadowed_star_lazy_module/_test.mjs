import assert from 'node:assert/strict';

const mod = await import('./dist/entry.js');

// `foo` resolves to the local export, so the shadowed module runs only when `load()` imports it.
assert.deepEqual(globalThis.result, ['local', 'CJS', false]);
await (mod.load ?? mod.default.load)();
assert.equal(globalThis.shadowedRan, true);
