import assert from 'node:assert/strict';
import lib from './lib.cjs';

lib.set.call(lib, 'n');
assert.equal(lib.n, 2);
assert.equal(lib.other, 3);
