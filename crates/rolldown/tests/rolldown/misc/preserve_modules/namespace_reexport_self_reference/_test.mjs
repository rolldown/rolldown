import assert from 'node:assert/strict';

import { M } from './dist/main.js';

assert.equal(M.value, 42);
assert.equal(M.getSelf(), M);
assert.deepEqual(Object.keys(M).sort(), ['getSelf', 'value']);
