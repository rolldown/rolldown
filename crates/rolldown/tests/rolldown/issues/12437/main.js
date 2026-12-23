import assert from 'node:assert/strict';
import './entry.mjs';
import esmDefault, { flag as esmDefaultFlag } from './esmodule_with_default.cjs';
import fakeObj from './fake_esmodule.cjs';

function sink(x) {
  return x;
}
function bump(x) {
  x.res += 3;
}

// Non-Node ESM control: unconditional __esModule + own default means default import is not
// module.exports, so passing it does not invalidate sibling constants.
assert.equal(sink(esmDefault)(), 'default-fn');
assert.equal(esmDefaultFlag ? 'CONTROL_UNFOLDED_NON_NODE_ESM_DEFAULT' : 'ok', 'ok');

// Contrast: __esModule without an own default falls back to module.exports even in non-Node ESM.
bump(fakeObj);
assert.equal(fakeObj.res, 3);
assert.equal(fakeObj.res ? 'mutated' : 'stale', 'mutated');
