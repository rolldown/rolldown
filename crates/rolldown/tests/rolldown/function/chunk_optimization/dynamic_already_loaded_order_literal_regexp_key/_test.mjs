import assert from 'node:assert/strict';

const main = await import('./dist/main.js');

assert.deepEqual(main.out, ['value', 'shared']);
