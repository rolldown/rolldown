import assert from 'node:assert/strict';
await import('./dist/e0.js');
assert.deepEqual(globalThis.e0, ['e0', 'G0', 'L0G0', 0]);
assert.equal(await globalThis.e0Dyn, 'G0');
