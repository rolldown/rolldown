import assert from 'node:assert/strict';

globalThis.events = [];
const { pending, value, load } = await import('./dist/main.js');
assert.deepEqual(globalThis.events, ['first', 'middle', 'last']);
assert.equal((await pending).value, value);
assert.equal((await load()).value, 42);
assert.deepEqual(globalThis.events, ['first', 'middle', 'last', 'lazy']);
