import assert from 'node:assert/strict';

const e1 = await import('./dist/e1.js');
const e2 = await import('./dist/e2.js');
const e3 = await import('./dist/e3.js');

assert.equal(e1.result, 'abc d');
assert.equal(e2.result, 'bc');
assert.equal(e3.result, 'c d');
