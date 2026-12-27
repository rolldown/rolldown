import assert from 'node:assert/strict';

const { names } = await import('./dist/main.js');
assert.deepEqual(names, ['main', 'other']);
