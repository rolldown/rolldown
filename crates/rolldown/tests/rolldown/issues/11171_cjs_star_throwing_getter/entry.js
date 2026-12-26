import assert from 'node:assert/strict';

const ns = await import('./re.js');
assert.ok(Object.keys(ns).includes('foo'));
assert.equal(ns.foo, undefined);
assert.equal(ns.bar, 1);
