import assert from 'node:assert';
import { g } from './e.js';

globalThis.require = (id) => id;
assert.strictEqual(g(), 'ext');
