import assert from 'node:assert/strict';

const ns = await import('./dist/main.js');

assert.deepEqual(Object.keys(ns), ['onlyLeft', 'onlyRight']);
assert.equal(ns.onlyLeft, 'l');
assert.equal(ns.onlyRight, 'r');
assert.equal('conflict' in ns, false);
