import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.strictEqual('value' in globalThis || 'written' in globalThis, false);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_read_undefined',
  'LIVE_write',
  'LIVE_alternate',
  'LIVE_alternate_undefined',
  'LIVE_test_effect',
  'LIVE_consequent',
  'LIVE_keep_test_undefined',
  'LIVE_chain',
  'LIVE_chain_undefined_undefined',
  'LIVE_loop_undefined',
  'LIVE_parameter',
  'LIVE_catch_undefined',
  'LIVE_after_return_undefined',
  'LIVE_top_undefined',
]);
