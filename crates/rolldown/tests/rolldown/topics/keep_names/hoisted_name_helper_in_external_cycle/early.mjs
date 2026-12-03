import assert from 'node:assert/strict';
import { f, g, h } from './main.js';

assert.deepEqual(f(), ['outside', 'user', 'function', 'Capture']);
assert.deepEqual(g(), ['outside', 'function', 'Capture']);
assert.deepEqual(h(), ['outside', 'function', 'Capture']);
