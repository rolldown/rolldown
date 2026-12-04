import assert from 'node:assert/strict';

globalThis.orderLog = [];
const { loadBarrel } = await import('./dist/main.js');

assert.deepEqual(globalThis.orderLog, ['barrel', 'side-effect', 'service', 'slug']);
assert.equal(await loadBarrel(), 'service');
