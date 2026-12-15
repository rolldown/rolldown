import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const provider = require('./dist/M.cjs');
const { M } = require('./dist/main.cjs');

assert.deepEqual(Object.keys(M), ['apiVersion', 'make']);
assert.equal(M, provider);
