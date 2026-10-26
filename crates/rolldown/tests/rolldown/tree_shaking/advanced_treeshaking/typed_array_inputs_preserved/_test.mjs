import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_negative: RangeError',
  'LIVE_buffer_range: RangeError',
  'LIVE_buffer_size: RangeError',
  'LIVE_buffer_offset: RangeError',
  'LIVE_bigint_from_number: TypeError',
  'LIVE_content_type: TypeError',
  'LIVE_length',
  'LIVE_element',
  'LIVE_extra_argument',
]);
