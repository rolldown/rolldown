import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_namespace_early',
  'LIVE_holder_early',
  'LIVE_cycle_before_owner',
  'LIVE_own_early',
  'LIVE_chain_early',
  'LIVE_self_early',
]);
