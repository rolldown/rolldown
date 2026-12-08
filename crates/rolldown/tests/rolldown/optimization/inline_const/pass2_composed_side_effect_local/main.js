import assert from 'node:assert';
import { composed } from './lib/composed.js';

assert.strictEqual(composed, 'x y');
assert.strictEqual(globalThis.styled, true);
