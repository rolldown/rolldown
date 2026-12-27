import assert from 'node:assert';
import lib from './lib/index.js';

assert.strictEqual(lib.foo, 'shim');
