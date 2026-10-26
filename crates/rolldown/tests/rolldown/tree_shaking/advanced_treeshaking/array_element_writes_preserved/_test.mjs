import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_write',
  'LIVE_push',
  'LIVE_iterator',
  'LIVE_length: 4',
  'LIVE_shrunk: undefined',
]);
