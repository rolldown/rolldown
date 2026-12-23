import assert from 'node:assert';
import { f, g } from './c.js';

assert.strictEqual(f().value, 'esm');
assert.strictEqual(f().data.value, 'json');
assert.strictEqual(g().value, 'cjs');
