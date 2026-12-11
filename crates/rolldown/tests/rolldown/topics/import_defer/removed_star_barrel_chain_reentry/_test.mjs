import assert from 'node:assert/strict';
import { log } from './dist/main.js';

assert.deepEqual(log, ['f reads TypeError', 'main t1:F']);
