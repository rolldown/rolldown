import assert from 'node:assert/strict';

const { stringMethod } = await import('./dist/main.js');
assert.equal(globalThis.ifStatement, 'value');
assert.equal(globalThis.literalMethod, 'value');
assert.equal(globalThis.conditional, 'value');
assert.equal(globalThis.logical, 'value');
assert.equal(globalThis.effects, 1);
assert.equal(globalThis.coalesce, 'value');
assert.equal(stringMethod(), 'value');
