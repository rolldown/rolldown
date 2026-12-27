import assert from 'node:assert/strict';
import { bound, dropped, local, value } from './dist/main.js';

assert.equal(value, 1);
assert.equal(dropped, undefined);
assert.equal(bound(), undefined);
assert.equal(local({ log: (x) => x }), 7);
