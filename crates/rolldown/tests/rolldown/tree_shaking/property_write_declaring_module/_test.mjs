import assert from 'node:assert/strict';
import { read } from './dist/main.js';

assert.deepEqual(read(), [
  'class',
  1,
  2,
  3,
  'function',
  'later',
  'default',
  'barrel',
  'star',
  'namespace',
  'bare',
]);
