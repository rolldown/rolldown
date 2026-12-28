import assert from 'node:assert/strict';
import { used } from './edge.js';
import { composed } from './folded.js';

assert.equal(used, 1);
assert.equal(composed, 2);
assert.deepEqual(globalThis.__ran, ['db_used', 'db_folded']);
