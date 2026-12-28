import assert from 'node:assert/strict';
import { ns } from './edge.js';

assert.deepEqual(globalThis.__ran ?? [], []);
