import assert from 'node:assert/strict';

const ns = await import('./dist/main.js');

assert.deepEqual(Object.keys(ns), ['a', 'b']);
assert.equal(ns.a, 'a');
assert.equal(ns.b, 'b');
