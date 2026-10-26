import assert from 'node:assert';
const lib = require('./lib.js');
assert.strictEqual(lib.bar(), 'LIVE');
