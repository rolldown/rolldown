const assert = require('node:assert/strict');
assert.equal(require('./dist/a.cjs').a, 1);
const b = require('./dist/b.cjs');
assert.equal(b.b, 2);
assert.equal(b.x, 1);
