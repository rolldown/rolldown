import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_invalid_tag: RangeError',
  'LIVE_duplicate_variant: RangeError',
  'LIVE_invalid_option: RangeError',
  'LIVE_option_getter',
]);
