import assert from 'node:assert/strict';
import entry from './dist/main.cjs';

assert.equal(entry.loaded, true);
assert.equal(entry.api, 42);
