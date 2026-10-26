import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_and_one',
  'LIVE_or_false',
  'LIVE_mixed',
  'LIVE_truthy_value',
  'LIVE_not_nullish',
]);
