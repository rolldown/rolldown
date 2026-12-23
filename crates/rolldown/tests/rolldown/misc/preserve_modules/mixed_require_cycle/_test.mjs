import assert from 'node:assert/strict';
// Load the second entry first. Its first import reaches the ESM side of the cycle.
import { seen, readY } from './dist/main.js';
assert.equal(seen, 'xy');
assert.equal(readY(), seen);
