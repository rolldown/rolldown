import assert from 'node:assert/strict';

const ns = await import('./dist/main.js');

assert.deepEqual(Object.keys(ns), ['aliasShared', 'base', 'baseDefault', 'own', 'shared']);
assert.equal(ns.base, 'base');
assert.equal(ns.shared, 'shared');
assert.equal(ns.aliasShared, 'shared');
assert.equal(ns.own, 'own');
assert.equal(ns.baseDefault, 'base-default');
