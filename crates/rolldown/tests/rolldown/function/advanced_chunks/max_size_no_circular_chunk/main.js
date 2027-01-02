import assert from 'node:assert/strict';
import { c } from './a.js';

assert.strictEqual(c.constructor.name, 'C');
assert.strictEqual(Object.getPrototypeOf(c.constructor).name, 'B');
