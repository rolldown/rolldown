import assert from 'node:assert/strict';

import * as mModule from './dist/m.js';
import { M } from './dist/main.js';
import * as vModule from './dist/v.js';

assert.equal(M, mModule);
assert.deepEqual(Object.keys(M).sort(), ['composed', 'local', 'starred', 'value']);
assert.equal(M.value, 42);
assert.equal(M.composed, 42);
assert.equal(M.local, 'ok');
assert.equal(M.starred, true);
assert.equal(vModule.value, 42);
assert.equal(vModule.composed, 42);
