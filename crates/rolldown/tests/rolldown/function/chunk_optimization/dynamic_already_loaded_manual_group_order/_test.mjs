import assert from 'node:assert/strict';

globalThis.__log = [];
await import('./dist/main.js');
assert.deepEqual(globalThis.__log, ['a', 'vendor', 'shared']);
const lazy = await globalThis.__lazy();
assert.equal(lazy.lazy, 'lazy');
assert.deepEqual(globalThis.__log, ['a', 'vendor', 'shared']);
