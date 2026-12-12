import assert from 'node:assert/strict';

globalThis.log = [];
const { run } = await import('./dist/e1.js');
assert.deepEqual(globalThis.log, ['first', 'eff', 'barrel', 'e1']);
assert.equal(run(true), 'very-long-string-constant');
