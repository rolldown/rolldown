import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_test_argument',
  'LIVE_trim_argument',
  'LIVE_join_argument',
  'LIVE_slice_start',
  'LIVE_test_string',
]);
