import assert from 'node:assert/strict';

globalThis.order = [];
const { read, lazyB, lazyC } = await import('./dist/main.js');
assert.deepEqual(globalThis.order, ['first', 'second']);
assert.equal(read(), 'shared-constant-value');
assert.equal(await lazyB(), read());
assert.equal(await lazyC(), read());
