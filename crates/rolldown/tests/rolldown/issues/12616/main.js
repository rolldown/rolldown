import assert from 'node:assert/strict';
import { unused } from './edge.js';
import { client } from './mid.js';

assert.equal(client, 'ok');
assert.deepEqual(globalThis.__ran ?? [], []);
