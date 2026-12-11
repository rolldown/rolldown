import assert from 'node:assert/strict';

import './dist/main.js';
import * as mModule from './dist/m.js';

const observed = globalThis.__preserveEntrySignaturesFalseNs;
assert.equal(observed, mModule);
assert.deepEqual(Object.keys(mModule).sort(), ['fn', 'value']);
assert.equal(mModule.value, 42);
assert.equal(mModule.fn(), 'ok');
