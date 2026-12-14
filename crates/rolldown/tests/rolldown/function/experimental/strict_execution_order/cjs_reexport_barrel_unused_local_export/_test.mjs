import assert from 'node:assert/strict';
import { load, result } from './dist/main.js';

assert.deepEqual(result, ['cjs', 0]);
assert.equal(await load(), 'lazy');
