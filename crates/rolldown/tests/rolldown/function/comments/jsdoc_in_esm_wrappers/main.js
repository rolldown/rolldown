import assert from 'node:assert';
import f, { a, b, c, d, K } from './esm.js';
const { e } = require('./required.js');

assert.deepStrictEqual([a(), b(), c, d, K.name, f.f, e()], ['a', 'b', 'c', 'd', 'K', 'f', 'e']);
assert.deepStrictEqual(globalThis.effects, ['unused']);
