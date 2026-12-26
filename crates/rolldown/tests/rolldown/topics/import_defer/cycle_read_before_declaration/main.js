import assert from 'node:assert';
import './c.js';
import defer * as b from './b.js';

assert.strictEqual(b.value, 'b');
