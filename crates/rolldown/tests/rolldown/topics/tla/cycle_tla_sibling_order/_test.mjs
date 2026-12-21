import assert from 'node:assert';

globalThis.__tlaSiblingOrder = [];
await import('./dist/main.js');
assert.deepStrictEqual(globalThis.__tlaSiblingOrder, [
  'p s',
  'r s',
  'q',
  'p e',
  'r e',
  'b',
  'a',
  'main',
]);
