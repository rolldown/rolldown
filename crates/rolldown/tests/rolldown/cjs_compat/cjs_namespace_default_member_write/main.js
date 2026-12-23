import assert from 'node:assert/strict';
import * as ns from './lib.cjs';

ns.default.a.b = 2;
assert.equal(ns.default.a.b, 2);
ns.default.a = 3;
assert.equal(ns.default.a, 3);
