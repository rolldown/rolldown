import assert from 'node:assert/strict';
import lib from './lib.cjs';

assert.equal(lib.read.call(lib), 1);
assert.equal(lib.helper, undefined);
assert.equal(lib.readAlias(), 1);
assert.equal(lib.n, 1);
