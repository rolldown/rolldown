import assert from 'node:assert/strict';

const ns = await import('./re.js');
assert.equal(ns.foo, 'value');
