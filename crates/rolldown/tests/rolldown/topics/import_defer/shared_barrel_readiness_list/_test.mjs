import assert from 'node:assert/strict';

globalThis.calls = [];
const { read } = await import('./dist/main.js');
assert.deepEqual(globalThis.calls, ['a', 'TypeError', 'b', 'c', 'd']);
assert.deepEqual(read(), [1, 2, 3, 4]);
