import assert from 'node:assert';
import { ns, value } from './barrel.js';

assert.strictEqual(value, 1);
assert.deepStrictEqual(Object.keys(ns), ['default', 'named']);
