import assert from 'node:assert/strict';

const { values } = await import('./dist/main.js');
assert.deepEqual(values, ['a(z)', 'z']);
