import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_user_iterator',
  'LIVE_changed_iterator',
  'LIVE_escaped_iterator',
  'LIVE_default',
  'LIVE_nested_null: TypeError',
  'LIVE_nested_undefined: TypeError',
  'LIVE_not_iterable: TypeError',
]);
