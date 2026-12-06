import assert from 'node:assert/strict';

globalThis.effects = [];
const { read } = await import('./dist/main.js');
assert.deepEqual(globalThis.effects, []);
assert.equal(read(), 0);
assert.deepEqual(globalThis.effects, [0, 1, 2]);
delete globalThis.effects;
