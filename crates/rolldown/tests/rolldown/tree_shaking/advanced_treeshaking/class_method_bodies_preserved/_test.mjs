import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_param',
  'LIVE_keys_a_b',
  'LIVE_method_write',
  'LIVE_constructor_write',
  'LIVE_this',
  'LIVE_super',
  'LIVE_arguments_2',
  'LIVE_tdz',
  'LIVE_late',
]);
