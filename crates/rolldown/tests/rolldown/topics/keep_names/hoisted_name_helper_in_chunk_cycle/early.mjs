import assert from 'node:assert/strict';
import { f } from './main.js';

assert.deepEqual(f(), ['outside', 'function', 'Capture']);
