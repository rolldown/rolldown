import assert from 'node:assert/strict';
import * as barrel from './barrel.js';
import lib, * as ns from './lib.cjs';
import zero, * as zeroNs from './zero.cjs';

assert.equal(lib.self(), lib);
assert.equal(lib['self'](), lib);
assert.equal(lib.self?.(), lib);
assert.equal(lib?.self(), lib);
assert.equal(lib.self``, lib);
assert.equal(ns.default.self(), lib);
assert.equal(barrel.lib.self(), lib);
assert.equal(lib.nested.self(), lib.nested);
assert.equal(zero.f?.(), undefined);
assert.equal(zeroNs.default.f?.(), undefined);
