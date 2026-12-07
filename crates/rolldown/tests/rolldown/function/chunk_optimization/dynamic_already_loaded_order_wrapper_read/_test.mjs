import assert from 'node:assert/strict';

const main = await import('./dist/main.js');

assert.equal(main.value, 'a');
assert.deepEqual(globalThis.order, ['late']);
assert.equal((await main.loadLazy()).lazy, 'a');
