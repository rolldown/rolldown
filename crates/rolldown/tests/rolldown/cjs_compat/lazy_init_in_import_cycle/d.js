import assert from 'node:assert';
import { g } from './c.js';

assert.strictEqual(g(), 'lib1');
