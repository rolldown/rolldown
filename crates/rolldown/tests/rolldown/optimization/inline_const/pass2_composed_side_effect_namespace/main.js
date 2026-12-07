import assert from 'node:assert';
import * as ns from './lib/composed.js';

assert.strictEqual(ns.composed, 'x y');
assert.strictEqual(globalThis.styled, true);
