import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_radix_object',
  'LIVE_radix_range: RangeError',
  'LIVE_digits_range: RangeError',
  'LIVE_precision_range: RangeError',
  'LIVE_repeat_negative: RangeError',
  'LIVE_repeat_infinity: RangeError',
]);
