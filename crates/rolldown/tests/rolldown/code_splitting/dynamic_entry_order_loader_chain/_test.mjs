import assert from 'node:assert/strict';
const { value, wrapped } = await import('./dist/main.js');
assert.equal(value, 'ok');
assert.equal(wrapped, 'ok');
