import assert from 'node:assert/strict';

globalThis.effects = [];
const { readFirst, readAll } = await import('./dist/main.js');
assert.deepEqual(globalThis.effects, []);
assert.equal(readFirst(), 0);
assert.deepEqual(globalThis.effects, [0, 1, 2]);
assert.deepEqual(readAll(), [0, 1, 2, 3, 4]);
assert.deepEqual(globalThis.effects, [0, 1, 2]);
delete globalThis.effects;
