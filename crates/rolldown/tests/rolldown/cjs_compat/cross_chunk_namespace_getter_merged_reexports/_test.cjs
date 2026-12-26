const assert = require('node:assert/strict');
const b = require('./dist/b.cjs');
assert.deepEqual({ ...b }, { x: 1 });
assert.equal(globalThis.y, 2);
require('./dist/e.cjs');
