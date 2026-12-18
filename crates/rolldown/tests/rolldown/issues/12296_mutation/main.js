import assert from 'node:assert/strict';
import { local, replaced } from './local.cjs';
import { indirect } from './indirect.cjs';
import { read as viaEval } from './eval.cjs';
import { read } from './shared.cjs';
import shared from './forward.cjs';
import { read as other } from './required.cjs';

function receiver() {
  return this;
}

assert.equal(local(), undefined);
assert.equal(indirect(), undefined);
assert.equal(replaced(), undefined);
assert.equal(viaEval(), undefined);

// The default import and the named import reach the same object through different paths.
shared.read = receiver;
assert.equal(read(), undefined);
require('./required.cjs').read = receiver;
assert.equal(other(), undefined);
