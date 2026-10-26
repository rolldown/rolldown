import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_frozen_write: TypeError',
  'LIVE_is_frozen: true',
  'LIVE_values_getter',
  'LIVE_entries_getter',
]);
