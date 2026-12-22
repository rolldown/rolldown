import assert from 'node:assert';
import { bar } from './cjs.js';

assert.equal(bar, 'foo');
