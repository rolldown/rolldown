import assert from 'node:assert/strict';

const main = await import('./dist/main.js');

assert.deepEqual(main.out, ['About', 'shared']);
assert.equal((await main.load()).active, 'Active');
