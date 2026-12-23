import assert from 'node:assert';
import './other.cjs';
import { lib } from './index.js';

assert.strictEqual(lib.greet(), 'hi');
