import assert from 'node:assert/strict';

for (let i = 0; i < 1; i++) var Object = () => {};
assert.equal(Object.name, 'Object');
