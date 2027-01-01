import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_read_only_key: TypeError',
  'LIVE_reassigned_key: TypeError',
  'LIVE_to_string',
  'LIVE_to_string',
  'LIVE_user_iterator',
  'LIVE_escaped_iterator',
]);
