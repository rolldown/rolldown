import assert from 'node:assert/strict';
import { api, loaded } from './dist/main.js';

assert.equal(api, 42);
assert.equal(loaded, true);
