import assert from 'node:assert/strict';
import './entry.mjs';
import esmDefault, { flag as esmDefaultFlag } from './esmodule_with_default.cjs';
import esmDefaultBarrel, { flag as esmDefaultBarrelFlag } from './esmodule_with_default_barrel.cjs';
import fakeObj from './fake_esmodule.cjs';
import cycleA from './cycle_a.cjs';

function sink(x) {
  return x;
}
function bump(x) {
  x.res += 3;
}

// Non-Node ESM control: unconditional __esModule + own default means default import is not
// module.exports, so passing it does not invalidate sibling constants (directly or via
// DirectCjsReexport forwarding).
assert.equal(sink(esmDefault)(), 'default-fn');
assert.equal(esmDefaultFlag ? 'CONTROL_UNFOLDED_NON_NODE_ESM_DEFAULT' : 'ok', 'ok');
assert.equal(sink(esmDefaultBarrel)(), 'forwarded-default-fn');
assert.equal(esmDefaultBarrelFlag ? 'CONTROL_UNFOLDED_NON_NODE_ESM_REEXPORT_DEFAULT' : 'ok', 'ok');

// Cyclic DirectCjsReexport terminates cleanly without affecting other interop checks.
assert.equal(cycleA.x, undefined);

// Contrast: __esModule without an own default falls back to module.exports even in non-Node ESM.
bump(fakeObj);
assert.equal(fakeObj.res, 3);
assert.equal(fakeObj.res ? 'mutated' : 'stale', 'mutated');
