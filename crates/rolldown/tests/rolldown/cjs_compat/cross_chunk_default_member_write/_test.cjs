const assert = require('node:assert/strict');
assert.equal(require('./dist/a.cjs').n, 2);
assert.equal(require('./dist/b.cjs').read(), 2);
