import assert from 'node:assert';
import { f } from './c.js';

globalThis.require = (id) => id;
assert.strictEqual(f(), 'ext');
