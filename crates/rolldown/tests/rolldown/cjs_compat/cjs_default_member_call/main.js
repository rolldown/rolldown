import assert from 'node:assert/strict';
import * as barrel from './barrel.js';
import lib, * as ns from './lib.cjs';

assert.equal(lib.self(), lib);
assert.equal(lib['self'](), lib);
assert.equal(lib.self?.(), lib);
assert.equal(lib?.self(), lib);
assert.equal(lib.self``, lib);
assert.equal(ns.default.self(), lib);
assert.equal(barrel.lib.self(), lib);
assert.equal(lib.nested.self(), lib.nested);
