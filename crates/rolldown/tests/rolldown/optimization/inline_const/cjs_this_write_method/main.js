import assert from 'node:assert/strict';
import lib from './lib.cjs';

lib.inc.call(lib);
assert.deepEqual(
  [lib.n, lib.sum, lib.logical, lib.destructured, lib.removed, lib.iterated, lib.arrow],
  [2, 3, 3, 2, undefined, 4, 2],
);
assert.equal(lib.topLevel, 2);
assert.equal(new lib.Counter().stable, 2);
assert.equal(lib.stable, 1);
